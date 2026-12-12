#!/bin/bash
# pin.sh MODE N: set CPU affinity of every thread of phones pool1..N. MODE: none | one (phone i -> cpu (i-1)%8)
#   | two (phone i -> cpus 2k,2k+1 with k=(i-1)%4) | ring2 (phone i -> i-1, i mod 8) | spread (8 cpus / N, rounded)
mode=$1; n=$2
for i in $(seq 1 $n); do
  case $mode in
  none) c=0-7 ;;
  one) c=$(( (i-1) % 8 )) ;;
  two) k=$(( (i-1) % 4 )); c=$((2*k)),$((2*k+1)) ;;
  ring2) c=$(( (i-1) % 8 )),$(( i % 8 )) ;;
  *) c=$mode ;;
  esac
  cg=$(systemctl --user show -p ControlGroup --value agent-sim-phone-pool$i)
  for p in $(cat /sys/fs/cgroup$cg/cgroup.procs); do sudo taskset -a -c -p $c $p >/dev/null 2>&1; done
done
echo "pinned $mode $n"
