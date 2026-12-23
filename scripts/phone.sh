#!/usr/bin/env bash
# Start, stop or wait for an x86Sim phone with agent-sim's settings.
#
#   scripts/phone.sh start [DEVICE]    boot DEVICE (default p) in the background
#   scripts/phone.sh wait [DEVICE]     block until its home screen is up and lists its icons (prints the seconds it took)
#   scripts/phone.sh stop [DEVICE]
#   scripts/phone.sh status [DEVICE]
#
# Settings, each overridable from the environment (docs/BENCHMARKS.md has the measurements):
#   X86SIM_METAL=backboardd,iconservicesagent
#                             Metal on Mesa's CPU Vulkan driver (lavapipe) for these processes: backboardd draws the
#                             screen (smoother scrolling than software drawing); iconservicesagent renders icons with
#                             Core Image, which has no context without a Metal device (the agent crashed on every
#                             Settings row icon and left them gray)
#   LP_NUM_THREADS            lavapipe's threads: two fewer than the CPUs, 2 to 6
#   AGENT_SIM_VKWAIT=1        on a CPU Vulkan driver, sleep while a frame is drawn where Mesa spins (hooks/vkwait.c); not
#                             with Vulkan layers of your own (VK_LAYER_PATH, VK_INSTANCE_LAYERS)
#   AGENT_SIM_UNWATCHED_FPS=2 frames a second for an animation nobody looks at: a screen that has moved for ten seconds
#                             and that nobody has looked at for as long (hooks/frames.c); =0 draws it at full speed
#   A64_JOBS=slim             x86Sim's smaller list of background services
#   AGENT_SIM_SERVICES=apps   which services to add to that list (see APPS_JOBS below; =lean for what the built-in apps
#                             need, =min for sleepd alone: Safari and the Settings app open, Photos and Wallet do not)
#   AGENT_SIM_EXTRA_JOBS      launchd labels to run on top of that list instead (space-separated). The lean set adds back
#                             what slim leaves out but the phone needs: sleepd (without it SpringBoard retries
#                             reaching it about 780 times a second and keeps more than a core busy at rest), and the
#                             services Photos, Wallet, Watch and Remote need (assetsd, passd, financed,
#                             nanoregistryd, accounts, media, tvremoted) and Maps asks for without a pause (geod, navd).
#   AGENT_SIM_HOOKS=1         load agent-sim's hooks (hooks/prebuilt) into SpringBoard, backboardd and apps
#   AGENT_SIM_SIRI_ASSETS=0   what iOS downloads for Siri by itself is left out (siri_assets below); =1 lets it come
#   AGENT_SIM_KSM=1           share identical memory pages with other phones (KSM, when the kernel's is on)
#   A64_BOOTWATCH=0           x86Sim's boot watchdog off: it restarts a phone with no frame 180 s into its boot,
#                             through x86Sim's MCP server and so outside this unit, which a first boot on a slower
#                             host (496 s on a 10-vCPU VM without a GPU) always hits; `wait` below has a stall check
#                             of its own
#   X86SIM_IO_MAX=0           x86Sim's desktop throttle off: by default it runs the phone in a scope with disk reads
#                             and writes capped at 40 MB/s and low CPU and IO weight, which on a server only slows
#                             cold boots (and moves the phone out of this unit's accounting)
#   AGENT_SIM_PAUSE_AFTER=60  pause the phone once nobody has used it for this many seconds: the kernel stops its
#                             processes (`freeze` below), so it uses no CPU, and any agent-sim command wakes it in a few
#                             milliseconds. A command at work, a touch, a viewer, a test run, an app that computes, loads
#                             or plays audio all count as use (crates/agent-sim/src/idle.rs). Clocks go on meanwhile, as
#                             on a locked phone: timers that ran out fire when it wakes. =0 never pauses it. A phone
#                             that an app at work keeps awake gets a tenth of a build's CPU share while nobody uses it
#   AGENT_SIM_WATCH=1         a watchdog beside the phone (`agent-sim watch`) restarts backboardd, or the phone, when
#                             the touch socket stops being served after the boot; =0 leaves a stopped phone as it is
#   AGENT_SIM_HOST_MEMORY=1   let the phone swap to compressed RAM (zram, which scripts/setup-vm.sh sets up): some cloud
#                             images forbid swap to every user service at boot (user.slice memory.swap.max=0, which
#                             Boat writes again at every resume); without swap the kernel killed one phone in most
#                             runs of eight on 16 GB. Only when zram swap is on and sudo needs no password; =0 leaves it.
#                             The memory of a phone that has been paused for five minutes is moved there at once
#                             (crates/agent-sim/src/watch.rs), =0 leaves that too
# The frame ring lives under x86Sim's cache directory (~/.cache/x86sim) rather than /run/user: x86Sim's container does not always see the host's
# /run/user (no login session on a server), and then no frame ever reaches the host.
set -Eeuo pipefail
# Files and folders x86Sim makes for the phone must not be group-writable: since x86Sim 0.7.2 the boot creates
# System/Library/LaunchDaemons in the phone's Darling prefix, and Darling's launchd loads no system daemon from a folder
# others can write. Under a umask of 0002 (Ubuntu's default for a user with their own group) the phone then never drew
# a frame. The phone's systemd unit gets the same umask below (it takes the user manager's, not this shell's).
# x86Sim 0.7.5 and later write those folders correctly under umask 002 themselves (a 0.8.1 phone made without this
# umask boots and draws), so this only matters for 0.7.2 to 0.7.4.
umask 022

ACTION=${1:?usage: phone.sh start|wait|stop|status [DEVICE]}
DEVICE=${2:-${DEVICE:-p}}
ROOT=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim}
SELF=$(readlink -f "${BASH_SOURCE[0]}")
. "$(dirname "$SELF")/x86sim-version.sh"
X86SIM_VERSION=${X86SIM_VERSION:-$(installed_x86sim "$ROOT")}
X=$ROOT/x86sim-$X86SIM_VERSION/AppRun
# x86Sim's data and cache directories, as its AppRun picks them
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
CACHE=${X86SIM_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/x86sim}
DIR=$DATA/var/device-a64-$DEVICE
RINGS=$CACHE/rings
RING=$RINGS/x86sim-a64-$DEVICE-simfb.ring
UNIT=agent-sim-phone-$DEVICE
READY=$(dirname "$SELF")/phone-ready.py
. "$(dirname "$SELF")/prefix-fs.sh"

