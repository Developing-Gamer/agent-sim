#!/usr/bin/env bash
# A pool of phones kept booted, so an agent gets a home screen at once instead of waiting for a boot.
#
#   scripts/pool.sh up N          create and boot phones pool1..poolN (one at a time; existing ones are kept)
#   scripts/pool.sh take [--wait SECS] [--lease SECS] [--pid PID]
#                                 hold a booted phone nobody holds and print its name. --wait: wait up to SECS for
#                                 one, first come first served (default: exit 1 at once if none is free). --lease: the
#                                 hold ends after SECS unless renewed; --pid: it ends when process PID exits (pass the
#                                 agent's or the job's, e.g. $$). A hold that ends is released as below.
#   scripts/pool.sh renew NAME [--lease SECS]   push a lease's end SECS (default: as taken) from now
#   scripts/pool.sh release NAME [--keep]
#                                 give it back; in the background it is put back as it was made from the base phone
#                                 (what the last holder installed and changed is gone) and booted, so the next taker
#                                 starts at a clean home screen. --keep only restarts it (keeps the state)
#   scripts/pool.sh status        each phone: running or not, held or free, paused, the hold's lease
#   scripts/pool.sh down          stop every pool phone
#
# A phone nobody holds is paused at once (phone.sh freeze: no CPU) and woken by `take`, or by any agent-sim command that
# names it, in milliseconds; one that is held is paused like any phone, while its holder does not use it
# (AGENT_SIM_PAUSE_AFTER in phone.sh). AGENT_SIM_POOL_PAUSE=0 keeps them all running.
#
# The first phone is prepared by scripts/setup-vm.sh (as a phone named base-pool, which never boots again); the others
# are copies of it (x86sim clone: about 15 s each instead of a minute or more). AGENT_SIM_POOL_CLONE=0 prepares each
# phone with setup-vm.sh instead. Each copy is also kept, as it is after its first boot, in $DATA/pool-clean (350 MB a
# phone; nothing on a filesystem with reflinks): a release puts back only the files its holder's run changed (rsync: 1-2
# s) instead of copying the base phone again (15 s), and the phone's boot is a restart (about 25 s instead of 55-100 s
# for a new copy's first boot). AGENT_SIM_POOL_KEEP_CLEAN=0 keeps no copies. With two or more, phones share memory
# through KSM (pool.sh turns it on, which needs root: sudo asks on a terminal, and without one a cached sudo is used or
# KSM is skipped with a note; AGENT_SIM_KSM=0 leaves it off); see docs/BENCHMARKS.md for how many fit. KSM scans fast
# while the phones boot (1000 pages every 20 ms) and slowly once they are up (AGENT_SIM_KSM_IDLE_SCAN, default 100
# pages, two minutes after the last boot): the fast scan's own CPU (ksmd, about 0.2 of a core with eight phones) cost
# 1.2-1.5 fps per phone when eight phones animate, and nearly everything that merges has merged by then. =1000 keeps the
# fast scan.
# Everything phone.sh reads from the environment (LP_NUM_THREADS, AGENT_SIM_EXTRA_JOBS...) applies to each phone.
set -Eeuo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/x86sim-version.sh"
DATA=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}
HELD=${XDG_CACHE_HOME:-$HOME/.cache}/agent-sim/pool
CLEAN=$DATA/pool-clean
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export DBUS_SESSION_BUS_ADDRESS=${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}
[ "${AGENT_SIM_POOL_PAUSE:-1}" = 1 ] || export AGENT_SIM_PAUSE_AFTER=${AGENT_SIM_PAUSE_AFTER:-0}
mkdir -p "$HELD"

