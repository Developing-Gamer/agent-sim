#!/usr/bin/env bash
# Records which blocks of iOS's code the programs of a phone run, and in what order, for the list in patches/x86sim
# (README.md here). A translator that counts takes the place of the installed one, the phone p starts with no code saved
# or translated ahead, so that every program translates what it runs, and tour.sh uses the phone. After that the
# installed translator is back. Takes about 15 minutes on 8 cores of a server and 2 GB of disk; needs numpy.
#
#   record.sh A|B OUT.npz
set -Eeuo pipefail
round=${1:?usage: record.sh A|B OUT.npz} out=${2:?usage: record.sh A|B OUT.npz}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
conf=${X86SIM_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}/var/device-a64-p/translator.conf

work=$(mktemp -d)
cp -R "$here/../../scripts" "$here/../../patches" "$work/"
cp "$here/count-blocks.patch" "$work/patches/x86sim/9999-dynarmic-count-blocks.patch"
[ ! -e "$conf" ] || cp "$conf" "$work/translator.conf"
finish() {
	agent-sim down || true
	rm -f "$conf"
	[ ! -e "$work/translator.conf" ] || cp "$work/translator.conf" "$conf"
	"$here/../../scripts/patch-x86sim.sh"
	rm -rf "$work"
}
trap finish EXIT
agent-sim down
AGENT_SIM_PREBUILT=/nonexistent "$work/scripts/patch-x86sim.sh"
rm -rf /tmp/block-counts
mkdir -m 1777 /tmp/block-counts # the programs of the phone write there
echo "* X86SIM_A64_AOT=0 X86SIM_A64_JITCACHE=0 X86SIM_A64_BLOCKCOUNT=1 X86SIM_A64_CODECACHE_MB=1000" >"$conf"
AGENT_SIM_PAUSE_AFTER=0 agent-sim up
"$here/tour.sh" "$round"
agent-sim down
python3 "$here/order.py" merge /tmp/block-counts "$out"
rm -rf /tmp/block-counts
