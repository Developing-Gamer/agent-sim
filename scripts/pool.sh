#!/usr/bin/env bash
# A pool of phones kept booted, so an agent gets a home screen at once instead of waiting for a boot.
#
#   scripts/pool.sh up N          create and boot phones pool1..poolN (one at a time; existing ones are kept)
#   scripts/pool.sh take          hold a booted phone nobody holds and print its name (exit 1 if none is free)
#   scripts/pool.sh release NAME  give it back; it restarts in the background, so the next one starts at home
#   scripts/pool.sh status        each phone: running or not, held or free
#   scripts/pool.sh down          stop every pool phone
#
# The first phone is prepared by scripts/setup-vm.sh (as a phone named base-pool, which never boots again); the others
# are copies of it (x86sim clone: about 15 s each instead of a minute or more). AGENT_SIM_POOL_CLONE=0 prepares each
# phone with setup-vm.sh instead. With two or more, phones share memory through KSM (pool.sh turns it on,
# which needs root: sudo asks on a terminal, and without one a cached sudo is used or KSM is skipped with a note;
# AGENT_SIM_KSM=0 leaves it off); see docs/BENCHMARKS.md for how many fit. KSM scans fast while the phones boot
# (1000 pages every 20 ms) and slowly once they are up (AGENT_SIM_KSM_IDLE_SCAN, default 100 pages, two minutes after
# the last boot): the fast scan's own CPU (ksmd, about 0.2 of a core with eight phones) cost 1.2-1.5 fps per phone
# when eight phones animate, and nearly everything that merges has merged by then. =1000 keeps the fast scan.
# Everything phone.sh reads from the environment (LP_NUM_THREADS, AGENT_SIM_EXTRA_JOBS...) applies to each phone.
set -Eeuo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
HELD=${XDG_CACHE_HOME:-$HOME/.cache}/agent-sim/pool
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export DBUS_SESSION_BUS_ADDRESS=${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}
mkdir -p "$HELD"

phones() { for d in "$DATA"/var/device-a64-pool*; do [ -d "$d" ] && echo "${d##*/device-a64-}"; done | sort -V; }
# x86Sim's launcher, as phone.sh finds it
x86sim() {
	local root=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim} v=${X86SIM_VERSION:-}
	if [ -z "$v" ]; then
		v=0.8.1
		[ -x "$root/x86sim-$v/AppRun" ] ||
			v=$(find "$root" -maxdepth 2 -path "$root/x86sim-*/AppRun" 2>/dev/null | sed 's|.*/x86sim-||; s|/AppRun$||' | sort -V | tail -1)
	fi
	echo "$root/x86sim-$v/AppRun"
}
# Phone $1, made as a copy of the base phone (prepared first, once)
clone_phone() {
	local base=base-pool d=$1 x
	x=$(x86sim)
	if [ ! -e "$DATA/var/device-a64-$base/.agent-sim-granted" ]; then
		echo "pool.sh: preparing the base phone"
		DEVICE=$base "$HERE/setup-vm.sh" >"$HELD/$base.setup.log" 2>&1 ||
			{ echo "pool.sh: preparing the base phone failed; see $HELD/$base.setup.log" >&2; exit 1; }
	fi
	if [ ! -d "$DATA/var/device-a64-$d" ]; then
		"$HERE/phone.sh" stop "$base" >/dev/null 2>&1 || true
		(cd "$DATA" && "$x" x86sim clone "$base" "$d" >/dev/null) ||
			{ echo "pool.sh: cloning $base to $d failed" >&2; exit 1; }
	fi
	# what setup-vm.sh records about a prepared phone
	for m in "$DATA/var/device-a64-$base"/.agent-sim-*; do
		[ -e "$m" ] && cp -p "$m" "$DATA/var/device-a64-$d/"
	done
}
running() { [ "$("$HERE/phone.sh" status "$1")" = active ]; }

