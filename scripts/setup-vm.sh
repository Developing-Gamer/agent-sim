#!/usr/bin/env bash
# Turn a fresh Linux x86-64 machine into one that runs an iOS phone with x86Sim, set up the way agent-sim
# measured fastest. Re-runnable: each step skips what is already done.
#
#   scripts/setup-vm.sh
#
# Environment:
#   X86SIM_VERSION   x86Sim release (default 0.8.1; a newer one is refused, scripts/x86sim-version.sh says why)
#   RUNTIME_BUILD    iOS runtime build from Apple's catalogue (default 24B8117, iOS 27.2); the phone is created on
#                    it, and a phone already made on another runtime needs another DEVICE
#   DEVICE, MODEL    the phone to create (default p, "iPhone 17 Pro")
#   FIDELITY=high    a phone that looks exactly like Apple's simulator: the model's own pixel density ("iPhone 17 Pro",
#                    3x) and every visual effect (blur, transparency, motion). The default, fast, draws at 2x with
#                    Reduce Transparency and Reduce Motion on: it scrolls faster (docs/BENCHMARKS.md).
#   FIDELITY=compact the same 402x874 points drawn at 1x ("iPhone 17 Pro (at 1x)"): a quarter of fast's pixels, so
#                    about 1.5 times the frame rate when several phones animate at once (docs/BENCHMARKS.md). Text and
#                    icons are coarser; the screen is what an agent sees when it asks for a screenshot.
#   AGENT_SIM_PATCH_X86SIM=0   keep x86Sim's own translator and Darling server (skips the fixes in patches/x86sim)
#   AGENT_SIM_HOST_MEMORY=0    leave swap alone (by default setup adds zram, compressed swap in RAM, and lets phones
#                              use it; several phones on one machine need it, docs/BENCHMARKS.md)
#
# Apple's iOS runtime is downloaded from Apple onto this machine (about 8 GB) and never leaves it.
set -Eeuo pipefail
# what x86Sim creates for the phone must not be group-writable (scripts/phone.sh says why)
umask 022

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/x86sim-version.sh"
X86SIM_VERSION=${X86SIM_VERSION:-$X86SIM_DEFAULT}
RUNTIME_BUILD=${RUNTIME_BUILD:-24B8117}
DEVICE=${DEVICE:-p}
FIDELITY=${FIDELITY:-fast}
case $FIDELITY in
high | fast | compact) ;;
*) echo "setup-vm.sh: FIDELITY is fast, high or compact" >&2; exit 2 ;;
esac
ROOT=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim}
X=$ROOT/x86sim-$X86SIM_VERSION/AppRun
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
CACHE=${X86SIM_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/x86sim}
. "$HERE/prefix-fs.sh"
. "$HERE/apt.sh"

log() { printf '\n==> %s  (%d:%02d)\n' "$*" $((SECONDS / 60)) $((SECONDS % 60)); }
die() { printf 'setup-vm.sh: %s\n' "$*" >&2; exit 1; }

log "Checking the machine"
[ "$(uname -m)" = x86_64 ] || die "x86Sim needs an x86-64 machine"
case $RUNTIME_BUILD in '' | *[![:alnum:]]*) die "RUNTIME_BUILD is a build like 24B8117, not '$RUNTIME_BUILD'" ;; esac
# awk reads all of ldd's output: with head, ldd could die of SIGPIPE and pipefail stopped the script silently
glibc=$(ldd --version 2>/dev/null | awk 'NR == 1' | grep -oE '[0-9]+\.[0-9]+$')
awk "BEGIN{exit !($glibc >= 2.39)}" || die "x86Sim needs glibc 2.39 or newer (Ubuntu 24.04+), found $glibc"
[ "$(nproc)" -ge 4 ] || echo "warning: fewer than 4 CPUs; the phone will be slow"