[ -x "$X" ] || { echo "phone.sh: x86Sim is not installed; run scripts/setup-vm.sh" >&2; exit 1; }
[ -d "$DIR" ] || { echo "phone.sh: no device $DEVICE at $DIR" >&2; exit 1; }
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export DBUS_SESSION_BUS_ADDRESS=${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}

# the unit that looks after the phone (`watch` below) and the file that is there while it brings the phone back
# (`heal`); agent-sim's touch and key commands wait while it is there instead of failing
WATCH_UNIT=agent-sim-watch-$DEVICE
HEALING=$DIR/.agent-sim-healing
# The agent-sim program, whose `watch` looks after the phone: the one that runs this script, else the one installed
# beside it, else a checkout's build
agent_sim() {
	local b src
	src=$(dirname "$(dirname "$SELF")")
	for b in "${AGENT_SIM_EXE:-}" "$src/bin/agent-sim" "$src/target/release/agent-sim" "$(command -v agent-sim || true)"; do
		[ -f "$b" ] && [ -x "$b" ] && { echo "$b"; return; }
	done
	return 1
}

# The phone's cgroup directory (its unit's), when it runs
cgroup_dir() {
	local cg
	cg=$(systemctl --user show -p ControlGroup --value "$UNIT" 2>/dev/null) || return 1
	[ -n "$cg" ] && [ -e "/sys/fs/cgroup$cg/cgroup.freeze" ] && echo "/sys/fs/cgroup$cg"
}
# Whether the phone is paused (`freeze`): its processes are stopped by the kernel and use no CPU
frozen() {
	local cg
	cg=$(cgroup_dir) || return 1
	grep -q '^frozen 1' "$cg/cgroup.events" 2>/dev/null
}
thaw_phone() {
	local cg
	cg=$(cgroup_dir) || return 0
	echo 0 >"$cg/cgroup.freeze" 2>/dev/null || true
}
# The phone counts as in use for as long as this script runs: a shared lock on the file that `agent-sim watch` locks for
# itself before it pauses the phone (crates/agent-sim/src/device.rs). One that is paused is woken.
use_phone() {
	local d
	d=/run/user/$(id -u)/agent-sim
	if mkdir -p "$d" 2>/dev/null && [ -w "$d" ]; then
		exec 8>>"$d/$DEVICE.use"
		flock -s 8
	fi
	thaw_phone
}

stop_phone() {
	# whether anything of the phone is left to stop: its unit, or Darling's server
	local left=1
	[ "$(systemctl --user show -p ActiveState --value "$UNIT" 2>/dev/null)" != inactive ] || server_up || left=0
	# a paused phone's processes could not take the stop signal
	thaw_phone
	# a restart by the watchdog itself (AGENT_SIM_IN_WATCH) keeps the watchdog running
	[ -n "${AGENT_SIM_IN_WATCH:-}" ] || systemctl --user stop "$WATCH_UNIT" 2>/dev/null || true
	systemctl --user reset-failed "$WATCH_UNIT" 2>/dev/null || true
	systemctl --user stop "$UNIT" 2>/dev/null || true
	# x86Sim's stop ends what outlives the unit; the boot script does the same before it starts a phone. It looks at
	# every process of the machine (over a second), so not when nothing of the phone runs.
	[ "$left" = 0 ] ||
		"$X" shell -c "A64_DEVICE=$DIR A64_STOP_ONLY=1 cli/libexec/arm64/boot-a64.sh" >/dev/null 2>&1 || true
	# Darling's system mode leaves root-owned processes (fuse-overlayfs) in the unit, which the user's systemd cannot
	# end; the unit then stays loaded and the next start is refused ("already loaded"). Only this unit's processes,
	# and only when sudo needs no password.
	local cg procs
	cg=$(systemctl --user show -p ControlGroup --value "$UNIT" 2>/dev/null || true)
	if [ -n "$cg" ] && [ -r "/sys/fs/cgroup$cg/cgroup.procs" ]; then
		procs=$(cat "/sys/fs/cgroup$cg/cgroup.procs" 2>/dev/null || true)
		[ -z "$procs" ] || sudo -n kill -9 $procs 2>/dev/null || true
	fi
	systemctl --user reset-failed "$UNIT" 2>/dev/null || true
}

# Whether x86Sim's own settings file (x86sim.env, or $X86SIM_CONFIG) sets KEY. x86Sim reads that file when the phone
# boots and lets the environment override it, so agent-sim's default for KEY is passed only when the file is silent.
x86sim_config_sets() {
	local cfg=${X86SIM_CONFIG:-$DATA/x86sim.env}
	[ -f "$cfg" ] && grep -Eq "^[[:space:]]*(export[[:space:]]+)?$1=" "$cfg"
}

# Per-program environment that x86Sim applies as each phone process starts (launchd jobs and XPC services do not get
# the boot environment). WebKit's web content process reserves a 16 GB "Gigacage" at startup; under x86Sim that
# reservation fails and every page crashes ("Could not allocate gigacage memory"). WebKit's own switch turns it off.
PENV=$CACHE/a64-penv
LEAN_JOBS="com.apple.sleepd com.apple.assetsd com.apple.passd com.apple.financed com.apple.nanoregistryd
	com.apple.accountsd com.apple.amsaccountsd com.apple.mediaremoted com.apple.sharingd com.apple.medialibraryd
	com.apple.geod com.apple.navd com.apple.tvremoted"