# the pool's phones, with one being made anew (release) while its directory is gone
phones() {
	{
		for d in "$DATA"/var/device-a64-pool*; do [ -d "$d" ] && echo "${d##*/device-a64-}"; done
		for r in "$HELD"/pool*.releasing; do [ -e "$r" ] && basename "$r" .releasing; done
		# and one held whose directory is gone (a release that failed: status shows it broken, down clears it)
		for h in "$HELD"/pool*.held; do [ -d "$h" ] && basename "$h" .held; done
	} | sort -uV
}
# x86Sim's launcher, as phone.sh finds it
x86sim() {
	local root=${AGENT_SIM_HOME:-$HOME/.local/share/agent-sim}
	echo "$root/x86sim-${X86SIM_VERSION:-$(installed_x86sim "$root")}/AppRun"
}
# Which preparation of the base phone a copy comes from: setup run again changes its settings files (the model...),
# its markers or its data. Data files by name and size: a stop rewrites a few of them, the same, at a new time.
base_id() {
	local b=$DATA/var/device-a64-base-pool
	[ -d "$b" ] || { echo none; return; }
	{
		(cd "$b" && find . -path ./data -prune -o -type f ! -name '*.lock' ! -name '.agent-sim-*' -print | sort |
			xargs -r -d '\n' sha1sum)
		find "$b" -maxdepth 1 -name '.agent-sim-*' -printf '%P %T@\n' | sort
		find "$b/data" -printf '%P %s\n' | sort
	} | sha1sum | cut -c1-40
}
# phone $1 is as kept, as of a second before now: what changes after it shows in its files' ctime (find -cnewer)
mark_restored() { touch -d "@$(($(date +%s) - 1))" "$CLEAN/$1.restored"; }
# Keep phone $1 (off) as it is now, for a release to put back
keep_clean() {
	local d=$1
	[ "${AGENT_SIM_POOL_KEEP_CLEAN:-1}" = 1 ] || return 0
	mkdir -p "$CLEAN"
	rm -rf "${CLEAN:?}/$d" "$CLEAN/$d.base" "$CLEAN/$d.part" "$CLEAN/$d.restored"
	if cp -a --reflink=auto "$DATA/var/device-a64-$d" "$CLEAN/$d.part" && mv "$CLEAN/$d.part" "$CLEAN/$d"; then
		base_id >"$CLEAN/$d.base"
		mark_restored "$d"
	else
		rm -rf "$CLEAN/$d.part"
		echo "pool.sh: could not keep a clean copy of $d; its releases copy the base phone again" >&2
	fi
}
# Boot phone $1 (just made) once, stop it and keep it: a release puts that back, so the phone's boot is then a restart
# (about 25 s) where a just-made phone's first boot takes 55-100 s
keep_booted() {
	local d=$1
	[ "${AGENT_SIM_POOL_KEEP_CLEAN:-1}" = 1 ] || return 0
	if "$HERE/phone.sh" start "$d" >/dev/null && TIMEOUT=900 "$HERE/phone.sh" wait "$d" >/dev/null &&
		"$HERE/phone.sh" stop "$d" >/dev/null; then
		keep_clean "$d"
	else
		"$HERE/phone.sh" stop "$d" >/dev/null 2>&1 || true
		echo "pool.sh: $d did not boot to be kept; its releases copy the base phone again" >&2
	fi
}
# Put phone $1 (off) back as it was kept; 1 when there is no copy, or one of an older base phone
restore_clean() {
	local d=$1 dev=$DATA/var/device-a64-$1
	[ -d "$CLEAN/$d" ] && [ "$(cat "$CLEAN/$d.base" 2>/dev/null)" = "$(base_id)" ] || return 1
	if command -v rsync >/dev/null && [ -d "$dev" ] && [ -e "$CLEAN/$d.restored" ]; then
		# only what the phone's run changed (a few hundred files of its 4000): rsync copies what differs in size or time,
		# and what was written since it was last put back is removed first, so a file changed at the same size and
		# given back its time is copied too
		find "$dev" -cnewer "$CLEAN/$d.restored" ! -type d -delete &&
			rsync -aHAX --delete "$CLEAN/$d/" "$dev/" || return 1
	else
		rm -rf "$dev" && cp -a --reflink=auto "$CLEAN/$d" "$dev" || return 1
	fi
	mark_restored "$d"
}
# Phone $1, made as a copy of the base phone (prepared first, once)
clone_phone() {
	local base=base-pool d=$1 x made=0
	x=$(x86sim)
	if [ ! -e "$DATA/var/device-a64-$base/.agent-sim-granted" ]; then
		echo "pool.sh: preparing the base phone"
		DEVICE=$base "$HERE/setup-vm.sh" >"$HELD/$base.setup.log" 2>&1 ||
			{ echo "pool.sh: preparing the base phone failed; see $HELD/$base.setup.log" >&2; exit 1; }
	fi
	if [ ! -d "$DATA/var/device-a64-$d" ]; then
		# one copy at a time: x86Sim refuses to clone the base phone while another clone of it runs (two releases)
		(
			flock 9
			"$HERE/phone.sh" stop "$base" >/dev/null 2>&1 || true
			cd "$DATA" && "$x" x86sim clone "$base" "$d" >/dev/null
		) 9>"$HELD/$base.lock" || { echo "pool.sh: cloning $base to $d failed" >&2; exit 1; }
		made=1
	fi
	# what setup-vm.sh records about a prepared phone
	for m in "$DATA/var/device-a64-$base"/.agent-sim-*; do
		[ -e "$m" ] && cp -p "$m" "$DATA/var/device-a64-$d/"
	done
	[ "$made" = 0 ] || keep_booted "$d"
}
# (a phone being made anew has no directory for a moment: not running)
running() { [ -d "$DATA/var/device-a64-$1" ] && [ "$("$HERE/phone.sh" status "$1" 2>/dev/null)" = active ]; }
pause() { [ "${AGENT_SIM_POOL_PAUSE:-1}" = 1 ] && "$HERE/phone.sh" freeze "$1" >/dev/null 2>&1 || true; }
now() { date +%s; }
alive() { [ "$1" -gt 0 ] && [ -d "/proc/$1" ]; }

