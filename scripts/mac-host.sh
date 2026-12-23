#!/usr/bin/env bash
# Build the host side of `agent-sim mac`: QEMU with Reims vGPU's paravirtual Apple GPU on metal2vulkan, reims-ctl and
# reims-util (they make the VM's OpenCore image and fetch macOS's recovery image from Apple), and the tools the
# unattended install reads the screen with. Re-runnable: each step skips what is already done.
#
#   scripts/mac-host.sh            everything below
#   scripts/mac-host.sh deps       the Ubuntu packages only (sudo apt-get)
#   scripts/mac-host.sh reims      Reims vGPU, its QEMU, reims-ctl and reims-util only
#
# These are separate programs, fetched and built from their own repositories under their own licenses
# (GPL-2.0-or-later OR LGPL-3.0-or-later; QEMU GPL-2.0). agent-sim runs them; it never links them.
#
# Environment:
#   REIMS_REF                   the reims-vgpu commit to build (default: the one this script was tested with)
#   AGENT_SIM_MAC_HOME          where agent-sim keeps its Macs and the sources (default ~/.local/share/agent-sim/mac)
#   AGENT_SIM_MAC_SKIP_APT=1    don't install packages
#
# Needs: Ubuntu 24.04 or newer on x86-64, KVM, about 25 GB free for the build. No GPU: without one, Mesa's lavapipe
# runs the guest's Metal on the CPU; with one, its Vulkan driver is used.
set -Eeuo pipefail

REIMS_REPO=https://github.com/steelbrain/reims-vgpu
REIMS_REF=${REIMS_REF:-6f5b0c81a8ef8debab47c51e31020919720f5bc6} # its release 2026-12-22.6f5b0c8
MAC_HOME=${AGENT_SIM_MAC_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/agent-sim/mac}
SRC=$MAC_HOME/src/reims-vgpu
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PATCHES=$HERE/../patches/reims-qemu

log() { printf '\n==> %s\n' "$*"; }
die() { printf 'mac-host.sh: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)/$(uname -m)" = Linux/x86_64 ] || die "a macOS VM needs an x86-64 Linux host"

deps() {
	[ "${AGENT_SIM_MAC_SKIP_APT:-0}" = 1 ] && return 0
	command -v apt-get >/dev/null || { echo "not Debian/Ubuntu: install the equivalents of the packages in $0 yourself"; return 0; }
	# Reims's build (QEMU, SDL3, the library), the screen's OCR (tesseract), and lavapipe for hosts without a GPU.
	local pkgs=(build-essential git curl ca-certificates pkg-config python3 python3-venv ninja-build flex bison bzip2
		cmake binutils clang lld libglib2.0-dev libpixman-1-dev libslirp-dev zlib1g-dev libfdt-dev libpipewire-0.3-dev
		libpulse-dev libasound2-dev libusb-1.0-0-dev libspice-server-dev libgnutls28-dev libzstd-dev libvulkan1
		vulkan-tools mesa-vulkan-drivers libx11-dev libxext-dev libxrandr-dev libxcursor-dev libxi-dev libxfixes-dev
		libxss-dev libxtst-dev libxkbcommon-dev libwayland-dev libwayland-bin libdecor-0-dev libegl-dev libgl-dev
		libdrm-dev libgbm-dev libdbus-1-dev libudev-dev libgtk-3-dev tesseract-ocr openssh-client dosfstools mtools
		p7zip-full xorriso)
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
}

reims() {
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
	log "Building Reims vGPU on Vulkan, its QEMU, reims-ctl and reims-util (20-60 minutes the first time)"
	# Our own checks (agent-sim mac doctor) cover the host; Reims's refuse kernels before 7.2, which a CPU Vulkan
	# device doesn't need.
	(cd "$SRC" && REIMS_INSTALL_SKIP_HOST_CHECKS=1 scripts/install-ctl.sh --yes)
	local q
	q=$(readlink -f "$HOME/.local/share/reims-ctl/qemu/current/bin/qemu-system-x86_64")
	[ -x "$q" ] || die "the build left no qemu-system-x86_64"
	"$q" -device help 2>/dev/null | grep -q '"reims-graphics-pci"' || die "$q has no reims-graphics-pci"
	ln -sfn "$(dirname "$(dirname "$q")")" "$MAC_HOME/qemu"
	# the device's option ROM: without it the firmware's and OpenCore's screens stay black
	cp "$SRC/firmware/prebuilt/ReimsGraphics.rom" "$MAC_HOME/ReimsGraphics.rom"
	echo "QEMU: $q"
}

case "${1:-all}" in
deps) deps ;;
reims) reims ;;
all) deps && reims ;;
*) die "usage: $0 [deps|reims]" ;;
esac
log "Done. Next: agent-sim mac doctor"