# AGENT_SIM_SERVICES=apps (the default): also every service x86Sim's standard list has that only starts when asked
# for (Spotlight, notifications, pasteboard, contacts, calendars, StoreKit, Siri's, StatusKit...), locationd, and akd
# (Apple Account: Sign in with Apple and Settings' account sign-in fail without it, not in x86Sim's lists), so
# apps under test find what they find on a device (docs/BENCHMARKS.md has the cost: a few seconds of boot, about
# 300 MB and 0.2 cores at rest). =lean: only the services the built-in apps need to open.
# PosterBoard is x86Sim's `wallpaper` feature, off by default: the phone shows a still picture of its wallpaper, and the
# live one, the wallpaper gallery and StandBy's backdrop need {"features": {"wallpaper": true}} in the phone's
# features.json. With it off PosterBoard runs only at a boot that finds no such picture yet (patches/x86sim/0022).
# Five of all these are there because what looks for them does not take no for an answer. HomeKit's homed asked for
# rapportd's com.apple.CompanionLink two minutes after the boot and twice as often every two minutes from then on: 100 000
# times a minute after 40 minutes, with more than a core and 1 GB. Maps asked for navd 1600 times a second for as long as
# it was open (in the lean set for geod too), Settings' Siri page for generativeexperiencesd 2000 times a second, and
# Remote for tvremoted 500 times a second until it ended itself. (x86Sim's standard list has geod and navd, and since
# commits 7092f3f7 and 594b08aa rapportd and generativeexperiencesd, for the same reason.)
# Four more only start when an app asks for them, and without them what it asked for never comes: ImageConversionService
# and VideoConversionService turn a picked photo or video into the form an app wants (HEIC to JPEG, for a web page too),
# ShortcutsUI has to be there while an App Shortcut runs, and ClockAngel shows an AlarmKit alarm. (As x86Sim's list
# since commits a347673f, d473d85b and 86c5afa3. Its audio.systemsoundserver-simd is left out: it makes system sounds
# audible, for 90 to 135 MB from the first one on, and locking the screen is one.)
APPS_JOBS="
	com.apple.assetsubscriptiond com.apple.assistant_cdmd
	com.apple.akd com.apple.AuthenticationServicesCore.AuthenticationServicesAgent com.apple.backgroundassets.user
	com.apple.calaccessd com.apple.campo com.apple.contactsd com.apple.CoreAuthentication.daemon
	com.apple.corespeechd com.apple.corespotlightservice com.apple.ctkd com.apple.DesktopServicesHelper
	com.apple.devicecheckd com.apple.devicemanagementclient.managedappsd com.apple.dmd com.apple.DragUI.druid
	com.apple.FileProvider com.apple.finhealthd com.apple.GameController.gamecontrollerd com.apple.gamed
	com.apple.gamesaved com.apple.generativeexperiencesd com.apple.healthappd com.apple.homed
	com.apple.installcoordinationd com.apple.linkd com.apple.liveactivitiesd
	com.apple.LocalAuthenticationUIService com.apple.locationd
	com.apple.managedappdistributiond com.apple.managedconfiguration.profiled com.apple.Maps.mapssyncd
	com.apple.mediaanalysisd com.apple.mediaanalysisd.service com.apple.midiserver-sim com.apple.mobileassetd
	com.apple.nanotimekitcompaniond com.apple.pasteboard.pasted com.apple.PointerUI.pointeruid
	com.apple.PosterBoard com.apple.quicklook.ThumbnailsAgent com.apple.rapportd com.apple.ScreenTimeAgent
	com.apple.searchd com.apple.sharinguiservice com.apple.shazamd com.apple.siriactionsd com.apple.siriinferenced
	com.apple.siriknowledged com.apple.sirittsd com.apple.StatusKitAgent com.apple.storekitd
	com.apple.syncdefaultsd com.apple.telephonyutilities.callservicesd com.apple.translationd
	com.apple.UsageTrackingAgent com.apple.usernotificationsd com.apple.videosubscriptionsd com.apple.voiced
	com.apple.photos.ImageConversionService com.apple.photos.VideoConversionService com.apple.ShortcutsUI
	com.apple.ClockAngel"
