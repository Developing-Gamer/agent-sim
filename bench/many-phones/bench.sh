#!/bin/bash
# bench.sh TAG N [SECS] [QUERY] [ANIM]: N phones pool1..N already booted. ANIM phones (default N) open the dino game
# and are played by bots; the rest stay at the home screen. After 40 s settle, measure SECS s: per-phone fps (from the
# ring's sequence, bot-side), VM CPU, context switches/s, per-process CPU. Appends a JSON line to $OUT/results.jsonl
# (OUT defaults to ~/many-phones). Needs this directory served on port 8000: python3 -m http.server 8000.
export PATH=$PATH:~/.local/bin
tag=$1; n=$2; secs=${3:-60}; q=${4:-fps=30}; anim=${5:-$n}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
H=${OUT:-$HOME/many-phones}; mkdir -p $H/runs; R=$H/runs/$tag.$(date +%H%M%S); mkdir -p $R
phones=$(seq -f pool%g 1 $anim | tr '\n' ' ')
pkill -f '[b]ot.py' 2>/dev/null
if [ "${FRESH:-1}" = 1 ]; then for p in $phones; do agent-sim --device $p terminate com.apple.mobilesafari >/dev/null 2>&1 & done; wait; sleep 5; fi
for p in $phones; do agent-sim --device $p open "http://127.0.0.1:8000/dino2.html?$q" >/dev/null 2>&1 & done; wait
sleep 40
cd "$HERE"
for p in $phones; do python3 bot.py $p $((secs + 25)) > $R/bot_$p.log 2>&1 & done
sleep 15
snap(){ ps -eo pid,comm,cputimes --no-headers > $1; }
cpu() { awk '/^cpu /{print $2+$3+$4+$7+$8, $2+$3+$4+$5+$6+$7+$8, $2+$3, $4, $7+$8}' /proc/stat; }
cs() { awk '/^ctxt/{print $2}' /proc/stat; }
snap $R/ps1; read b1 t1 u1 s1 i1 < <(cpu); c1=$(cs); T1=$(date +%s.%N)
sleep $secs
snap $R/ps2; read b2 t2 u2 s2 i2 < <(cpu); c2=$(cs); T2=$(date +%s.%N)
wait
python3 - "$tag" "$n" "$anim" "$R" $b1 $t1 $b2 $t2 $u1 $u2 $s1 $s2 $i1 $i2 $c1 $c2 $T1 $T2 <<'PY'
import sys, json, glob, collections
tag, n, anim, R = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
b1,t1,b2,t2,u1,u2,s1,s2,i1,i2,c1,c2,T1,T2 = map(float, sys.argv[5:])
ncpu = 8
busy = ncpu*(b2-b1)/(t2-t1); usr = ncpu*(u2-u1)/(t2-t1); sysc = ncpu*(s2-s1)/(t2-t1); irq = ncpu*(i2-i1)/(t2-t1)
per = {}
allf = []
for p in sorted(glob.glob(f"{R}/bot_*.log")):
    rows = [json.loads(l) for l in open(p) if '"game_fps"' in l][15:15+int((T2-T1))]
    f = sorted(r['game_fps'] for r in rows) or [0]
    name = p.split('bot_')[1][:-4]
    per[name] = dict(mean=round(sum(f)/len(f),1), p10=f[len(f)//10], min=f[0], n=len(f))
    allf += f
def rd(fn):
    d = {}
    for l in open(fn):
        p = l.split()
        if len(p) >= 3 and p[-1].isdigit(): d[p[0]] = (' '.join(p[1:-1]), int(p[-1]))
    return d
a, b = rd(f"{R}/ps1"), rd(f"{R}/ps2")
by = collections.Counter()
for pid,(c,t) in b.items():
    by[c] += t - (a[pid][1] if pid in a else 0)
dt = T2 - T1
procs = {k: round(v/dt, 2) for k, v in by.most_common(14)}
means = [v['mean'] for v in per.values()]
allf.sort()
res = dict(tag=tag, phones=n, anim=anim, fps_mean=round(sum(means)/max(1,len(means)),1),
           fps_min_phone=min(means) if means else 0, fps_p10=allf[len(allf)//10] if allf else 0,
           cpu=round(busy,2), usr=round(usr,2), sys=round(sysc,2), irq=round(irq,2), cs_per_s=int((c2-c1)/dt),
           per=per, procs=procs)
import os
open(os.path.join(os.path.dirname(R), '..', 'results.jsonl'),'a').write(json.dumps(res)+'\n')
print(f"{tag}: {n} phones ({anim} anim) fps mean {res['fps_mean']} (worst phone {res['fps_min_phone']}, p10 {res['fps_p10']}) "
      f"cpu {res['cpu']} (usr {res['usr']} sys {res['sys']} irq {res['irq']}) cs/s {res['cs_per_s']}")
print("  procs:", procs)
PY