# The runtime's directory (runtimes/ios-<version>-<build>-arm64). The RuntimeRoot link in it is made only once the
# runtime is unpacked, so the link marks a complete runtime, whoever fetched it (this script or the x86Sim app).
runtime_dir() {
	local d
	for d in "$DATA"/runtimes/*-"$RUNTIME_BUILD"-arm64; do
		[ -x "$d/RuntimeRoot/usr/bin/defaults" ] && { echo "$d"; return 0; }
	done
	return 1
}
# The runtime is most of the work and needs nothing but curl, so it is downloaded and unpacked (agent-sim runtime-fetch)
# while the rest is installed. If that fails, for example because Apple changed the archive, x86Sim's own fetcher gets
# it: slower, one core, and it needs more room for its intermediate files.
AGENT_SIM=${AGENT_SIM_EXE:-$HERE/../bin/agent-sim}
FETCH_LOG=$ROOT/runtime-fetch.log
fetch=
if ! runtime_dir >/dev/null; then
	mkdir -p "$DATA/runtimes" "$ROOT"
	free_gb=$(df -BG --output=avail "$DATA" | tail -1 | tr -dc 0-9)
	# 18 GB for the runtime; x86Sim, the pre-translated code and the phone take 10 GB more, 12 while setup runs
	[ "$free_gb" -ge 32 ] || die "need 32 GB free in $DATA, have ${free_gb} GB"
	if [ -x "$AGENT_SIM" ]; then
		log "Downloading the iOS runtime $RUNTIME_BUILD from Apple (about 8 GB) in the background"
		"$AGENT_SIM" runtime-fetch "$RUNTIME_BUILD" "$DATA/runtimes" >"$FETCH_LOG" 2>&1 &
		fetch=$!
	fi
fi
x86sim=
if [ ! -x "$X" ]; then
	log "Downloading x86Sim $X86SIM_VERSION in the background"
	(
		tmp=$(mktemp -d)
		trap 'rm -rf "$tmp"' EXIT
		curl -fsSL --retry 3 -o "$tmp/x86sim.AppImage" \
			"https://github.com/x86sim/x86sim/releases/download/v$X86SIM_VERSION/x86sim-$X86SIM_VERSION-x86_64.AppImage"
		chmod +x "$tmp/x86sim.AppImage"
		# unpacked once, so it runs without FUSE
		cd "$tmp"
		./x86sim.AppImage --appimage-extract >/dev/null
		mkdir -p "$ROOT"
		rm -rf "$ROOT/x86sim-$X86SIM_VERSION"
		mv squashfs-root "$ROOT/x86sim-$X86SIM_VERSION"
	) &
	x86sim=$!
fi
# shellcheck disable=SC2086 # either may be empty
trap 'kill $fetch $x86sim 2>/dev/null || true' EXIT
wait_for_runtime() {
	if [ -n "$fetch" ]; then
		log "Waiting for the iOS runtime"
		tail -n +1 -f --pid="$fetch" "$FETCH_LOG" || true
		wait "$fetch" || echo "setup-vm.sh: that did not work; using x86Sim's own download instead" >&2
		fetch=
		RUNTIME_DIR=$(runtime_dir) && return 0
	fi
	free_gb=$(df -BG --output=avail "$DATA" | tail -1 | tr -dc 0-9)
	[ "$free_gb" -ge 45 ] || die "x86Sim's download needs 45 GB free in $DATA, have ${free_gb} GB"
	log "Downloading the iOS runtime $RUNTIME_BUILD from Apple (about 8 GB)"
	# Apple's CDN drops long downloads now and then; the fetch resumes where it stopped
	for attempt in 1 2 3 4 5; do
		"$X" shell -c "python3 cli/libexec/arm64/runtime-fetch.py fetch $RUNTIME_BUILD" && break
		[ "$attempt" = 5 ] && die "the runtime download failed 5 times"
		echo "download interrupted; resuming (attempt $((attempt + 1)) of 5)"
		sleep 5
	done
	RUNTIME_DIR=$(runtime_dir) || die "the runtime $RUNTIME_BUILD is not complete after the download"
	# it keeps the 8 GB disk image, which nothing reads again
	rm -rf "$RUNTIME_DIR/bundle"
}

have_vulkan_icd() {
	if [ -n "${VK_ICD_FILENAMES:-}" ]; then
		local icd
		IFS=: read -ra icds <<<"$VK_ICD_FILENAMES"
		for icd in "${icds[@]}"; do [ -f "$icd" ] && return 0; done
	fi
	compgen -G "/usr/share/vulkan/icd.d/*.json" >/dev/null || compgen -G "/etc/vulkan/icd.d/*.json" >/dev/null
}

have_runtime_packages() {
	for bin in python3 curl openssl jq ffmpeg patch; do
		command -v "$bin" >/dev/null || return 1
	done
	python3 -c "import PIL, dns" 2>/dev/null || return 1
	have_vulkan_icd
}

install_runtime_packages() {
	if have_runtime_packages; then
		echo "all required packages are already installed"
		return 0
	fi
	if command -v apt-get >/dev/null; then
		apt_get update -qq
		apt_get install -yqq \
			python3 python3-pil python3-dnspython curl openssl jq mesa-vulkan-drivers ffmpeg patch >/dev/null
	elif command -v pacman >/dev/null; then
		local pkgs=(python python-pillow python-dnspython curl openssl jq vulkan-swrast ffmpeg patch)
		# Arch ships libxml2.so.16, while x86Sim 0.5.2 links libxml2.so.2
		ldconfig -p 2>/dev/null | grep -q "libxml2\.so\.2" || pkgs+=(libxml2-legacy)
		sudo pacman -S --needed --noconfirm "${pkgs[@]}" >/dev/null
	elif command -v dnf >/dev/null; then
		sudo dnf install -y -q \
			python3 python3-pillow python3-dns curl openssl jq mesa-vulkan-drivers ffmpeg patch >/dev/null
	else
		die "missing packages (need python3 with PIL and dnspython, curl, openssl, jq, ffmpeg, patch and a Vulkan ICD) and no supported package manager (apt-get, pacman, dnf) found"
	fi
}

log "Installing packages"
install_runtime_packages

log "Keeping a user session for x86Sim's sockets and services"
# x86Sim puts sockets under /run/user/<uid> and runs phones as user services; without a login session (a server
# reached over SSH or an API) neither exists unless the user lingers.
if [ "$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || true)" != yes ]; then
	sudo loginctl enable-linger "$(id -un)"
fi
for _ in $(seq 20); do [ -S "/run/user/$(id -u)/bus" ] && break; sleep 0.5; done
export XDG_RUNTIME_DIR=/run/user/$(id -u)
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus

# File watchers. A program that watches files takes at least one of its user's inotify instances, of which Linux allows
# 128. A phone's programs hold about 30 of them after a boot and 40 to 64 once apps have run, so beside two or three
# phones Metro, `tsc --watch` or an editor finds none left ("EMFILE: too many open files, watch"). A higher limit costs
# nothing by itself; one that is higher already stays.
watchers=$(cat /proc/sys/fs/inotify/max_user_instances 2>/dev/null || true)
if [ -n "$watchers" ] && [ "$watchers" -lt 8192 ]; then
	log "Allowing more file watchers (inotify instances: $watchers, now 8192)"
	sudo=(sudo)
	[ -t 0 ] || sudo=(sudo -n)
	echo "fs.inotify.max_user_instances = 8192" | "${sudo[@]}" tee /etc/sysctl.d/60-agent-sim.conf >/dev/null &&
		"${sudo[@]}" sysctl -q -p /etc/sysctl.d/60-agent-sim.conf ||
		echo "setup-vm.sh: could not allow more file watchers (needs root)" >&2
fi

# Memory for several phones (docs/BENCHMARKS.md, "Eight phones and more"): a phone holds a few hundred MB it rarely
# touches, which compressed swap in RAM (zram, zstd: about 4 to 1 here) keeps at a quarter of the size, with no disk
# I/O. Some cloud images (Boat's among them) also forbid swap to every user service (user.slice MemorySwapMax=0): phones
# then never swap however much swap there is, and with eight phones on 16 GB the kernel killed a phone in most runs.
# AGENT_SIM_HOST_MEMORY=0 leaves the machine as it is.
if [ "${AGENT_SIM_HOST_MEMORY:-1}" = 1 ]; then
	log "Letting phones use compressed swap (zram)"
	sudo=(sudo)
	[ -t 0 ] || sudo=(sudo -n)
	# half of RAM as zram (its pages take about an eighth of RAM once compressed), set up again at every boot
	if ! grep -q '^/dev/zram' /proc/swaps; then
		"${sudo[@]}" tee /usr/local/sbin/agent-sim-zram >/dev/null <<-'SH' &&
		#!/bin/sh
		# agent-sim: compressed swap in RAM for phones (scripts/setup-vm.sh)
		grep -q '^/dev/zram' /proc/swaps && exit 0
		modprobe zram num_devices=1 || exit 0
		[ -e /sys/block/zram0 ] || exit 0
		echo zstd > /sys/block/zram0/comp_algorithm 2>/dev/null || true
		echo "$(($(awk '/^MemTotal/{print $2}' /proc/meminfo) / 2))K" > /sys/block/zram0/disksize
		mkswap /dev/zram0 >/dev/null && swapon -p 100 /dev/zram0
		SH
			"${sudo[@]}" chmod 755 /usr/local/sbin/agent-sim-zram &&
			"${sudo[@]}" tee /etc/systemd/system/agent-sim-zram.service >/dev/null <<-'UNIT' &&
			[Unit]
			Description=agent-sim: compressed swap in RAM (zram) for phones
			[Service]
			Type=oneshot
			RemainAfterExit=yes
			ExecStart=/usr/local/sbin/agent-sim-zram
			[Install]
			WantedBy=multi-user.target
			UNIT
			"${sudo[@]}" systemctl daemon-reload &&
			"${sudo[@]}" systemctl enable --now agent-sim-zram.service >/dev/null 2>&1 ||
			echo "setup-vm.sh: zram swap not set up (needs root and the zram module)" >&2
	fi
	# only once it is there: with a disk's swap alone, phones would swap to the disk and draw much slower
	if grep -q '^/dev/zram' /proc/swaps && [ "$(cat /sys/fs/cgroup/user.slice/memory.swap.max 2>/dev/null)" = 0 ]; then
		"${sudo[@]}" systemctl set-property user.slice MemorySwapMax=infinity ||
			echo "setup-vm.sh: could not allow swap for user services (needs root)" >&2
	fi
fi

if [ -n "$x86sim" ]; then
	log "Waiting for x86Sim"
	wait "$x86sim" || die "x86Sim $X86SIM_VERSION could not be downloaded"
	x86sim=
fi
"$X" version

if [ "${AGENT_SIM_PATCH_X86SIM:-1}" = 1 ]; then
	log "Putting agent-sim's fixes into x86Sim's translator and Darling server (patches/x86sim)"
	# before pre-translating: the pre-translated image is tied to the translator build
	"$HERE/patch-x86sim.sh"
fi

# x86Sim runs Darling either from a root-owned install under /opt/x86sim ("system" mode) or, when the kernel allows
# unprivileged user namespaces, through a namespace holder process ("userns" mode). In userns mode the first boot
# after the holder is (re)created stalls (x86Sim's docs/RELEASE.md), which happened after every VM restart; system
# mode has no holder. x86Sim picks system mode whenever this install is present and matches its DARLING_ID; after
# an x86Sim update changes that ID, it falls back to userns mode (or, where user namespaces are blocked, to an outdated
# system install) until Darling is installed again. sudo asks on a terminal; without one (an agent, a service) it must
# already be allowed. After patching, so it carries the patched translator and server.
S=$ROOT/x86sim-$X86SIM_VERSION/usr/share/x86sim
if [ "$(cat /opt/x86sim/darling/.x86sim-complete 2>/dev/null)" != "$(cat "$S/DARLING_ID")" ]; then
	log "Installing Darling for x86Sim's system mode (/opt/x86sim, root-owned)"
	sudo=(sudo)
	[ -t 0 ] || sudo=(sudo -n)
	if "${sudo[@]}" sh "$S/install-helper.sh" install "$S/darling" "$(cat "$S/DARLING_ID")"; then
		# a holder left from userns mode would keep being used by phones started before
		for f in "$CACHE"/userns-*.pid; do [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null; rm -f "$f"; done
	else
		echo "setup-vm.sh: Darling was not installed for system mode (needs root: run setup from a terminal); x86Sim" \
			"uses its user-namespace mode if it can, whose first boot after a restart stalls" >&2
	fi
fi

RUNTIME_DIR=$(runtime_dir) || wait_for_runtime
RUNTIME_ROOT=$RUNTIME_DIR/RuntimeRoot

# x86Sim 0.6 and later keep "fast" and "high" as a setting of the phone (x86sim fidelity); older releases need a
# device type that is the iPhone 17 Pro at 2x, which is added to their list.
NATIVE_FIDELITY=0
if "$X" x86sim --help 2>&1 | grep -q '^  fidelity'; then NATIVE_FIDELITY=1; fi
if [ "$FIDELITY" = compact ]; then
	# x86Sim has no 1x setting: a device type of its own, added to x86Sim's lists
	MODEL=${MODEL:-"iPhone 17 Pro (at 1x)"}
	"$HERE/add-1x-type.py" "$DATA/cli/lib/devicetypes-a64.json" "$DATA"/app/"$X86SIM_VERSION"*/cli/lib/devicetypes-a64.json \
		"$ROOT/x86sim-$X86SIM_VERSION"/usr/share/x86sim/payload/cli/lib/devicetypes-a64.json
elif [ "$NATIVE_FIDELITY" = 1 ]; then
	MODEL=${MODEL:-"iPhone 17 Pro"}
else
	case $FIDELITY in high) MODEL=${MODEL:-"iPhone 17 Pro"} ;; *) MODEL=${MODEL:-"iPhone 17 Pro (at 2x)"} ;; esac