case ${AGENT_SIM_SERVICES:-apps} in
min) DEFAULT_EXTRA_JOBS=com.apple.sleepd ;;
lean) DEFAULT_EXTRA_JOBS=$LEAN_JOBS ;;
*) DEFAULT_EXTRA_JOBS="$LEAN_JOBS $APPS_JOBS" ;;
esac
DEFAULT_EXTRA_JOBS=$(echo $DEFAULT_EXTRA_JOBS)
# agent-sim's own hooks (hooks/, built for the simulator), on top of the libraries x86Sim inserts into every process:
# the accessibility reader in every process (inert until UIKit is loaded and `agent-sim snapshot` asks), and in
# SpringBoard also the one that dismisses a permission prompt whose app has quit (docs/KNOWN_ISSUES.md).
HOOKS=$(cd "$(dirname "${BASH_SOURCE[0]}")/../hooks/prebuilt" 2>/dev/null && pwd || true)
# The file that names them is shared by all phones, and every program of every phone reads it as it starts. So it is made
# aside, by one phone.sh at a time, and renamed into place: a program that started while it was written where it lies (an
# app on one phone, as another phone booted or got an app) came up without the hooks, and `snapshot` could not read it.
ensure_penv() {
	local new=$PENV.new
	mkdir -p "$(dirname "$PENV")"
	{
		flock 9
		cp "$PENV" "$new" 2>/dev/null || : >"$new"
		PENV=$new write_penv
		mv -f "$new" "$PENV"
	} 9>>"$PENV.lock"
}
write_penv() {
	grep -qs '^com.apple.WebKit.WebContent .*GIGACAGE_ENABLED=0' "$PENV" ||
		echo "com.apple.WebKit.WebContent GIGACAGE_ENABLED=0" >>"$PENV"
	local keep base h log="" fps=${AGENT_SIM_UNWATCHED_FPS:-2}
	keep=$(grep -v 'libagentsim-\|agentsim-live-room' "$PENV" || true)
	printf '%s\n' "$keep" | sed '/^$/d' >"$PENV"
	live_room_lines
	[ "${AGENT_SIM_HOOKS:-1}" = 1 ] && [ -f "$HOOKS/libagentsim-ax.dylib" ] || return 0
	case $HOOKS in *[[:space:]]*) echo "phone.sh: hooks skipped: their path has a space ($HOOKS)" >&2; return 0 ;; esac
	base=$(sed -n 's/^DYLD_INSERT_LIBRARIES=//p' "$DIR/sim.env")
	h=/Volumes/SystemRoot$HOOKS
	[ -n "${AGENT_SIM_HOOK_LOG:-}" ] && log=" AGENT_SIM_HOOK_LOG=$AGENT_SIM_HOOK_LOG"
	# X86SIM_A64_DYLD_INSERT_LIBRARIES is the name launchd's DYLD_INSERT_LIBRARIES has in a process's environment here, so
	# this takes the place of the phone's own list. As DYLD_INSERT_LIBRARIES it would come after the list a launch
	# brings itself (X86SIM_A64_GENV_DYLD_INSERT_LIBRARIES), and with x86Sim 0.8.1's own translator the last one counts:
	# the library that loads an app's unit tests into it was left out, and no test ever started (issue #73).
	# a later line wins for a program it names: SpringBoard's comes after the one for every program
	echo "* X86SIM_A64_DYLD_INSERT_LIBRARIES=${base:+$base:}$h/libagentsim-ax.dylib" >>"$PENV"
	[ "$fps" -gt 0 ] 2>/dev/null && [ -f "$HOOKS/libagentsim-frames.dylib" ] &&
		echo "backboardd X86SIM_A64_DYLD_INSERT_LIBRARIES=${base:+$base:}$h/libagentsim-ax.dylib:$h/libagentsim-frames.dylib AGENT_SIM_UNWATCHED_MS=$((1000 / fps))" >>"$PENV"
	# AGENT_SIM_SB_EXTRA: more libraries (Darling paths, ':'-separated) and settings for SpringBoard, for debugging
	echo "SpringBoard X86SIM_A64_DYLD_INSERT_LIBRARIES=${base:+$base:}$h/libagentsim-ax.dylib:$h/libagentsim-springboard.dylib${AGENT_SIM_SB_EXTRA:+:$AGENT_SIM_SB_EXTRA}$log" >>"$PENV"
}

# What Siri and Spotlight's sentence parser know about language is not in the iOS runtime. iOS downloads it while a
# phone boots for the first time, about 400 MB and 870 on disk, and every copy of the phone carries it too. Siri does
# not open here (docs/KNOWN_ISSUES.md), and Spotlight finds the same without it. iOS's asset daemon reads the server
# for one kind of asset from its preferences, so these kinds get one where nobody answers; all others come as before.
siri_assets() {
	python3 -I - "$DIR/data/Library/Preferences/com.apple.MobileAsset.plist" "${AGENT_SIM_SIRI_ASSETS:-0}" <<'PY' ||
import os, plistlib, sys
path, wanted = sys.argv[1], sys.argv[2] == "1"
nobody = "http://127.0.0.1:9/"
try:
    with open(path, "rb") as f:
        old = plistlib.load(f)
except FileNotFoundError:
    old = {}
new = {k: v for k, v in old.items() if v != nobody}
if not wanted:
    for kind in ("Siri.Understanding", "Siri.UnderstandingASRHammer",
                 "SearchQueryUnderstanding", "SearchQueryUnderstandingOverrides"):
        new.setdefault("PallasUrlOverrideV2-com.apple.MobileAsset.UAF." + kind, nobody)
if new != old:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    os.umask(0o077)  # as iOS writes it
    with open(path + ".new", "wb") as f:
        plistlib.dump(new, f, fmt=plistlib.FMT_BINARY)
    os.replace(path + ".new", path)
PY
		echo "phone.sh: $DEVICE: could not write the asset daemon's preferences; iOS will download Siri's data" >&2
}

# Darling's prefix (the container's root overlay, a cache) is made for one of x86Sim's two modes: one from the
# user-namespace mode is owned by the user, and system-mode Darling refuses it ("workdir/private must be a directory
# that only root can use"). A prefix from the other mode is removed; Darling makes a new one. With
# X86SIM_DARLING_MODE=userns, x86Sim runs user-namespace mode even when the system install exists, and the prefix is
# the right one.
fix_prefix() {
	local pre=$CACHE/a64prefix-$DEVICE
	wait_restored "$CACHE"
	drop_fallback_prefix "$pre"
	# a restart after the phone drew no frame: the prefix (a cache) can be left broken by a machine that went down with
	# the phone running, and Darling's server then dies at every start; it is made anew
	if [ "${AGENT_SIM_FRESH_PREFIX:-0}" = 1 ] && [ -e "$pre" ]; then
		echo "phone.sh: $DEVICE: making a new Darling prefix" >&2
		rm -rf "$pre" "$pre.workdir" 2>/dev/null || sudo -n rm -rf "$pre" "$pre.workdir" || true
	fi
	# a prefix made under umask 0002 has group-writable system folders, which launchd refuses (see umask above)
	[ -d "$pre/System" ] && find "$pre/System" -maxdepth 3 -type d -user "$(id -u)" -perm /022 -exec chmod go-w {} + 2>/dev/null
	[ -e /opt/x86sim/darling/.x86sim-complete ] || return 0
	[ "${X86SIM_DARLING_MODE:-auto}" != userns ] || return 0
	[ -d "$pre.workdir/private" ] && [ "$(stat -c %u "$pre.workdir/private")" != 0 ] || return 0
	echo "phone.sh: $DEVICE's Darling prefix is from x86Sim's user-namespace mode; making a new one" >&2
	rm -rf "$pre" "$pre.workdir" 2>/dev/null || sudo -n rm -rf "$pre" "$pre.workdir"
}

