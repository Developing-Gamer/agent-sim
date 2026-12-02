#!/bin/bash
# hidcheck.sh N: per phone, whether backboardd listens on simhid.sock, and its backboardd pid / start time
L=$(ss -xlp 2>/dev/null | grep simhid)
for i in $(seq 1 $1); do
  cg=$(systemctl --user show -p ControlGroup --value agent-sim-phone-pool$i)
  bb=$(for p in $(cat /sys/fs/cgroup$cg/cgroup.procs 2>/dev/null); do [ "$(cat /proc/$p/comm 2>/dev/null)" = backboardd ] && echo $p; done | tr "\n" " ")
  echo "pool$i listen=$(grep -c "device-a64-pool$i/" <<<"$L") backboardd=[$bb] started=$(for p in $bb; do ps -o lstart= -p $p; done)"
done