fi
if [ "$NATIVE_FIDELITY" != 1 ]; then
log "Adding iPhone 17 Pro (at 2x): the iPhone 17 Pro's layout at 44% of the pixels"
types=$(ls "$DATA"/app/"$X86SIM_VERSION"*/cli/lib/devicetypes-a64.json | head -1)
python3 - "$types" <<'PY'
import json, sys
path = sys.argv[1]
types = json.load(open(path))
if "iPhone 17 Pro (at 2x)" not in types:
    t = dict(types["iPhone 17 Pro"])
    # the same 402x874 points: 2x instead of 3x, and the pitch with it
    t.update(w="804", h="1748", scale="2.000000", pitch="306.666667")
    types["iPhone 17 Pro (at 2x)"] = t
    json.dump(types, open(path, "w"), indent=1)
PY
fi

DIR=$DATA/var/device-a64-$DEVICE
if [ ! -d "$DIR" ]; then
	log "Creating the phone $DEVICE ($MODEL)"
	# on RUNTIME_BUILD: without --ios, x86Sim takes its default runtime whatever RUNTIME_BUILD says
	"$X" x86sim device create --model "$MODEL" --ios "$RUNTIME_BUILD" "$DEVICE"
	if [ "$NATIVE_FIDELITY" = 1 ]; then
		# compact is a device type, drawn as fast's fidelity
		(cd "$DATA" && X86SIM_DEVICE=$DIR "$X" x86sim fidelity "${FIDELITY/compact/fast}" >/dev/null)
	fi