# Give phone $1 back (held, so no one takes it meanwhile): put back as made from the base phone (its kept copy, else
# a new copy of the base phone) and booted ($2 = keep: only restarted), paused, then freed. In the background; `down`
# ends it through the .releasing file.
# Returns 1 when another release of it is under way: claiming the release is an atomic mkdir, so an explicit release
# and the reclaims of several takers and status calls never run two at once.
release_phone() {
	local d=$1 how=${2:-reset}
	[ -e "$DATA/var/device-a64-base-pool/.agent-sim-granted" ] || how=keep # phones made by setup-vm.sh one by one
	mkdir "$HELD/$d.held/releasing" 2>/dev/null || return 1
	rm -f "$HELD/$d.held/lease"
	(
		# its own pid, for `down` to end it (written here: a release that fails at once is done before $! is read)
		echo "$BASHPID" >"$HELD/$d.releasing"
		echo "$(date -Is) releasing $d ($how)"
		if [ "$how" = reset ]; then
			"$HERE/phone.sh" stop "$d" >/dev/null 2>&1 || true
			if restore_clean "$d"; then
				echo "$(date -Is) $d put back as made"
			else
				rm -rf "$DATA/var/device-a64-$d"
			fi
		fi
		# a phone that cannot be made or booted stays held, marked broken, so no one is given it
		if ! { [ -d "$DATA/var/device-a64-$d" ] || (clone_phone "$d"); } ||
			! { "$HERE/phone.sh" start "$d" && TIMEOUT=900 "$HERE/phone.sh" wait "$d"; }; then
			echo "$(date -Is) $d: could not be made anew or booted" | tee "$HELD/$d.held/broken"
			rmdir "$HELD/$d.held/releasing"
			rm -f "$HELD/$d.releasing"
			exit 1
		fi
		pause "$d"
		rm -f "$HELD/$d.releasing"
		rm -rf "$HELD/$d.held"
		echo "$(date -Is) $d is free"
	) >>"$HELD/$d.release.log" 2>&1 </dev/null &
	disown
}

# Release the phones whose hold ended: its lease ran out, or its holder (--pid) exited
reclaim() {
	local d pid end _
	for d in $(phones); do
		[ -f "$HELD/$d.held/lease" ] || continue
		read -r pid end _ <"$HELD/$d.held/lease" || continue
		if { [ "$pid" -gt 0 ] && ! alive "$pid"; } || { [ "$end" -gt 0 ] && [ "$(now)" -ge "$end" ]; }; then
			release_phone "$d" &&
				echo "pool.sh: $d: its hold ended ($([ "$pid" -gt 0 ] && ! alive "$pid" && echo "process $pid exited" || echo "lease ran out")); releasing it" >&2
		fi
	done
}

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
		[ -d "$HELD/$d.held" ] || pause "$d"
	done
	# slow KSM down once what the boots brought has merged (see the top); a later `up` speeds it up again first
	idle_scan=${AGENT_SIM_KSM_IDLE_SCAN:-100}
	if [ "$ksm_on" = 1 ] && [ "$idle_scan" -lt 1000 ]; then
		(sleep 120 && echo "$idle_scan" | sudo -n tee "$ksm/pages_to_scan" >/dev/null 2>&1) </dev/null >/dev/null 2>&1 &
		disown
	fi
	;;