# The RuntimeRoot of the runtime this phone boots: <device>/runtime names its runtimes/ directory (x86Sim's device
# create writes it). A phone without one boots x86Sim's default runtime: the first one installed is taken.
runtime_root() {
	local rr
	if [ -s "$DIR/runtime" ]; then
		rr=$DATA/runtimes/$(<"$DIR/runtime")/RuntimeRoot
		[ -x "$rr/usr/bin/defaults" ] && echo "$rr"
		return
	fi
	for rr in "$DATA"/runtimes/*/RuntimeRoot; do
		[ -x "$rr/usr/bin/defaults" ] && { echo "$rr"; return; }
	done
	return 1
}

# On x86Sim before 0.8, apps and ExtensionKit extensions translate their own code as they run, without x86Sim's
# pre-translated image, in a full code cache of their own. x86Sim gives each process one code cache of at most 2000 MB
# and puts the image (up to about 1736 MB) in it, leaving about 260 MB for what the process translates itself. With app
# accessibility on, which snapshot needs, apps ran past that (SpringBoard, Safari, Maps, Photos, Files, the photo
# picker): dynarmic stopped them ("shared code cache full"), and SpringBoard restarted over and over. Since 0.8.0 such
# an app goes on in a second code cache of 2016 MB, so every program uses the image and shares its memory.
# AGENT_SIM_JIT_LIVE=1 or =0 sets it for any release. Programs are named by executable, from the runtime's and the
# installed apps' bundles.
live_room_lines() {
	local live=0
	[[ $X86SIM_VERSION != 0.[0-7].* ]] || live=1
	[ "${AGENT_SIM_JIT_LIVE:-$live}" = 1 ] || return 0
	local rr
	rr=$(runtime_root) || rr=
	python3 -I - "$rr" "$DIR/data/Containers/Bundle/Application" <<'PY' >>"$PENV" || true
import glob, os, plistlib, sys
rr, installed = sys.argv[1:3]
roots = []
if rr:
    roots += glob.glob(os.path.join(rr, "Applications", "*.app"))
    roots += glob.glob(os.path.join(rr, "System/Library/CoreServices", "*.app"))
    roots += glob.glob(os.path.join(rr, "System/Library/ExtensionKit/Extensions", "*.appex"))
roots += glob.glob(os.path.join(installed, "*", "*.app"))
# apps and ExtensionKit's extensions (the photo picker, web content...); not the widget and plug-in bundles inside
# apps and frameworks, many of which run at idle and are better off sharing the image
bundles = roots
names = set()
for b in bundles:
    try:
        with open(os.path.join(b, "Info.plist"), "rb") as f:
            exe = plistlib.load(f).get("CFBundleExecutable")
    except Exception:
        continue
    if exe and " " not in exe:
        names.add(exe)
for n in sorted(names):
    print(f"{n} X86SIM_A64_AOT=0 X86SIM_A64_CODECACHE_MB=2000 agentsim-live-room")
PY
}

# `agent-sim snapshot` reads what UIKit describes, and UIKit describes controls only while app accessibility is on
# (as Accessibility Inspector turns it on in Apple's simulator). x86Sim's boot script turns it off, except with
# A64_APP_ACCESSIBILITY=1 (patches/x86sim/0021), which `start` sets. On a phone's first boot a preferences migration
# can reset both keys to 0 too, and every snapshot is then empty (issue #8): this writes them back, and a running phone
# takes the change at once.
# A UI test leaves both at 0 too: XCTest turns them on for its session and off as that ends, which can be two seconds
# after `x86sim test` has returned. With "session" this waits for the end of one first, 5 s at most.
ensure_accessibility() {
	local rr cur key off=0 open=0 i
	rr=$(runtime_root) || return 0
	for ((i = 0; i < 15; i++)); do
		cur=$(cd "$DATA" && X86SIM_DEVICE=$DIR "$X" x86sim spawn "$rr/usr/bin/defaults" read com.apple.Accessibility 2>/dev/null) || true
		if [ "${1:-}" = session ] && grep -q "^ *AutomationEnabled = 1;" <<<"$cur"; then
			open=1
		elif [ "$open" = 1 ]; then
			open=0 # one more look: the keys may go one after another
		else
			break
		fi
		sleep 0.2
	done
	for key in ApplicationAccessibilityEnabled AccessibilityEnabled; do
		grep -q "^ *$key = 1;" <<<"$cur" || off=1
	done
	[ "$off" = 1 ] || return 0
	for key in ApplicationAccessibilityEnabled AccessibilityEnabled; do
		(cd "$DATA" && X86SIM_DEVICE=$DIR "$X" x86sim spawn "$rr/usr/bin/defaults" write com.apple.Accessibility "$key" -bool true >/dev/null 2>&1) || true
	done
	echo "phone.sh: $DEVICE: turned on app accessibility (it was off)" >&2
}

# Whether SpringBoard describes its icons, as `agent-sim snapshot` reads them: app accessibility is on, agent-sim's hook
# is loaded, and SpringBoard has time to answer. Waits up to $1 s. Without the hooks there is nothing to ask.
icons_up() {
	local cg
	[ "${AGENT_SIM_HOOKS:-1}" = 1 ] && cg=$(cgroup_dir) && "$READY" icons "$DIR" "$cg" "$1"
}

# Whether simhid (the phone's touch and key socket) accepts connections. Now and then a phone reaches the home screen
# with simhid never listening (one phone in eight on a cold pool start), and every touch then fails until the phone is
# restarted. Waits up to ${1:-30} s for it.
simhid_up() {
	local end=$(($(date +%s) + ${1:-30}))
	until python3 -I -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.settimeout(2); s.connect(sys.argv[1])' \
		"$DIR/data/simhid.sock" 2>/dev/null; do
		[ "$(date +%s)" -lt "$end" ] || return 1
		sleep 0.2
	done
}

# The phone's backboardd processes (they serve simhid), from the unit's cgroup
backboardd_pids() {
	local cg p
	cg=$(systemctl --user show -p ControlGroup --value "$UNIT" 2>/dev/null) || return 0
	[ -n "$cg" ] || return 0
	for p in $(cat "/sys/fs/cgroup$cg/cgroup.procs" 2>/dev/null); do
		[ "$(cat "/proc/$p/comm" 2>/dev/null)" = backboardd ] && echo "$p"
	done
	return 0
}

# Whether a live backboardd listens on the touch socket. Read from /proc (that process's own network namespace)
# rather than by connecting: a probe connection would start and end a client thread in backboardd every few seconds.
touch_served() {
	local sock p st
	sock=$(readlink -f "$DIR/data/simhid.sock" 2>/dev/null) || sock=$DIR/data/simhid.sock
	for p in $(backboardd_pids); do
		st=$(awk '{print $3}' "/proc/$p/stat" 2>/dev/null) || continue
		case $st in Z | X | T | t) continue ;; esac
		# Flags 00010000: a listening socket
		awk -v s="$sock" '$4 == "00010000" && $8 == s { f = 1 } END { exit !f }' "/proc/$p/net/unix" 2>/dev/null && return 0
	done
	return 1
}

# Whether the phone's Darling server runs (`darlingserver <prefix> ...`): when it exits, every process of the phone
# freezes or goes with it, launchd_sim included
server_up() {
	pgrep -u "$(id -u)" -f "^darlingserver $CACHE/a64prefix-$DEVICE( |\$)" >/dev/null ||
		pgrep -f "^darlingserver $CACHE/a64prefix-$DEVICE( |\$)" >/dev/null
}

# Whether backboardd serves the touch socket again and the home screen (or an app) draws
heal_back() {
	local i
	for ((i = 0; i < $1; i++)); do
		touch_served && X86SIM_DEVICE=$DIR SIMFB_RING_LINUX=$RING "$X" x86sim wait home 30 >/dev/null 2>&1 && return 0
		server_up || return 1
		sleep 2
	done
	return 1
}

# The whole phone, booted again (the watchdog keeps running through it)
heal_restart() {
	echo "phone.sh watch: $DEVICE: $1; restarting the phone"
	AGENT_SIM_IN_WATCH=1 "$SELF" start "$DEVICE" >/dev/null 2>&1 || true
	if AGENT_SIM_IN_WATCH=1 TIMEOUT=900 "$SELF" wait "$DEVICE"; then
		echo "phone.sh watch: $DEVICE: back after a restart"
	else
		echo "phone.sh watch: $DEVICE: the restart did not bring it back" >&2
	fi
}

# The watchdog's way back for a phone that stopped serving touches: when Darling's server is gone, a restart of the
# phone (nothing in it can come back). When only backboardd stopped (it died, or hangs in a crash), what is left of it
# is ended so launchd_sim starts a new one (its job has KeepAlive), then launchd_sim is asked directly, then the
# phone is restarted. Each step must bring back the touch socket and the home screen. The marker file ($HEALING) is
# there throughout, so `agent-sim` commands wait instead of failing.
heal_phone() {
	local why=$1 pids rr
	touch "$HEALING"
	if ! server_up; then
		heal_restart "Darling's server exited ($why)"
		rm -f "$HEALING"
		return 0
	fi
	echo "phone.sh watch: $DEVICE: $why; restarting backboardd"
	pids=$(backboardd_pids)
	if [ -n "$pids" ]; then
		kill -9 $pids 2>/dev/null || sudo -n kill -9 $pids 2>/dev/null || true
	fi
	if heal_back 30; then
		echo "phone.sh watch: $DEVICE: backboardd is back (launchd_sim started it again)"
		rm -f "$HEALING"
		return 0
	fi
	if server_up && rr=$(runtime_root) && [ -x "$rr/bin/launchctl" ]; then
		(cd "$DATA" && X86SIM_DEVICE=$DIR timeout 30 "$X" x86sim spawn "$rr/bin/launchctl" kickstart -k system/com.apple.backboardd) \
			>/dev/null 2>&1 || true
		if heal_back 30; then
			echo "phone.sh watch: $DEVICE: backboardd is back (launchctl kickstart)"
			rm -f "$HEALING"
			return 0
		fi
	fi
	heal_restart "backboardd did not come back"
	rm -f "$HEALING"
}

case $ACTION in
start)
	stop_phone
	fix_prefix
	# setup pre-translated the runtime, and the image is gone: a resumed Boat VM comes back without ~/.cache/x86sim
	if [ -e "$DIR/.agent-sim-trained" ] && ! compgen -G "$CACHE/jc-*/*.aot" >/dev/null; then
		echo "phone.sh: the pre-translated iOS code is missing, so apps run slower; \`agent-sim setup\` builds it again" >&2
	fi
	ensure_penv
	siri_assets
	mkdir -p "$RINGS"
	# a ring left from the last boot would look like a home screen already drawn
	rm -f "$RING" "$RING".* "$DIR/data/framebuffer.bgra"
	# answers the hooks wrote for the last boot's processes
	rm -rf "$DIR/data/tmp/agent-sim"
	# x86Sim's, lavapipe's and Vulkan's own settings from this environment reach the phone too
	passthrough=()
	while IFS='=' read -r name _; do
		case $name in
		X86SIM_METAL | LP_NUM_THREADS | A64_JOBS | A64_BOOTWATCH | A64_APP_ACCESSIBILITY) ;;
		VK_ICD_FILENAMES | SIMFB_RING | X86SIM_IO_MAX) ;;
		X86SIM_* | A64_* | LP_* | VK_* | MESA_* | SIMFB_* | DSERVER_*) passthrough+=(--setenv="$name") ;;
		esac
	done < <(env)
	# swap for phones (AGENT_SIM_HOST_MEMORY above): only to zram, never only to a disk
	if [ "${AGENT_SIM_HOST_MEMORY:-1}" = 1 ] && [ "$(cat /sys/fs/cgroup/user.slice/memory.swap.max 2>/dev/null)" = 0 ] &&
		grep -q '^/dev/zram' /proc/swaps; then
		echo max | sudo -n tee /sys/fs/cgroup/user.slice/memory.swap.max >/dev/null 2>&1 || true
	fi
	# let the kernel merge this phone's memory pages with identical ones of other phones (KSM; takes effect while
	# /sys/kernel/mm/ksm/run is 1, which pool.sh sets for two or more phones; AGENT_SIM_KSM=0 opts out)
	# Needs Linux 6.4+ (per-process merging); on older kernels systemd refuses to start the unit, so probe first.
	if [ "${AGENT_SIM_KSM:-1}" = 1 ] && [ "$(cat /sys/kernel/mm/ksm/run 2>/dev/null)" = 1 ] &&
		systemd-run --user --quiet --wait --collect --property=MemoryKSM=yes true 2>/dev/null; then
		passthrough+=(--property=MemoryKSM=yes)
	fi
	# Default to lavapipe on headless VMs when it is installed; otherwise let the Vulkan loader pick a host GPU ICD.
	# A driver chosen in x86sim.env (a GPU on a desktop) is x86Sim's to apply.
	if [ -n "${VK_ICD_FILENAMES:-}" ]; then
		passthrough+=(--setenv=VK_ICD_FILENAMES="$VK_ICD_FILENAMES")
	elif ! x86sim_config_sets VK_ICD_FILENAMES && [ -f /usr/share/vulkan/icd.d/lvp_icd.json ]; then
		passthrough+=(--setenv=VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json)
	fi
	# agent-sim's Vulkan layer (hooks/vkwait.c) for mtlvk, x86Sim's drawing process; it does nothing on a GPU
	if [ "${AGENT_SIM_VKWAIT:-1}" = 1 ] && [ -z "${VK_LAYER_PATH:-}${VK_INSTANCE_LAYERS:-}" ] &&
		[ -f "$HOOKS/libagentsim-vkwait.so" ]; then
		passthrough+=(--setenv=VK_LAYER_PATH="$HOOKS" --setenv=VK_INSTANCE_LAYERS=VK_LAYER_AGENTSIM_vkwait)
	fi
	# Which programs draw through Metal (on Vulkan): agent-sim's measured default unless set here or in x86sim.env
	if [ -n "${X86SIM_METAL:-}" ]; then
		passthrough+=(--setenv=X86SIM_METAL="$X86SIM_METAL")
	elif ! x86sim_config_sets X86SIM_METAL; then
		passthrough+=(--setenv=X86SIM_METAL=backboardd,iconservicesagent)
	fi
	# A phone made with FIDELITY=compact has a device type of agent-sim's own, which a new x86Sim release's list lacks
	if [ "$(cat "$DIR/model" 2>/dev/null)" = "iPhone 17 Pro (at 1x)" ]; then
		"$(dirname "${BASH_SOURCE[0]}")/add-1x-type.py" "$DATA/cli/lib/devicetypes-a64.json" ||
			{ echo "phone.sh: $DEVICE: this x86Sim release has no device type to make the 1x one from" >&2; exit 1; }
	fi
	# Open files: since x86Sim 0.8.0 each thread of a phone process keeps its Darling RPC socket dup'ed to fd 1001 or
	# above (fcntl F_DUPFD), and a user unit starts with a soft limit of 1024: the 24th thread of launchd_sim got EMFILE,
	# its "Failed to create socket" abort took launchd_sim down and the phone never drew a frame. The unit's processes
	# start with the soft limit raised to the hard one (a LimitNOFILE= property could ask for more than the user
	# manager's hard limit allows).
	# SECS: how long x86Sim's boot script waits before it reports on the boot and ends. It is the unit's main process, and
	# systemd ends the rest of a unit with that: at 7200, every phone went down two hours after its start. Ten years
	# (the script adds to the number, so it cannot be "infinity").
	# CPUWeight: with one, the phone and a build beside it (another user service) share the CPUs as two, and not thread
	# by thread; `agent-sim watch` lowers it while nobody uses the phone
	systemd-run --user --quiet --unit="$UNIT" --collect --property=UMask=0022 --property=CPUWeight=100 "${passthrough[@]}" \
		--setenv=SIMFB_RING="/Volumes/SystemRoot$RING" \
		--setenv=LP_NUM_THREADS="${LP_NUM_THREADS:-$(n=$(($(nproc) - 2)); echo $((n < 2 ? 2 : n > 6 ? 6 : n)))}" \
		--setenv=A64_JOBS="${A64_JOBS:-slim}" \
		--setenv=A64_BOOTWATCH="${A64_BOOTWATCH:-0}" \
		--setenv=A64_APP_ACCESSIBILITY="${A64_APP_ACCESSIBILITY:-1}" \
		--setenv=X86SIM_IO_MAX="${X86SIM_IO_MAX:-0}" \
		bash -c 'ulimit -Sn "$(ulimit -Hn)" 2>/dev/null; exec "$@"' phone-nofile \
		"$X" shell -c "A64_DEVICE=$DIR A64_KEEP=1 SECS=315360000 cli/libexec/arm64/boot-a64.sh ${AGENT_SIM_EXTRA_JOBS-$DEFAULT_EXTRA_JOBS}"
	echo "phone.sh: starting $DEVICE (journalctl --user -u $UNIT)"
	# what looks after the phone (`watch` below), in a unit of its own; a restart by the watchdog keeps the one running.
	# When it ends, however it ends, a phone it paused goes on.
	[ -z "${AGENT_SIM_IN_WATCH:-}" ] && rm -f "$HEALING"
	if { [ "${AGENT_SIM_WATCH:-1}" = 1 ] || [ "${AGENT_SIM_PAUSE_AFTER:-60}" != 0 ]; } && [ -z "${AGENT_SIM_IN_WATCH:-}" ]; then
		wenv=()
		while IFS='=' read -r name _; do
			case $name in
			AGENT_SIM_* | X86SIM_* | A64_* | LP_* | VK_* | MESA_* | SIMFB_* | DSERVER_* | XDG_* | TIMEOUT) wenv+=(--setenv="$name") ;;
			esac
		done < <(env)
		{ agent_sim >/dev/null && systemd-run --user --quiet --unit="$WATCH_UNIT" --collect --property=UMask=0022 \
			--property=Restart=on-failure --property=RestartSec=5 --property=ExecStopPost="$SELF thaw $DEVICE" \
			"${wenv[@]}" "$SELF" watch "$DEVICE"; } ||
			echo "phone.sh: $DEVICE: the watchdog did not start (no agent-sim program? cargo build --release)" >&2
	fi
	;;
