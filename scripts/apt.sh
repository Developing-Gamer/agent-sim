# shellcheck shell=bash
# Sourced by the scripts that install packages: apt-get as root, which waits while another package job runs.
#
# A new Ubuntu machine updates itself in its first minutes, and apt-get gives up at once when another job holds its
# locks. It can wait for dpkg's lock by itself (DPkg::Lock::Timeout), but not for the one that `update` takes.

# apt_get ARGUMENT...: runs apt-get, for up to 15 minutes again while it "Could not get lock"
apt_get() {
	local err rc t0=$SECONDS said=0
	err=$(mktemp)
	while :; do
		rc=0
		# needrestart, which Ubuntu Server runs after every install, would restart the machine's services over these
		sudo LC_ALL=C DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1 apt-get "$@" 2>"$err" || rc=$?
		if [ "$rc" = 0 ] || ! grep -q "Could not get lock" "$err" || [ $((SECONDS - t0)) -ge 900 ]; then break; fi
		if [ "$said" = 0 ]; then
			echo "agent-sim: another package job is running on this machine; waiting until it is done" >&2
			said=1
		fi
		sleep 3
	done
	cat "$err" >&2
	rm -f "$err"
	return "$rc"
}
