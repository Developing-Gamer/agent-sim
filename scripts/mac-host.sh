#!/usr/bin/env bash
# Set up the host side of `agent-sim mac`: QEMU with Reims vGPU's paravirtual Apple GPU on metal2vulkan, reims-ctl and
# reims-util (they make the VM's OpenCore image and fetch macOS's recovery image from Apple), and the tools the
# unattended install reads the screen with. Re-runnable: each step skips what is already done.
#
#   scripts/mac-host.sh            the packages, and Reims vGPU's own Linux release, checked against its SHA-256
#   scripts/mac-host.sh deps       the Ubuntu packages only (sudo apt-get)
#   scripts/mac-host.sh reims      the release only
#   scripts/mac-host.sh source     the same programs built from source, with the packages that takes. A host the release
#                                  does not run on (glibc before 2.39), and REIMS_REF, take this way by themselves.
#
# These are separate programs, fetched (or built) from their own projects under their own licenses
# (GPL-2.0-or-later OR LGPL-3.0-or-later; QEMU GPL-2.0). agent-sim runs them; it never links them.
#
# Environment:
#   REIMS_REF                   another reims-vgpu commit, built from source (default: the release's, which this script
#                               was tested with)
#   AGENT_SIM_MAC_HOME          where agent-sim keeps its Macs and these programs (default ~/.local/share/agent-sim/mac)
#   AGENT_SIM_MAC_SKIP_APT=1    don't install packages
#
# Needs: Ubuntu 24.04 or newer on x86-64, KVM, and 1 GB free (25 GB to build from source). No GPU: without one, Mesa's
# lavapipe runs the guest's Metal on the CPU; with one, its Vulkan driver is used.
set -Eeuo pipefail

REIMS_REPO=https://github.com/steelbrain/reims-vgpu
# Reims's release, its commit, and the SHA-256 of its Linux archive
RELEASE=2026-12-22.6f5b0c8
RELEASE_REF=6f5b0c81a8ef8debab47c51e31020919720f5bc6
RELEASE_SHA256=3a6dc8f8d5a0466b095e6a576d025b638ada4b341fcca3642f85fe0fe78351bb
REIMS_REF=${REIMS_REF:-$RELEASE_REF}
MAC_HOME=${AGENT_SIM_MAC_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/agent-sim/mac}
SRC=$MAC_HOME/src/reims-vgpu
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PATCHES=$HERE/../patches/reims-qemu