watch)
	# Runs beside a phone (unit agent-sim-watch-DEVICE, started by `start`, ended by `stop`): pauses it while nobody
	# uses it (AGENT_SIM_PAUSE_AFTER), and calls `heal` below when it stopped (AGENT_SIM_WATCH);
	# crates/agent-sim/src/watch.rs says when. Its log: journalctl --user -u agent-sim-watch-DEVICE.
	bin=$(agent_sim) || { echo "phone.sh: no agent-sim program for the watchdog (cargo build --release)" >&2; exit 1; }
	AGENT_SIM_SCRIPTS=$(dirname "$SELF") exec "$bin" --device "$DEVICE" watch
	;;
heal)
	# the watchdog's: heal DEVICE springboard|touch WHY
	if [ "${3:-}" = springboard ]; then
		touch "$HEALING"
		heal_restart "${4:-}"
		rm -f "$HEALING"
	else
		heal_phone "${4:-}"
	fi
	;;
wait)
	# A boot can stall for good: the screen stays on the Apple logo, SpringBoard waits on a service that never answers
	# and the phone's processes use no CPU (seen on the first boot after a VM restart, and on a new phone). A stall
	# (not home yet, under a second of CPU in 30 s) restarts the phone once.
	use_phone
	start=$(date +%s)
	restarted=0
	prev=""
	while :; do
		ring_wait=$(date +%s)
		until [ -e "$RING" ]; do
			systemctl --user is-active --quiet "$UNIT" || { echo "phone.sh: $DEVICE is not running" >&2; exit 1; }
			# no first frame in 3 minutes: Darling never came up
			if [ $(($(date +%s) - ring_wait)) -gt 180 ]; then
				[ "$restarted" = 0 ] || { echo "phone.sh: $DEVICE: Darling did not start" >&2; exit 1; }
				echo "phone.sh: $DEVICE shows no frame after 3 minutes; restarting it with a new Darling prefix" >&2
				AGENT_SIM_FRESH_PREFIX=1 "$0" start "$DEVICE" >/dev/null
				restarted=1
				ring_wait=$(date +%s)
			fi
			sleep 0.5
		done
		if "$READY" home "$RING" 30; then
			echo "phone.sh: $DEVICE home screen after $(($(date +%s) - start)) s"
			if ! simhid_up; then
				[ "$restarted" = 0 ] || { echo "phone.sh: $DEVICE: the touch socket (simhid) is not up" >&2; exit 1; }
				echo "phone.sh: $DEVICE's touch socket (simhid) is not listening; restarting it" >&2
				"$0" start "$DEVICE" >/dev/null
				restarted=1
				prev=""
				continue
			fi
			# and a snapshot lists the icons: the first command after this one works
			if ! icons_up 30; then
				ensure_accessibility
				[ "${AGENT_SIM_HOOKS:-1}" != 1 ] || icons_up 10 ||
					echo "phone.sh: $DEVICE: SpringBoard does not list its icons yet; a snapshot may be empty" >&2
			fi
			exit 0
		fi
		systemctl --user is-active --quiet "$UNIT" || { echo "phone.sh: $DEVICE stopped while booting" >&2; exit 1; }
		[ $(($(date +%s) - start)) -lt "${TIMEOUT:-900}" ] || { echo "phone.sh: $DEVICE: no home screen after ${TIMEOUT:-900} s" >&2; exit 1; }
		cpu=$(systemctl --user show -p CPUUsageNSec --value "$UNIT" 2>/dev/null || true)
		cpu=${cpu//[^0-9]/}
		cpu=${cpu:-0}
		if [ -n "$prev" ] && [ "$cpu" -gt 0 ] && [ $((cpu - prev)) -lt 1000000000 ] && [ "$restarted" = 0 ]; then
			echo "phone.sh: $DEVICE stalled while booting (no CPU used for 30 s); restarting it" >&2
			"$0" start "$DEVICE" >/dev/null
			restarted=1
			prev=""
			continue
		fi
		prev=$cpu
	done
	;;
penv)
	# after an install: the new app's executable gets its own code cache too (live_room_lines)
	ensure_penv
	;;