case ${1:-} in
up)
	n=${2:?usage: pool.sh up N}
	ksm=/sys/kernel/mm/ksm
	if [ "$n" -ge 2 ] && [ "${AGENT_SIM_KSM:-1}" = 1 ] && [ -e "$ksm/run" ] &&
		{ [ "$(cat "$ksm/run")" != 1 ] || [ "$(cat "$ksm/pages_to_scan")" -lt 1000 ]; }; then
		# phones share most of their memory (the same iOS runtime): merge identical pages (docs/BENCHMARKS.md).
		# Without a terminal sudo cannot ask for a password, and a failed tee would stop the whole pool under set -e:
		# use a cached sudo or go on without KSM.
		sudo=(sudo)
		[ -t 0 ] || sudo=(sudo -n)
		if ! { echo 1000 | "${sudo[@]}" tee "$ksm/pages_to_scan" >/dev/null &&
			echo 1 | "${sudo[@]}" tee "$ksm/run" >/dev/null; } 2>/dev/null; then
			echo "pool.sh: KSM not turned on (needs root), so phones will not share memory;" \
				"run 'echo 1 | sudo tee $ksm/run' or set AGENT_SIM_KSM=0 to skip it" >&2
		fi
	fi
	ksm_on=0
	[ "$n" -ge 2 ] && [ "${AGENT_SIM_KSM:-1}" = 1 ] && [ "$(cat "$ksm/run" 2>/dev/null)" = 1 ] && ksm_on=1
	for i in $(seq 1 "$n"); do
		d=pool$i
		if [ ! -e "$DATA/var/device-a64-$d/.agent-sim-granted" ]; then
			echo "pool.sh: preparing $d"
			if [ "${AGENT_SIM_POOL_CLONE:-1}" = 1 ]; then
				clone_phone "$d"
			else
				DEVICE=$d "$HERE/setup-vm.sh" >"$HELD/$d.setup.log" 2>&1 ||
					{ echo "pool.sh: preparing $d failed; see $HELD/$d.setup.log" >&2; exit 1; }
			fi
		fi
		running "$d" && continue
		"$HERE/phone.sh" start "$d" >/dev/null
		TIMEOUT=${TIMEOUT:-900} "$HERE/phone.sh" wait "$d"
	done
	# slow KSM down once what the boots brought has merged (see the top); a later `up` speeds it up again first
	idle_scan=${AGENT_SIM_KSM_IDLE_SCAN:-100}
	if [ "$ksm_on" = 1 ] && [ "$idle_scan" -lt 1000 ]; then
		(sleep 120 && echo "$idle_scan" | sudo -n tee "$ksm/pages_to_scan" >/dev/null 2>&1) </dev/null >/dev/null 2>&1 &
		disown
	fi
	;;
take)
	for d in $(phones); do
		running "$d" || continue
		# mkdir is atomic: two agents asking at once never get the same phone
		mkdir "$HELD/$d.held" 2>/dev/null || continue
		echo "$d"
		exit 0
	done
	echo "pool.sh: no free phone; run pool.sh up with a larger N" >&2
	exit 1
	;;
release)
	d=${2:?usage: pool.sh release NAME}
	[ -d "$HELD/$d.held" ] || { echo "pool.sh: $d is not held" >&2; exit 1; }
	# restart it, then free it: a taker never gets a phone that is still booting
	(
		"$HERE/phone.sh" start "$d" >/dev/null && TIMEOUT=900 "$HERE/phone.sh" wait "$d" >/dev/null
		rm -f "$HELD/$d.releasing"
		rmdir "$HELD/$d.held"
	) >/dev/null 2>&1 </dev/null &
	echo $! >"$HELD/$d.releasing"
	disown
	;;
status)
	for d in $(phones); do
		printf '%-8s %-8s %s\n' "$d" "$("$HERE/phone.sh" status "$d")" "$([ -d "$HELD/$d.held" ] && echo held || echo free)"
	done
	;;
down)
	for d in $(phones); do
		# a release still restarting this phone would start it again
		if pid=$(cat "$HELD/$d.releasing" 2>/dev/null); then pkill -P "$pid" 2>/dev/null; kill "$pid" 2>/dev/null; fi
		rm -f "$HELD/$d.releasing"
		"$HERE/phone.sh" stop "$d"
		rmdir "$HELD/$d.held" 2>/dev/null || true
	done
	;;
*)
	echo "usage: pool.sh up N | take | release NAME | status | down" >&2
	exit 2
	;;
esac
