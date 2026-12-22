# shellcheck shell=bash
# Sourced by the scripts that run x86Sim: which release agent-sim runs.
#
# agent-sim stays on one release and takes fixes made after it as patches (patches/x86sim). Newer releases do not work:
# x86Sim 0.10.2 dropped the scripts agent-sim downloads the runtime and boots a phone with, and 0.9.0 to 0.13.2 take no
# touches without a part of Xcode. One older than the default keeps working where it is installed, until setup runs again.
X86SIM_DEFAULT=0.8.1

# Whether agent-sim can run x86Sim $1
x86sim_supported() {
	[[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] &&
		[ "$(printf '%s\n' "$1" "$X86SIM_DEFAULT" | sort -V | tail -1)" = "$X86SIM_DEFAULT" ]
}

# The release installed in agent-sim's home $1: the default, else the newest older one, else (none) the default
installed_x86sim() {
	local v found=$X86SIM_DEFAULT
	if [ ! -x "$1/x86sim-$found/AppRun" ]; then
		while read -r v; do
			! x86sim_supported "$v" || found=$v
		done < <(find "$1" -maxdepth 2 -path "$1/x86sim-*/AppRun" 2>/dev/null | sed 's|.*/x86sim-||; s|/AppRun$||' | sort -V)
	fi
	echo "$found"
}

if [ -n "${X86SIM_VERSION:-}" ] && ! x86sim_supported "$X86SIM_VERSION"; then
	echo "$(basename "$0"): agent-sim cannot run x86Sim $X86SIM_VERSION (set in X86SIM_VERSION). It runs $X86SIM_DEFAULT, with fixes" \
		"from later releases added; unset X86SIM_VERSION to use it." >&2
	exit 2
fi
