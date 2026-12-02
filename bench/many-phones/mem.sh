#!/bin/bash
# mem.sh N: memory summary for phones pool1..N (PSS per phone, system)
t=0
for i in $(seq 1 $1); do cg=$(systemctl --user show -p ControlGroup --value agent-sim-phone-pool$i); s=0; for p in $(cat /sys/fs/cgroup$cg/cgroup.procs 2>/dev/null); do v=$(sudo awk '/^Pss:/{print $2}' /proc/$p/smaps_rollup 2>/dev/null); s=$((s+${v:-0})); done; t=$((t+s)); done
echo "mem: phones $1 PSS total $((t/1024)) MB ($((t/1024/$1)) per phone); $(free -m | awk '/Mem/{print "used "$3" avail "$7}') swap $(free -m | awk '/Swap/{print $3}') MB; pagetables $(awk '/PageTables/{print int($2/1024)}' /proc/meminfo) MB; ksm sharing $(($(cat /sys/kernel/mm/ksm/pages_sharing)*4/1024)) MB"