elif [ -s "$DIR/runtime" ] && [[ $(<"$DIR/runtime") != *-"$RUNTIME_BUILD"-arm64 ]]; then
	die "$DEVICE runs $(<"$DIR/runtime"), not $RUNTIME_BUILD: pick another DEVICE for this runtime"
fi
# a phone made for an older release has the "(at 2x)" device type, which newer releases do not list: it becomes the
# plain model with x86Sim's own fast setting, which draws the same 402x874 points at 2x
if [ "$NATIVE_FIDELITY" = 1 ] && [ -f "$DIR/model" ] && [[ $(<"$DIR/model") == *" (at 2x)" ]]; then
	log "Moving $DEVICE to x86Sim's own fast setting (it used the iPhone 17 Pro at 2x device type of older releases)"
	model=$(<"$DIR/model")
	printf '%s\n' "${model% (at 2x)}" >"$DIR/model"
	(cd "$DATA" && X86SIM_DEVICE=$DIR "$X" x86sim fidelity fast >/dev/null)
fi

aot() { "$X" aot --device "$DATA/var/device-a64-$DEVICE" "$@"; }
# Reads the state of the pre-translated image: how many chunks of code it should have, how many of them are up to date,
# how many were left out because their builder failed, and whether a pass of the builders would find anything to do
aot_status() {
	local s
	s=$(aot status 2>/dev/null) || true
	image=$(grep -m1 '^image ' <<<"$s") || true
	chunks=0 good=0 failed=0
	[[ $image == "" || $image == *"(missing)" ]] && return
	[[ $s =~ ([0-9]+)" chunks: "([0-9]+)" up to date" ]] && chunks=${BASH_REMATCH[1]} good=${BASH_REMATCH[2]}
	[[ $s =~ ([0-9]+)" failed" ]] && failed=${BASH_REMATCH[1]}
	return 0
}
# Clears away what an earlier translator made in $1, x86Sim's cache for this runtime, as nothing reads it any more. The
# records of its image have to go as well: by them x86Sim gives each library the place it had before, and what then does
# not fit is left out (a quarter of the libraries after an update from 0.3.1).
drop_other_translators() {
	local now old
	[[ $image =~ ^"image "([0-9a-f]+-[0-9a-f]+)\.aot ]] || return 0
	now=${BASH_REMATCH[1]}
	find "$1" -maxdepth 1 -type f \( -name '*.bin' -o -name '*.live' -o -name '*.stubs' \) ! -name "$now.*" -delete \
		2>/dev/null || true
	old=$(jq -r '.image.file // empty' "$1/aot/manifest.json" 2>/dev/null) || true
	old=${old##*/}
	if [ -n "$old" ] && [ "$old" != "$now.aot" ]; then
		flock "$1/aot/lock" rm -rf "$1/aot/manifest.json" "$1/aot/chunks" "$1/$old" "$1/$old".*
	fi
}
# whether it has nearly all of its code, as last read
pretranslated() { [ "$chunks" != 0 ] && [ $((good * 10)) -ge $((chunks * 9)) ]; }
trained=$DIR/.agent-sim-trained
calm=$DIR/.agent-sim-settings-2
# Reduce Transparency and Reduce Motion (fast only): blurs and long animations are the costliest things to draw on a
# CPU. (App accessibility, which `agent-sim snapshot` reads, is on from the first program of every boot:
# patches/x86sim/0021.)
reduce_effects() {
	local reduce=true
	[ "$FIDELITY" = high ] && reduce=false
	for key in ReduceMotionEnabled EnhancedBackgroundContrastEnabled; do
		(cd "$DATA" && X86SIM_DEVICE=$DIR "$X" x86sim spawn "$RUNTIME_ROOT/usr/bin/defaults" \
			write com.apple.Accessibility "$key" -bool $reduce >/dev/null)
	done
	touch "$calm"
}
granted=$DIR/.agent-sim-granted
# The built-in apps get their permissions up front, as on a phone that has been set up: otherwise their prompts
# (location for Maps, contacts for Wallet...) show up, and x86Sim leaves them on screen over other apps. Apps you
# install still ask.
grant_builtin() {
	local apps
	apps=$(python3 - "$DIR/data/Library/SpringBoard/IconState.plist" <<'PY'
import plistlib, sys
out = []
def walk(v):
    if isinstance(v, str) and v.startswith("com.apple.") and v not in out:
        out.append(v)
    elif isinstance(v, (list, tuple)):
        for i in v: walk(i)
    elif isinstance(v, dict):
        for i in v.values(): walk(i)
walk(plistlib.load(open(sys.argv[1], "rb")))
print(" ".join(out))
PY
)
	# a program each, half a second to start: several at once
	(cd "$DATA" && X86SIM_DEVICE=$DIR xargs -P 8 -n 1 "$X" x86sim privacy grant all <<<"$apps" >/dev/null 2>&1) || true
	touch "$granted"
}
# Builds the image unless it has nearly all of its code. Every boot finds a little that would belong in it too (12,000
# of 11.5 million blocks after the first): that is not worth a new image, which the next boot has to lay out in memory
# before its first program runs, for 20 s and more. On every core: nothing else runs here. (x86Sim itself uses half of
# them, beside a phone.) When a pass fails, the image stays as it was, and is used.
pretranslate() {
	local jc=$CACHE/jc-$RUNTIME_BUILD sizes=$HERE/image-sizes-$RUNTIME_BUILD.txt before args=()
	rm -f "$jc/aot/measure.json" # of a setup that was stopped
	find "$jc" -maxdepth 1 -name '*.x86sim-spawn-*' -delete 2>/dev/null || true # left by spawned programs before patches/x86sim/0048
	aot_status
	drop_other_translators "$jc"
	! pretranslated || return 0
	log "Pre-translating the runtime's code, so the phone does not translate it as it runs"
	if [ "$failed" -gt 0 ]; then
		# most of the image on machines set up before patches/x86sim/0011; the builders do not try them again themselves
		if [ -n "$(systemctl --user list-units 'agent-sim-phone-*' --state=active --no-legend 2>/dev/null)" ]; then
			echo "setup-vm.sh: $failed of $chunks chunks of the image failed to build before; stop the phones and run" \
				"setup again to build them" >&2
			return 0
		fi
		echo "$failed of $chunks chunks failed to build before; building all of them again"
		args=(--only / --force)
	fi
	# the builders run in a Darling prefix of their own
	wait_restored "$CACHE"
	drop_fallback_prefix "$CACHE/a64testprefix"
	if [ -f "$sizes" ]; then
		# What the code of each library takes, measured: all of it fits, in one pass. x86Sim's own estimate is twice
		# that until it has built a library, so its first pass takes half of the code and later ones build it again.
		mkdir -p "$jc/aot"
		jq -Rn '{chunks: [inputs | capture("^(?<kb>[0-9]+) (?<name>.+)$") | (.kb | tonumber * 1024) as $bytes |
			{name, hot_used: $bytes, used: $bytes}]}' "$sizes" >"$jc/aot/measure.json"
		# One small library first: x86Sim makes a few system libraries itself, which every process uses, and knows them
		# once a builder has run.
		compgen -G "$jc/*.stubs" >/dev/null ||
			aot update --workers 1 --only CBORLibrary.framework/CBORLibrary >/dev/null 2>&1 || true
	fi
	# without the sizes a pass knows how big the code of the one before became, and fills the room left
	for _ in 1 2 3 4; do
		before=$good
		aot update --workers "$(nproc)" "${args[@]}" ||
			echo "setup-vm.sh: a pre-translation pass failed; the phone runs on the image as it is" >&2
		args=()
		aot_status
		if [[ $image == *"(current)" ]] || [ "$good" -le "$before" ]; then break; fi
	done
	rm -f "$jc/aot/measure.json"
	echo "$image"
}
# The first boot would take Metal's executable out of the runtime's shared cache, 5 s on one core: done beside the image
A64_RUNTIME=$RUNTIME_ROOT "$X" shell -c cli/libexec/arm64/ensure-metal-framework.sh >/dev/null 2>&1 &
metal=$!
pretranslate
wait "$metal" || true # the boot does it then
if [ ! -e "$trained" ] || [ ! -e "$calm" ] || [ ! -e "$granted" ]; then
	log "Booting the phone once: it sets itself up, gets Reduce Transparency and Motion, and its apps' permissions"
	"$HERE/phone.sh" start "$DEVICE"
	TIMEOUT=1800 "$HERE/phone.sh" wait "$DEVICE"
	reduce_effects
	grant_builtin
	"$HERE/phone.sh" stop "$DEVICE"
	touch "$trained"
	# an x86Sim that ships no list of the code phones run most knows it only from that boot
	pretranslated || pretranslate
fi

log "Done. Start the phone with:  scripts/phone.sh start $DEVICE && scripts/phone.sh wait $DEVICE"
