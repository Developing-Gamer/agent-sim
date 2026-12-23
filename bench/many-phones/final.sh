#!/bin/bash
# final.sh before|after N ANIM TAG: boot N phones with the old defaults (before) or this branch (after, through
# pool.sh), warm once, then three measured runs with ANIM phones animating
mode=$1; n=$2; anim=$3; tag=$4
export PATH=$PATH:~/.local/bin X86SIM_VERSION=0.8.1 AGENT_SIM_SERVICES=min LP_NUM_THREADS=2 AGENT_SIM_PAUSE_AFTER=0; umask 022
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SC=$HERE/../../scripts
pkill -f "[b]ot.py"; $SC/pool.sh down >/dev/null 2>&1
sudo dmesg -C
if [ $mode = before ]; then
  export AGENT_SIM_HOST_MEMORY=0
  sudo swapoff /dev/zram0 2>/dev/null; echo 0 | sudo tee /sys/fs/cgroup/user.slice/memory.swap.max >/dev/null
  echo 1000 | sudo tee /sys/kernel/mm/ksm/pages_to_scan >/dev/null; echo 1 | sudo tee /sys/kernel/mm/ksm/run >/dev/null
  for i in $(seq 1 $n); do $SC/phone.sh start pool$i >/dev/null 2>&1; TIMEOUT=600 $SC/phone.sh wait pool$i 2>&1 | grep -v accessib; done
else
  grep -q zram0 /proc/swaps || sudo systemctl restart agent-sim-zram
  TIMEOUT=600 $SC/pool.sh up $n 2>&1 | grep -v accessib
  sleep 130
fi
echo "ksm pages_to_scan $(cat /sys/kernel/mm/ksm/pages_to_scan); swap.max $(cat /sys/fs/cgroup/user.slice/memory.swap.max); $(grep -c zram /proc/swaps) zram"
"$HERE/mem.sh" $n
"$HERE/bench.sh" ${tag}_warm $n 45 fps=30 $anim | head -1
for r in 1 2 3; do "$HERE/bench.sh" $tag $n 60 fps=30 $anim | head -1; done
"$HERE/mem.sh" $n
echo "oom kills: $(sudo dmesg | grep -c "Out of memory: Killed")"