accessibility)
	# after a test run: a UI test leaves app accessibility off (ensure_accessibility)
	ensure_accessibility session
	;;
stop)
	stop_phone
	# an explicit stop ends any recovery: a marker left by a watchdog stopped mid-heal would make the phone look
	# like it is recovering, and make touches wait for it, after the next start
	rm -f "$HEALING"
	;;
status)
	systemctl --user is-active "$UNIT" || true
	;;
freeze)
	# Pause the phone now: the kernel stops its processes (cgroup v2's freezer) in about 30 ms, and it uses no CPU until
	# `thaw`. Frames, touches and snapshots wait for the thaw; agent-sim thaws a phone a command names. Its memory stays
	# (and KSM still merges it). `agent-sim watch` does the same for a phone nobody uses.
	cg=$(cgroup_dir) || { echo "phone.sh: $DEVICE is not running" >&2; exit 1; }
	echo 1 >"$cg/cgroup.freeze"
	for _ in $(seq 100); do
		frozen && exit 0
		sleep 0.05
	done
	echo "phone.sh: $DEVICE did not pause in 5 s" >&2
	exit 1
	;;
thaw)
	thaw_phone
	;;
frozen)
	frozen
	;;
*)
	echo "usage: phone.sh start|wait|stop|status|freeze|thaw|frozen|watch [DEVICE]" >&2
	exit 2
	;;
esac