take)
	shift
	wait_s=0 lease=0 pid=0
	while [ $# -gt 0 ]; do
		case $1 in
		--wait) wait_s=${2:?}; shift 2 ;;
		--lease) lease=${2:?}; shift 2 ;;
		--pid) pid=${2:?}; shift 2 ;;
		*) echo "usage: pool.sh take [--wait SECS] [--lease SECS] [--pid PID]" >&2; exit 2 ;;
		esac
	done
	# first come first served: a ticket per taker, named by when it came; only the oldest live one may take a phone
	mkdir -p "$HELD/queue"
	ticket=$(date +%s%N).$$
	echo $$ >"$HELD/queue/$ticket"
	trap 'rm -f "$HELD/queue/$ticket"' EXIT
	deadline=$(($(now) + wait_s))
	while :; do
		reclaim
		first=
		for t in $(ls "$HELD/queue" | sort); do
			alive "${t##*.}" || { rm -f "$HELD/queue/$t"; continue; }
			first=$t
			break
		done
		if [ "$first" = "$ticket" ]; then
			for d in $(phones); do
				running "$d" || continue
				# mkdir is atomic: two agents asking at once never get the same phone
				mkdir "$HELD/$d.held" 2>/dev/null || continue
				echo "$pid $([ "$lease" -gt 0 ] && echo $(($(now) + lease)) || echo 0) $lease" >"$HELD/$d.held/lease"
				"$HERE/phone.sh" thaw "$d"
				echo "$d"
				exit 0
			done
		fi
		[ "$(now)" -lt "$deadline" ] || break
		sleep 0.5
	done
	echo "pool.sh: no free phone$([ "$wait_s" -gt 0 ] && echo " in $wait_s s"); run pool.sh up with a larger N, or take --wait" >&2
	exit 1
	;;
renew)
	d=${2:?usage: pool.sh renew NAME [--lease SECS]}
	read -r pid _ lease <"$HELD/$d.held/lease" 2>/dev/null || { echo "pool.sh: $d is not held" >&2; exit 1; }
	[ "${3:-}" = --lease ] && lease=${4:?}
	[ "$lease" -gt 0 ] || { echo "pool.sh: $d's hold has no lease" >&2; exit 1; }
	echo "$pid $(($(now) + lease)) $lease" >"$HELD/$d.held/lease"
	;;
release)
	d=${2:?usage: pool.sh release NAME [--keep]}
	[ -d "$HELD/$d.held" ] || { echo "pool.sh: $d is not held" >&2; exit 1; }
	release_phone "$d" "$([ "${3:-}" = --keep ] && echo keep || echo reset)" ||
		{ echo "pool.sh: $d is being released already" >&2; exit 1; }
	;;
status)
	reclaim
	for d in $(phones); do
		hold=free
		if [ -e "$HELD/$d.releasing" ]; then
			hold=releasing
		elif [ -e "$HELD/$d.held/broken" ]; then
			hold="broken (see $HELD/$d.release.log; pool.sh down, then up)"
		elif [ -d "$HELD/$d.held" ]; then
			hold=held
			if read -r pid end _ <"$HELD/$d.held/lease" 2>/dev/null; then
				[ "$pid" -gt 0 ] && hold="$hold by $pid"
				[ "$end" -gt 0 ] && hold="$hold, $((end - $(now))) s left"
			fi
		fi
		st=$("$HERE/phone.sh" status "$d" 2>/dev/null || echo inactive)
		[ "$st" = active ] && "$HERE/phone.sh" frozen "$d" && st=paused
		printf '%-8s %-8s %s\n' "$d" "$st" "$hold"
	done
	;;
down)
	for d in $(phones); do
		# a release still restarting this phone would start it again
		if pid=$(cat "$HELD/$d.releasing" 2>/dev/null); then pkill -P "$pid" 2>/dev/null; kill "$pid" 2>/dev/null; fi
		rm -f "$HELD/$d.releasing"
		"$HERE/phone.sh" stop "$d" 2>/dev/null || true
		rm -rf "$HELD/$d.held"
	done
	;;
*)
	echo "usage: pool.sh up N | take | release NAME | status | down" >&2
	exit 2
	;;
esac