log() { printf '\n==> %s\n' "$*"; }
die() { printf 'mac-host.sh: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)/$(uname -m)" = Linux/x86_64 ] || die "a macOS VM needs an x86-64 Linux host"

# Whether to take the release: it is the commit asked for, and this host's glibc has what it was linked against.
release_fits() {
	[ "$REIMS_REF" = "$RELEASE_REF" ] &&
		printf '2.39\n%s\n' "$(getconf GNU_LIBC_VERSION | cut -d' ' -f2)" | sort -CV
}

deps() { # release|source
	# Both ways: lavapipe for hosts without a GPU, the screen's OCR (tesseract), the seed volume (mtools), ssh.
	local pkgs=(curl ca-certificates libvulkan1 vulkan-tools mesa-vulkan-drivers tesseract-ocr openssh-client dosfstools
		mtools)
	if [ "$1" = release ]; then
		# the libraries the release links, and a compiler for patches/reims-qemu/host-compat.c
		pkgs+=(gcc libc6-dev libasound2t64 libbz2-1.0 libcairo2 libepoxy0 libfdt1 libgbm1 libgdk-pixbuf-2.0-0
			libglib2.0-0t64 libgnutls30t64 libgtk-3-0t64 libncursesw6 libpipewire-0.3-0t64 libpixman-1-0
			libpng16-16t64 libpulse0 libseccomp2 libselinux1 libslirp0 libspice-server1 libudev1 libusb-1.0-0
			libx11-6 libxkbcommon0 libzstd1 zlib1g)
	else
		# what the build of QEMU, SDL3 and the library takes
		pkgs+=(build-essential git pkg-config python3 python3-venv ninja-build flex bison bzip2 cmake binutils clang lld
			libglib2.0-dev libpixman-1-dev libslirp-dev zlib1g-dev libfdt-dev libpipewire-0.3-dev libpulse-dev
			libasound2-dev libusb-1.0-0-dev libspice-server-dev libgnutls28-dev libzstd-dev libx11-dev libxext-dev
			libxrandr-dev libxcursor-dev libxi-dev libxfixes-dev libxss-dev libxtst-dev libxkbcommon-dev
			libwayland-dev libwayland-bin libdecor-0-dev libegl-dev libgl-dev libdrm-dev libgbm-dev libdbus-1-dev
			libudev-dev libgtk-3-dev)
	fi
	if [ "${AGENT_SIM_MAC_SKIP_APT:-0}" = 1 ]; then return 0; fi
	command -v apt-get >/dev/null ||
		{ echo "not Debian/Ubuntu: install the equivalents of these yourself: ${pkgs[*]}"; return 0; }
	local missing=()
	for p in "${pkgs[@]}"; do dpkg -s "$p" >/dev/null 2>&1 || missing+=("$p"); done
	if [ ${#missing[@]} -gt 0 ]; then
		log "Installing ${#missing[@]} packages"
		sudo DEBIAN_FRONTEND=noninteractive apt-get update -qq
		sudo DEBIAN_FRONTEND=noninteractive apt-get install -yqq --no-install-recommends "${missing[@]}"
	fi
	# The guest's memory reaches Vulkan through /dev/udmabuf, which belongs to the kvm group.
	if [ -e /dev/udmabuf ] && ! [ -r /dev/udmabuf -a -w /dev/udmabuf ]; then
		log "Adding $USER to the $(stat -c %G /dev/udmabuf) group for /dev/udmabuf"
		sudo usermod -aG "$(stat -c %G /dev/udmabuf)" "$USER"
		# this session can't pick the group up; an ACL gives it to us now (a new login has the group)
		command -v setfacl >/dev/null && sudo setfacl -m "u:$USER:rw" /dev/udmabuf || true
	fi
	[ -e /dev/udmabuf ] || sudo modprobe udmabuf 2>/dev/null || true
	# Pages of 2 MiB for the guest's memory, whose first use then costs the host a fraction. Reims's QEMU asks for them,
	# but the guest's memory is shared memory, which Ubuntu gives none. Not before Linux 7.2 on a host with a GPU: its
	# driver can take the wrong pages of such memory there (docs/MAC.md, "Linux 7.2"), from any VM on the host.
	local pages=/sys/kernel/mm/transparent_hugepage/shmem_enabled conf=/etc/tmpfiles.d/60-agent-sim-mac.conf
	if grep -qs '\[never\]' "$pages" && { ! compgen -G '/dev/dri/renderD*' >/dev/null ||
		printf '7.2\n%s\n' "$(uname -r)" | sort -CV; }; then
		log "Allowing pages of 2 MiB for shared memory, for the programs that ask"
		echo "w $pages - - - - advise" | sudo tee "$conf" >/dev/null && sudo systemd-tmpfiles --create "$conf" ||
			echo "mac-host.sh: could not allow them; a Mac runs without" >&2
	fi
}

# Reims's Linux release: the same programs `source` builds, without the build.
release() {
	local dir=$MAC_HOME/reims/$RELEASE name=reims-vgpu-$RELEASE-linux-x86_64
	if [ ! -e "$dir/.unpacked" ]; then
		mkdir -p "$dir"
		log "Downloading Reims vGPU's release $RELEASE (255 MB)"
		curl -fL --retry 3 --no-progress-meter -o "$dir/$name.tar.gz" "$REIMS_REPO/releases/download/$RELEASE/$name.tar.gz"
		echo "$RELEASE_SHA256  $dir/$name.tar.gz" | sha256sum --check --quiet ||
			die "$dir/$name.tar.gz is not the archive this script knows (its SHA-256 differs)"
		# what an x86-64 Mac uses, 0.4 of its 1 GB: not the arm64 VMs' QEMU and firmware, nor QEMU's other tools
		tar -xzf "$dir/$name.tar.gz" -C "$dir" --strip-components=1 --exclude='edk2-aarch64-*' \
			--exclude='edk2-loongarch64-*' --exclude='edk2-riscv64-*' "$name"/{VERSION,LICENSE,LICENSES} \
			"$name"/{THIRD-PARTY.txt,third-party,firmware,guest/prebuilt} "$name"/bin/reims-{ctl,util} \
			"$name"/qemu/{share/qemu,bin/qemu-img,bin/qemu-system-x86_64,bin/reims-vgpu-compile}
		rm "$dir/$name.tar.gz"
		touch "$dir/.unpacked"
	fi
	# In front of its QEMU: a library with what an older GLib lacks, and the switch for the device's kernel floor.
	local q=$dir/agent-sim/bin/qemu-system-x86_64
	mkdir -p "${q%/*}"
	cc -shared -fPIC -O2 -o "$dir/agent-sim/host-compat.so" "$PATCHES/host-compat.c"
	cat >"$q" <<-END
		#!/bin/sh
		# written by agent-sim's mac-host.sh: Reims's QEMU with patches/reims-qemu/host-compat.c in front
		export LD_PRELOAD="$dir/agent-sim/host-compat.so\${LD_PRELOAD:+:\$LD_PRELOAD}"
		exec "$dir/qemu/bin/qemu-system-x86_64" "\$@"
	END
	chmod +x "$q"
	ln -sf "$dir/qemu/bin/qemu-img" "${q%/*}/qemu-img"
	# the file of reims-ctl's source vm.rs reads the SMC key from
	local rs=crates/reims-ctl/src/qemu.rs
	if [ ! -e "$MAC_HOME/smc-key" ] && [ ! -e "$SRC/$rs" ]; then
		mkdir -p "$SRC/${rs%/*}"
		curl -fsSL --retry 3 -o "$SRC/$rs" "https://raw.githubusercontent.com/steelbrain/reims-vgpu/$RELEASE_REF/$rs"
	fi
	use "$q" "$dir/bin/reims-ctl" "$dir/firmware/prebuilt/ReimsGraphics.rom"
}

# Reims from source, into $SRC and where its own installer puts things (~/.local/share/reims-ctl, cargo's bin).
build() {
	mkdir -p "$MAC_HOME/src"
	if [ ! -d "$SRC/.git" ]; then
		log "Fetching Reims vGPU"
		git init -q "$SRC"
		git -C "$SRC" remote add origin "$REIMS_REPO"
	fi
	if [ "$(git -C "$SRC" rev-parse HEAD 2>/dev/null)" != "$REIMS_REF" ]; then
		git -C "$SRC" fetch -q --depth 1 origin "$REIMS_REF"
		git -C "$SRC" checkout -q --force FETCH_HEAD
	fi
	# the QEMU this Reims names; --force: an earlier pin's checkout holds agent-sim's patches
	if [ "$(git -C "$SRC/vendor/qemu" rev-parse HEAD 2>/dev/null)" != "$(git -C "$SRC" rev-parse HEAD:vendor/qemu)" ]; then
		log "Fetching Reims's QEMU"
		git -C "$SRC" submodule update --init --force --depth 1 vendor/qemu ||
			git -C "$SRC" submodule update --init --force vendor/qemu
	fi
	# agent-sim's QEMU patches: idempotent (a patch already in is skipped)
	local p
	for p in "$PATCHES"/*.patch; do
		if git -C "$SRC/vendor/qemu" apply --reverse --check "$p" 2>/dev/null; then continue; fi
		log "Applying $(basename "$p")"
		git -C "$SRC/vendor/qemu" apply "$p"
	done
	log "Building Reims vGPU on Vulkan, its QEMU, reims-ctl and reims-util (8 to 60 minutes the first time)"
	# Our own checks (agent-sim mac doctor) cover the host; Reims's refuse kernels before 7.2, which a CPU Vulkan
	# device doesn't need.
	(cd "$SRC" && REIMS_INSTALL_SKIP_HOST_CHECKS=1 scripts/install-ctl.sh --yes)
	use "$(readlink -f "$HOME/.local/share/reims-ctl/qemu/current/bin/qemu-system-x86_64")" \
		"${CARGO_HOME:-$HOME/.cargo}/bin/reims-ctl" "$SRC/firmware/prebuilt/ReimsGraphics.rom"
}

# Checks that QEMU runs here with the device, and points the Mac home at it, its reims-ctl and its option ROM.
use() { # QEMU REIMS_CTL ROM
	[ -x "$1" ] || die "no qemu-system-x86_64 at $1"
	# not grep -q, which leaves at the first match: QEMU would die of the closed pipe, and pipefail take that for a no
	"$1" -device help | grep '"reims-graphics-pci"' >/dev/null || die "$1 has no reims-graphics-pci"
	"$2" --version
	ln -sfn "$(dirname "$(dirname "$1")")" "$MAC_HOME/qemu"
	ln -sfn "$2" "$MAC_HOME/reims-ctl"
	# without it the firmware's and OpenCore's screens stay black
	cp "$3" "$MAC_HOME/ReimsGraphics.rom"
	echo "QEMU: $1"
}

how=release
release_fits || how=source
case "${1:-all}" in
deps) deps $how ;;
reims) if [ $how = release ]; then release; else build; fi ;;
all) deps $how; if [ $how = release ]; then release; else build; fi ;;
source) deps source; build ;;
*) die "usage: $0 [deps|reims|source]" ;;
esac
log "Done. Next: agent-sim mac doctor"
