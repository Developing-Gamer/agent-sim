# shellcheck shell=bash
# Sourced by phone.sh and setup-vm.sh: the filesystem under Darling's prefixes (in x86Sim's cache directory).
#
# Darling mounts a kernel overlay on a prefix, which Linux refuses on FUSE. A Boat VM that was stopped and resumed has
# its home on FUSE (ascii-lazyfs) while its files are fetched, 8 to 12 minutes measured. Darling
# then falls back to fuse-overlayfs and records that in the prefix, where its server cannot make its socket ("Failed to
# bind socket: Invalid cross-device link"; the next ones say "Address already in use"), also once the home is back
# on the disk.

# Waits while the directory $1 (or its nearest existing parent) is on Boat's restore filesystem, up to
# AGENT_SIM_RESTORE_WAIT seconds (default 1800; 0 does not wait). Other FUSE homes do not change: no wait.
wait_restored() {
	local d=$1 max=${AGENT_SIM_RESTORE_WAIT:-1800} t0=$SECONDS said=0
	while [ ! -e "$d" ]; do d=$(dirname "$d"); done
	while [ "$(findmnt -no SOURCE -T "$d" 2>/dev/null | tail -1)" = ascii-lazyfs ]; do
		if [ $((SECONDS - t0)) -ge "$max" ]; then
			[ "$max" = 0 ] || echo "agent-sim: this VM is still restoring its files after $max s; going on" >&2
			return 0
		fi
		if [ "$said" = 0 ]; then
			echo "agent-sim: this VM was resumed and is still restoring its files; a phone cannot start until that is" \
				"done (about 10 minutes after the resume). Waiting" >&2
			said=1
		fi
		sleep 5
	done
	[ "$said" = 0 ] || echo "agent-sim: the files are restored after $((SECONDS - t0)) s" >&2
}

# Removes the prefix $1 when it records the fuse-overlayfs fallback but its filesystem takes a kernel overlay now;
# Darling makes a new one. Only for a prefix whose container is not running.
drop_fallback_prefix() {
	local pre=$1
	[ "$(cat "$pre/.darling-fsmode" 2>/dev/null)" = fuse-overlayfs ] || return 0
	case $(stat -f -c %T "$pre") in fuse* | nfs*) return 0 ;; esac
	echo "agent-sim: making a new Darling prefix: $pre was made while its disk could not hold one" >&2
	rm -rf "$pre" "$pre.workdir" 2>/dev/null || sudo -n rm -rf "$pre" "$pre.workdir" || true
}
