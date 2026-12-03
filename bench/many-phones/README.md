# Many phones playing a game at once

The rig behind docs/BENCHMARKS.md's "Six phones animating at once" and "Eight phones and more". Phones are
`scripts/pool.sh` phones (pool1..poolN, `--fidelity compact`); each opens `dino2.html` (a Chrome-dino-style runner made
of composited layers, `?fps=30` caps it) in Safari, and `bot.py` plays it through the frame ring and the touch socket,
printing the frames it saw each second.

    cd bench/many-phones && python3 -m http.server 8000 &     # the pages
    ./final.sh after 8 8 A8      # boot 8 phones through pool.sh, one warm-up run, three measured runs of 60 s
    ./final.sh before 8 8 B8     # the same with the previous defaults (no swap for phones, KSM always fast)
    ./bench.sh TAG N [SECS] [QUERY] [ANIM]   # one run on phones already booted; FRESH=0 keeps Safari's page
    ./mem.sh N                   # PSS per phone, swap, page tables, KSM
    ./pin.sh one|two|ring2|none N, ./knobs.sh base|ksm0|ksmslow|slice1|slice6   # the host experiments
    ./hidcheck.sh N              # which phones' backboardd still serves the touch socket
    python3 perf-buckets.py folded.txt   # CPU by kind from `perf script | stackcollapse-perf.pl --all`

`jsbench.html` is a JS-heavy page that reports its timings to the server's log (`/jsresult?...`). Results go to
`~/many-phones/results.jsonl` (`OUT=`). Throw away the first run after a boot: Safari and SpringBoard translate their
code live then. The scripts need passwordless sudo for KSM, swap and `taskset`, and `bot.py` needs numpy
(`python3-numpy`; without it every bot exits at once and the runs read 0 fps).
