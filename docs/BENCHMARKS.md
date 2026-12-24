# Benchmarks

`bench/run` measures one phone: boot time, app launches (first frame and settled screen, median of 3), scrolling a
list in Settings (median of 3; a run counts only when Settings is in front and the list moved), touch-to-frame
latency, CPU at rest and memory. It uses x86Sim's own `tests/perf.py` for the measurements and writes JSON.

Unless a section says otherwise, the numbers are of x86Sim 0.5.2, the iOS 27.2 runtime (24B8117) and 8 vCPU / 16 GB
cloud VMs without a GPU, Ubuntu 24.04.

## 0.3.1 and 0.4.0, on one machine

The same commands on a Boat `large` (AMD Ryzen 9 9950X, 8 vCPU / 16 GB, Ubuntu 24.04) with agent-sim 0.3.1 and with 0.4.0
shortly before its release, both on x86Sim 0.8.1. 0.3.1 no longer sets up a new machine (#71), so it had that repaired.
Times are medians. Boots, launches and scrolling were measured in turns, a few minutes apart, because other guests of the
host slow a phone down by up to a half.

| | 0.3.1 | 0.4.0 |
|---|---|---|
| `scripts/setup-vm.sh` on a new machine | 762 s | 417 s |
| First boot of a new phone, part of it | 335 s | 165 s |
| Boot until `agent-sim up` is back (`bench/boot`) | 21 s | 14 s |
| Safari started for the first time, until its screen can be read | 11.4 s | 4.0 s |
| Settings started again, until its screen can be read | 7.0 s | 3.5 s |
| Disk for one phone, and for everything | 1.2 GB, 39.5 GB | 0.7 GB, 27.7 GB |
| Phone at rest: programs, memory (PSS) | 105, 1.8 GB | 71, 1.5 GB |
| The same with four apps open | 161, 4.2 GB | 100, 2.4 GB |
| Memory of the machine in use, four apps open | 5.3 GB | 3.1 GB |
| `agent-sim record`, 8 s of a still screen: CPU time | 8.4 s | 1.5 s |
| Settings scrolling (`bench/run`) | 44.5 fps | 44.4 fps |

How long a command takes, as a process of its own and as a call to `agent-sim mcp`, whose answer to an action is the
screen once it is still (`bench/latency`):

| Command | 0.3.1 | 0.4.0 | MCP tool | 0.3.1 | 0.4.0 |
|---|---|---|---|---|---|
| `snapshot` | 287 ms | 14 ms | `snapshot` | 289 ms | 17 ms |
| `screenshot`, JPEG | 168 ms | 10 ms | `screenshot` | 166 ms | 7 ms |
| `tap TEXT` | 457 ms | 107 ms | `tap` a text, a page opens | 2041 ms | 1830 ms |
| `tap X Y` | 234 ms | 87 ms | `tap` a text field | 2017 ms | 1520 ms |
| `scroll` | 582 ms | 426 ms | `scroll` | 1159 ms | 702 ms |
| `wait` for a text that is there | 348 ms | 20 ms | `type` into a field | 1126 ms | 432 ms |
| `clipboard` | 124 ms | 14 ms | `key` | 1736 ms | 375 ms |

A snapshot of a long web page takes 88 ms instead of 1136, and with a build beside the phone 78 instead of 2296
(`bench/snapshot`). Scrolling is no faster: drawing on the CPU sets its pace.

Whole tasks as an agent does them over MCP, nine times each, three after each of three boots (`bench/latency --flows`).
0.3.1 did not get to the end of some, because a tap or the typed text never reached the app; its times are of the others:

| Task | 0.3.1 | 0.4.0 |
|---|---|---|
| Settings: search, open a page, change a switch, go back | 16.8 s, 3 of 9 failed | 12.2 s |
| Safari: open a page, fill in a form, send it | 18.9 s | 6.2 s |
| Messages: open a conversation, write a text, go back | 17.1 s, 6 of 9 failed | 9.1 s |

## Current setup, by CPU

The phone as `scripts/setup-vm.sh` and `scripts/phone.sh` set it up: iPhone 17 Pro drawn at 2x, pre-translated
runtime, x86Sim's slim services plus the ones apps need, Metal on Mesa's CPU Vulkan driver, Reduce Transparency and
Reduce Motion on.

| | AMD EPYC Zen 5 (9455) | AMD EPYC Zen 3 (Milan) |
|---|---|---|
| New phone's first boot | 112 s | about 6.5 min |
| Boot to home screen | 12–13 s | 20–22 s |
| App launch, first frame | 0.4–0.7 s | 0.8–1.4 s |
| App launch, settled (Settings, Safari) | 2.2–2.4 s | 2.3–2.9 s |
| Settings scrolling | **54.7 fps** (frame p50 16.7 ms, p95 25.7 ms) | 21–22 fps |
| Touch to first new frame (p50) | 13.5 ms | 21–34 ms |
| CPU at rest | about 0 | |
| Memory in use | 2.7 GB | 1.6–2.0 GB |

The Zen 3 column predates `bench/run` and the last two settings (software drawing, single runs), so it is a lower
bound. Per core speed matters most: the same 8 vCPUs on Zen 5 boot a new phone 3.5 times faster.

## What each step bought (Zen 5, `bench/run`)

| Setup | Settings scroll | Touch to frame | Settled launch | Boot |
|---|---|---|---|---|
| Software drawing, slim services, 2x | 39.8 fps | 88 ms | 3.3–3.6 s | 13.4 s |
| + Reduce Transparency and Motion | 47.4 fps | 80 ms | 3.3–3.6 s | 13.5 s |
| + Metal on lavapipe, 6 threads | 53.1 fps | 64 ms | 2.2–2.4 s | 17.1 s |
| + sleepd and the services apps need | **54.7 fps** | **13.5 ms** | **2.2–2.4 s** | **12.5 s** |

## Earlier steps (Zen 3, single runs)

| Setup | Boot to home | Settings scroll | Touch to frame (p50) | Memory |
|---|---|---|---|---|
| iPhone 17 Pro, Metal on lavapipe, no pre-translation | 42 s | 40 fps | 475 ms | 5.7 GB |
| + pre-translated runtime | 34 s | 24 fps | 259 ms | 2.7 GB |
| software drawing instead of Metal | 32 s | 14 fps | 27–68 ms | 2.2 GB |
| + slim background services | 22 s | 14 fps | 27–68 ms | 1.6 GB |
| + iPhone 17 Pro (at 2x) | 20–22 s | 21–22 fps | 21–34 ms | 1.6 GB |

## What the numbers say

- **Pre-translation** halves memory and boot time: without it every app translates the system frameworks' ARM
  code on first use.
- **Drawing is the bottleneck for motion.** Software drawing renders every frame on the CPU as translated code;
  frame rate follows pixel count (the 2x device scrolls about 1.5 times faster than 3x). Blur and motion effects
  cost about 20%. Metal on lavapipe moves drawing into native code and is fastest once the effects are off.
- **CPU generation matters more than anything else tried.** Zen 5 roughly doubles boot, launch and scroll speed
  over Zen 3 at the same core count.
- Turning off more services than x86Sim's `slim` list (Siri, Spotlight, iCloud, Home, Wallet) did not help.

Adding back `com.apple.sleepd` matters most for the last row. Without it SpringBoard keeps retrying and about 1.3 cores
stay busy with nothing on screen, which also slowed touches. With it the phone is idle at rest.

## Several phones on one VM (Zen 4c EPYC 8224P, 8 vCPU / 16 GB)

Three phones booted one after another; each one was checked to still draw by opening Settings after every boot.

| | Without KSM | With KSM (`MemoryKSM=yes`, 1000–2000 pages per scan) |
|---|---|---|
| Memory in use, VM idle | 1.7 GB | 1.7 GB |
| One phone | 4.5 GB | 4.7 GB |
| Three phones, 2 min after the last boot | **8.7 GB** | **6.8 GB** (2.2 GB of pages merged) |
| Load average, three phones at rest | 1.0 | 1.5 (KSM's own scanning) |
| Boot with other phones running | 29–32 s | 29–32 s |
| One phone at rest: CPU | 0.2–0.4 cores | 0.7 cores (about 0.4 of it is KSM scanning) |

This ran on a slower CPU than the tables above: the same VM, resumed, came back on an EPYC 8224P (Zen 4c), where one
phone boots in 25–31 s instead of 12–13 s on Zen 5. Memory does not depend on the CPU. Check `lscpu` before comparing
numbers across runs; a cloud provider may place the same VM type on different hardware.

Every phone kept drawing while the others booted. One phone needs about 2.3 GB on its own and about 1.7 GB with
KSM, so memory allows six phones on a 16 GB VM and about twelve on 32 GB. CPU sets the real limit: a phone at rest
costs nearly nothing, but a phone that is scrolling or animating keeps up to six drawing threads busy
(`LP_NUM_THREADS`); set it lower when many phones animate at once. KSM pays off only with several phones: with one
it just scans, so `scripts/pool.sh` turns it on when it starts two or more.

### Six phones animating at once (Boat `large`, 8 vCPU / 16 GB, AMD EPYC)

Six phones each ran Safari with a small browser game (a Chrome-dino-style runner built from composited layers, capped
at 30 fps) that a bot plays through the frame ring and the touch socket. Frames per second are what each phone
published, from the ring's sequence number; mean of the six phones over 60 s, one run each.

| Setup | Frames per second per phone | VM CPU |
|---|---|---|
| x86Sim 0.7.3, `lean` services, 2x | 10 to 14 (one run lost a phone to the out-of-memory killer) | 7.1 to 7.7 of 8 |
| x86Sim 0.8.1, only `sleepd` added to the slim list, 2x | 17 | 7.0 |
| 0.8.1 again with the game capped at 24 fps | 18 | 6.7 |
| 0.8.1 with backboardd drawing without Metal (`X86SIM_METAL=iconservicesagent`) | 12 | 6.8 |
| 0.8.1 with one of the six phones at 1x | 21 (all six) | 6.9 |
| **0.8.1, all six at 1x (402×874)** | **26 (lowest second 22)** | **5.8** |
| the same, with one ffmpeg recording the 3×2 mosaic | 24 (lowest second 19) | 6.4 |
| all six at 1x, pre-translated image up to date (`aot update`), `AGENT_SIM_SERVICES=min` | 27 | |
| the same with `LP_NUM_THREADS=1` | 25 | |
| the same with eight phones | about 17.5 | |
| the same, game uncapped | 30 (mean; lowest tenth of seconds 23) | |

Drawing at 1x gave the largest step (17 to 26 fps): a 1x phone has a quarter of the pixels of a 2x one, and the
recording shows the phones at that size anyway. The step from 0.7.3 to 0.8.1 (10 to 14, then 17) also changed the
services to `sleepd` alone, which Safari needs; the two were not measured apart. Software drawing in backboardd (no
Metal) was slower. A phone that animates costs far more than the at-rest figures above: darlingserver, mtlvk,
WebContent, MobileSafari and backboardd together use about one core per phone, and the VM runs 130 000 to 220 000
context switches a second. The 1x phones are `--fidelity compact` (a device type of agent-sim's own, "iPhone 17 Pro
(at 1x)": the iPhone 17 Pro at 402×874, scale 1, added to x86Sim's `devicetypes-a64.json`). Six phones is the point
where all of them stay smooth; eight dropped to about 17 (later measurements, below, put eight at 23 to 27 with a
healthy pre-translated image).

x86Sim 0.8 publishes a frame only for a reader that asks for it (the frame ring's `want_ns`, offset 48): a phone that
nothing reads publishes one frame a second. agent-sim's readers ask; a tool that reads the ring itself must too
(`crates/agent-sim/src/ring.rs`).

### Eight phones and more: a profile and what it changed (Boat `large`, 8 vCPU / 16 GB, AMD EPYC with AVX-512)

The same game and bots as above (capped at 30 fps, compact 1x, `AGENT_SIM_SERVICES=min`, `LP_NUM_THREADS=2`), measured
more carefully: each configuration boots its phones, plays one warm-up run that is thrown away (after a boot, Safari
and SpringBoard translate their code live and the first minute is 2 to 6 fps slower), then three runs of 60 s, each
with Safari started fresh. Frames per second are the bots' (frames seen from the ring), mean per phone over the
minute; "lowest p10" is the worst phone's tenth-percentile second. Run-to-run noise is about ±2 fps at eight phones.
The rig is in `bench/many-phones` (`final.sh before|after N ANIM TAG`).

**Where the CPU goes** (`perf record -a -g` for 25 s with six phones playing, 5.5 of 8 cores busy, 227 000 context
switches a second; `x86sim profile` for each process's guest functions):

| Share of busy CPU | What |
|---|---|
| 35% | translated guest code: MobileSafari 10%, WebContent 8%, the Core Animation commit threads 7%, SpringBoard, backboardd, iosurfaced, metalhostd 1 to 2% each. Flat profiles: `objc_msgSend`, `CA::Render::Updater`, `HitTestTree`, WebCore layout, nothing above 5% |
| 28% | the kernel inside system calls, almost all of it Darling's Mach messaging: `sendmsg`/`sendmmsg` 6.7%, `recvmsg`/`recvmmsg` 4.3%, `futex` 3.9%, `read` 4.1% (3.4% is darlingserver reading `/proc/<pid>/maps`), `epoll` 2.1%, `process_vm_readv`/`writev` 1.5% |
| 7% | darlingserver's own code (locks, message queues). With its kernel time, darlingserver is 18% of all CPU |
| 6% | drawing: mtlvk 3.2% and lavapipe's rasterizer 3.1% (at 1x the drawing is cheap) |
| 3.4% / 3.3% | reschedule IPIs and interrupts / KSM's scanner (ksmd) |
| 1.9% | the bots (Python) |
| 0.5% | the translator itself (dynarmic compiling); the AOT image covers nearly everything |

So the CPU is not in rendering and not in translating: it is in running translated UI code and in Darling's
message passing between a phone's processes (each `mach_msg` is a round trip through darlingserver over a Unix
socket). darlingserver answers every `mach_vm_map` of a shared memory entry (XPC and IOSurface buffers, every frame)
by opening and parsing `/proc/<pid>/maps` again (`Process::memoryRegionInfo`), 3 to 4% of the machine; caching it
would have to happen in x86Sim's Darling. IPC is low (0.87 instructions per cycle) and the VM takes 38 million iTLB
misses a second. backboardd's frame log shows the drawing chain is latency-bound: "1201 swaps waited for the GPU to
catch up (16.1 ms on average)".

**Per phone memory** (eight phones, PSS): mtlvk 216 MB (mostly heap and 53 MB of buffers shared with the phone),
SpringBoard 140, MobileSafari 99, WebContent 79, backboardd 67; 73 processes and about 1.2 GB a phone, plus 160 to
195 MB of page tables a phone (1.3 to 1.5 GB for eight: page tables cannot be shared or swapped). KSM shares 2 to
4.7 GB across eight phones.

**What changed and what it bought** (eight phones unless said; before = this repository's previous defaults):

| | Before | After |
|---|---|---|
| Six phones playing | 27.3, 26.8, 27.4 fps (lowest p10 24.0); 5.1 to 5.5 cores | (unchanged) |
| Eight phones playing, fps of the phones that ran | 24.9, 25.3, 26.7 (7 of 8 ran: one phone stopped, its Darling server crashed; fixed since, below) | 25.2, 23.0, 27.1 (7, 7 and 6 of 8 ran, same cause) |
| CPU, eight phones | 5.6 to 6.4 cores, ksmd 0.18 to 0.23 | 5.2 to 6.6 cores, ksmd 0.03 |
| Phones killed for memory | one OOM kill in three clean sessions of eight phones (three more while a 1.7 GB tmpfs, below, also held memory), with 10 GB of swap free that phones could not use | none in 3 sessions of 8, 10 and 12 phones |
| Ten phones playing | (not run: no memory) | 17.0, 13.8, 22.5 fps (10, 9 and 9 of 10 ran, the same crash); 6.7 to 7.7 cores, 4.9 GB in zram |
| Twelve phones booted, six playing, six at the home screen | (not run: no memory) | 17.1, 18.1, 15.4 fps (5 of 6 ran); 6.7 to 6.9 cores; 10.2 GB used, 2.8 GB in zram |
| Twelve phones at the home screen | | 0.8 cores in all; 7.1 GB used, 6.3 GB in zram |

Eight phones all smooth is within reach of the CPU (the seven that ran averaged 23 to 27 fps on 5.2 to 6.6 cores,
both before and after); what stopped it was the phone lost in most sessions, a crash of Darling's server that is fixed
now (below). Ten phones fit in memory now and play at 14 to
22 fps; twelve fit at rest. The six phones at the home screen in the mixed run cost more CPU than at rest (6.7 to 6.9
cores against 5.3 for six playing alone), most likely swapping in and out of zram under pressure.

The two changes kept:

- **Compressed swap that phones can use** (`scripts/setup-vm.sh`, `AGENT_SIM_HOST_MEMORY`): Boat's image sets
  `memory.swap.max=0` on `user.slice` at every boot, so phones could never swap and with eight phones the kernel
  killed one (SpringBoard or MobileSafari) in most sessions with 10 GB of swap free. Setup now adds zram (half of RAM,
  zstd, about 4 to 1 here: 5.9 GB of phone memory in 1.4 GB) and `phone.sh` lifts the cgroup limit when zram is on.
  A disk swap file instead let the kernel push 8.9 GB to disk and fps fell to 15.
- **KSM slows down after the boots** (`scripts/pool.sh`, `AGENT_SIM_KSM_IDLE_SCAN=100`): ksmd at 1000 pages per 20 ms
  used 0.15 to 0.3 of a core with eight phones; 100 pages keeps merging new pages and costs 0.02 to 0.05. In
  interleaved runs: 17.3 and 22.2 fps against 17.5 and 19.0 with the fast scan (a slow session); stopping KSM entirely
  gave 26.1 and 23.9 against 24.5 and 23.1. The CPU saving is certain; the fps gain (about 1.3) is within the noise
  of single runs but showed in both sessions.

Tried and not kept (eight phones, interleaved with the default in the same session):

| Change | Result | Why not |
|---|---|---|
| Each phone pinned to one CPU (`CPUAffinity`, Seastar-style) | 19.5 fps against 26.2; worst p10 7.9 | a frame is a chain of four or five processes that needs bursts above one core |
| Two phones per pair of CPUs | 15.6 against 23.4 and 24.9 | the same, worse |
| Each phone on two CPUs, rings overlapping | 24.5 against 23.4 and 24.9 | no gain; the scheduler already spreads them |
| EEVDF `base_slice_ns` 1 ms / 6 ms (default 2.8) | 22.4, 23.0 / 19.4, 19.6 against 24.5, 23.1 | shorter slices cost switches, longer ones latency |
| WebContent without JavaScriptCore's JIT (`JSC_useJIT=0`, like V8's jitless) | 11.9, 16.9 fps against 19.0, 21.2; a JS-heavy page 690 to 740 ms against 320 to 370 (loops 5 times slower) | the game's JIT code is translated once and stays hot; the interpreter is slower |
| The AOT image on 2 MB pages (`X86SIM_A64_AOT_HUGE=1`, `X86SIM_A64_THP=1`, a `huge=always` tmpfs at `/tmp/x86sim-a64-img`) | the copy was built (1744 MB on 2 MB pages) but no process mapped it: guest processes inherit `PR_SET_THP_DISABLE` and x86Sim's exception needs Linux 6.18 (the VM has 6.8); the 1.7 GB copy pushed two of eight phones into the OOM killer | needs a newer kernel; costs 1.7 GB of RAM |
| App accessibility off | 19.9, 19.5 against 19.0, 17.5 | inside the noise, and `agent-sim snapshot` needs it on |
| `AGENT_SIM_JIT_LIVE=0` (apps use the shared image instead of their own code caches) | 21.6 against about 21 (one run, one phone lost) | not shown to help the frame rate, but the default since, for the memory: one phone's processes take 1601 MB at rest instead of 2127, and 2192 MB with four apps opened instead of 3400 (PSS, medians of three boots each, in turn) |
| `LP_NUM_THREADS=1` | 25 against 27 (six phones, earlier) | slower frames |
| CPU frequency governor | not available: the VM has no cpufreq | |

Things that matter more than any setting:

- **A healthy pre-translated image.** An `aot update` that ran while Boat was still restoring the VM's disk (its home
  is a FUSE filesystem for the first minutes after a resume, where Darling cannot bind sockets: "Invalid cross-device
  link") marked 1233 chunks failed, and x86Sim's boot-time upkeep then assembled an image of 337 chunks (0.9 million
  blocks) instead of 1720 (10.7 million): with it, eight phones played at 14 to 17 fps on 7.6 cores. `x86sim aot
  update --force` with no phone running rebuilt it. Check `x86sim aot status` when phones are slower than expected.
  On a fresh VM the parallel builders of the first setup raced (all but the first failed to reach the container's
  shellspawn): 928 of 1725 chunks stayed "failed", which `--force` does not retry, but `update --only / --force` does.
  `patches/x86sim/0011` ends the race, and `setup-vm.sh` builds an image again that lacks more than a tenth of its code.
- **The host.** The VM moved between three physical hosts during this work (a resume can land anywhere), and on one
  of them the same eight phones ran at 0.59 instructions per cycle instead of 0.87.
- **A phone lost in most sessions** (fixed; next section).

### Eight and ten phones without losing one (Boat `large`, 8 vCPU / 16 GB, AMD EPYC without AVX-512)

In most sessions of eight or ten phones one phone stopped all at once: no new frame, its touch socket refusing
connections, and every one of its processes, backboardd included, ending its x86Sim log with `native abort() (tid
...): native frames:` and nothing after it. It looked like backboardd crashing in the translator and launchd not
starting it again, but backboardd was only one of the processes that went: Darling's server (darlingserver) had died
of a `SIGSEGV` first (its log: `fatal signal 11`), and with it the whole phone. launchd_sim does start a backboardd
that dies on its own again (in 3 s when killed). Two cores of the server showed the cause, a microthread stack freed
while an interrupt was still being handled on it (`patches/x86sim/0004-darlingserver-keep-the-interrupt-handlers-stack.patch`
has the details); it takes a thread suspended in a Mach wait whose continuation blocks again, which load makes
likely.

Same rig as above (`final.sh after N N TAG`: a warm-up run and three runs of 60 s, all phones playing), on a slower
host than the section above (no AVX-512; the CPU is saturated at eight phones, so the frame rates are lower than
there and vary from session to session with the host):

| | darlingserver as x86Sim 0.8.1 ships it | with the fix |
|---|---|---|
| Phones lost to a darlingserver crash | 4 of 8 in the first session (within 40 s of each other, during the warm-up), 2 of 8 in the second | none in 4 sessions of 8 phones (32 phones, 16 runs) and 2 sessions of 10 phones (20 phones, 8 runs) |
| Frames per second per phone, eight phones (mean of the session's phones in each run) | 8 to 13 for the phones that ran (second session, while a 6 GB download ran) | 16.3, 14.9, 11.6, 11.8 / 11.0, 10.8, 13.3, 12.3 / 7.7, 10.6, 11.4, 8.7 / 13.3, 14.0, 12.2, 11.6 (the first of each session is the warm-up); the slowest phone of a run 6.3 (a warm-up), every phone played every run |
| Ten phones | | 3.8, 7.1, 9.3, 10.9 / 7.1, 6.5, 7.3, 6.5; every phone played the last two runs of each session (slowest 9.6, 7.7 / 5.9, 4.3). In the warm-up and the first run of both, a few bots found the game late or not at all within their minute: with the CPU saturated (8.0 of 8) and 6.6 to 7.4 GB in zram, the page took longer than the rig's 40 s to load, though every phone ran throughout |
| CPU | 7.4 to 8.0 of 8 | 7.7 to 8.0 of 8 |

To bring a phone back whatever stops it, each phone now has a watchdog (`phone.sh watch`, a unit of its own beside the
phone's): when the touch socket stops being served after the boot, it ends a backboardd that hangs so launchd_sim
starts a new one (24 s from a frozen backboardd to a new one serving touches), and restarts a phone whose Darling server
is gone (home screen 43 s after the server was killed). It acted in none of the sessions with the fix; touches issued
meanwhile wait for it.

### Does the fix cost frame rate? (Boat `large`, 8 vCPU / 16 GB)

No. The sessions above ran slower than the earlier six- and eight-phone figures, on a different host, so one VM ran
six playing phones with the server swapped between sessions: x86Sim 0.8.1's own and the patched one, alternating, four
sessions each (a warm-up run and three runs of 60 s, as `final.sh after 6 6 TAG` does). Frames per second per phone,
mean of the six phones in each of the three runs:

| Session | darlingserver | fps | CPU time the host took (steal) |
|---|---|---|---|
| 1 | x86Sim's | 22.9, 24.9, 21.6 | not recorded |
| 2 | patched | 14.1, 16.2, 13.0 | not recorded |
| 3 | x86Sim's | 12.5\*, 16.4, 11.8 | not recorded, 16%, 15% |
| 4 | patched | 22.5, 25.0, 24.8 | 7%, 1%, 2% |
| 5 | x86Sim's | 12.7\*, 18.7, 18.0 | 16%, 13%, 14% |
| 6 | patched | 16.8, 16.4, 24.9 | 14%, 15%, 2% |
| 7 | x86Sim's | 21.5\*, 25.1, 25.8 | 0%, 0%, 1% |
| 8 | patched | 26.2, 25.2, 26.4 | 0%, 0%, 0% |

\* a phone did not play for the whole run, and counts as 0 in that mean.

Counting only phones that played, the means of the twelve runs are 20.4 fps with x86Sim's server and 21.0 with the
patched one. The spread between sessions is the host: with little or no steal both reach 25 to 26 fps. A phone failed
to play in 3 of the 12 runs with x86Sim's server (and in 2 of its 4 warm-ups), and in none of the patched server's.

### Run loops that wait without calls to Darling's server (Boat `large`, 8 vCPU / 16 GB, AMD EPYC)

In the profile of six phones above, 28% of the busy CPU goes into system calls, nearly all of them for messages between
a phone's programs. Counted in the server, with one phone that plays the same game at 30 fps, two of three calls to it
were for the waits of run loops: before each one a run loop puts its main queue's port into its port set and sets its
timer, and after it takes the port out again. Since patches 0052 and 0053 a program does that itself, in memory it
shares with the server, and it also waits there on more of its sets.

| Calls to the server in a second of the game | 0.4.0 | with 0052 and 0053 |
|---|---|---|
| All | 8,960 | 2,880 |
| Ports put into a set or taken out of it | 2,660 | 0 |
| Timers set or cancelled | 760 | 0 |
| Receives, and looks for a message | 2,950 | 810 |
| Sends | 1,720 | 1,150 |
| Requests that wait for their reply, and all others | 870 | 920 |

What that saves: two phones at once on one VM, one with the server and library of 0.4.0 and one with the new ones, under
the same load. They swap after half of the run, because other guests of the host slow a phone down by up to a half.
New as a share of old, over both halves (4 to 6 times 10 s each; the 8 minutes are 24 times 20 s, and the new one was
ahead in each). Where there are several runs, the host was quiet in the last one (other guests took at most 8% of the
CPU):

| Load | CPU time | Kernel's part | Darling's server | Instructions | Frames per second |
|---|---|---|---|---|---|
| The game, four runs | 0.81, 0.84, 0.85, 0.80 | 0.69, 0.71, 0.72, 0.69 | 0.54, 0.64, 0.62, 0.57 | 0.92, 0.90, 0.90 (three runs) | 1.00, 1.05, 1.01, 1.03 |
| The game for 8 minutes while other guests took 3 to 33% of the CPU time, not swapped | 0.85 | 0.72 | 0.66 | 0.94 | 1.07 |
| Settings scrolling (`agent-sim scroll`), two runs | 0.96, 0.95 | 0.92, 0.89 | 0.71, 0.69 | 1.01, 0.98 | |
| Home screen, nothing moves, two runs | 0.67, 0.80 | 0.57, 0.79 | 0.14, 0.27 | 0.83, 0.96 | |

A boot takes as many instructions as before (0.42 to 0.53 million million, four boots each). A single message costs the
same (`bench/mach-ping/run`), and setting a timer 0.06 µs instead of 8 to 10.

## Fidelity: fast and high (Zen 5 EPYC 4585PX, 8 vCPU)

`agent-sim setup --fidelity high` makes a phone that looks like Apple's simulator: the iPhone 17 Pro's own 3x and every
visual effect. The default, fast, draws at 2x with Reduce Transparency and Reduce Motion on. `agent-sim effects
full|reduced` switches the effects on an existing phone.

| | fast (2x, effects reduced) | high (3x, all effects) |
|---|---|---|
| Screen | 804×1748 | 1206×2622 |
| Boot to home screen | 18-21 s | 14-23 s |
| App launch, first frame | 0.5 s | 0.5 s |
| Settings scrolling | 48.9 fps (frame p95 33 ms) | 24.2 fps (frame p95 81 ms) |
| Touch to first new frame | 39 ms | 54 ms |

High fidelity draws 2.25 times the pixels and every blur, so motion runs at half the rate; static screens, launches and
`snapshot` cost the same. Use it for screenshots that must match a Mac's, and fast for agents driving apps.

![Control Center: fast (left) and high fidelity (right)](images/fidelity-control-center.jpg)

## Services for apps under test (Zen 4c EPYC 8224P)

| Services | Boot | CPU at rest | Phone memory |
|---|---|---|---|
| `AGENT_SIM_SERVICES=lean`: slim + what the built-in apps need | 19 s | 0.45 cores | 1.2 GB |
| `apps` (default): + locationd and every on-demand service of x86Sim's standard list | 26–27 s | 0.6 cores | 1.5–1.6 GB |

The first boot with the `apps` set does one-time work (Spotlight indexes the device) and runs busier for a minute or
two.

## Shader caches (Zen 4c EPYC 8224P)

Mesa (`~/.cache/mesa_shader_cache`) and metal2vulkan (`~/.cache/metal2vulkan`) keep compiled shaders between boots.

| Boot | Cache files written | Boot to home screen |
|---|---|---|
| Empty caches | 847 | 31 s |
| Second | 24 | 20 s |
| Third | 8 | 21 s |

Warm caches save about 10 s a boot. They live under the user's home, so every phone on the machine shares them, and
`setup-vm.sh`'s first boot fills them. A machine image or snapshot made after setup should keep `~/.cache`.

## Saved phones: VM memory snapshots

A phone cannot be checkpointed on its own (dozens of Darling processes, darlingserver, the Vulkan renderer and
their shared memory), but a VM provider that snapshots memory saves the whole machine with the phone running.
On Freestyle (AMD EPYC Milan, 8 vCPU / 16 GB), after a clean `setup-vm.sh` and a booted phone:

| | Time |
|---|---|
| Snapshot of the running VM | 3.8 s |
| New VM from the snapshot, first time | 78 s |
| New VM from the snapshot, again | **19 s** |
| Restored phone answers a launch (first new frame) | 2.0–2.5 s |

The restored phone was the same running phone (the VM's uptime carried on, no boot), and opened Settings with
its icons drawn. Compare a fresh VM: about half an hour of setup, then a boot. Boat's archive and resume keeps
the disk but not memory: the phone boots again, and the resumed VM can land on a different CPU.

## Streaming (`agent-sim serve`)

`agent-sim encode-bench` times the browser stream on synthetic scrolling frames (and scores quality by decoding
them again). For the 2x phone at full size (804×1748):

| | Before | After |
|---|---|---|
| Color conversion, Apple M-series | 10.7 ms | 0.7 ms (specialized per scale, rows on 4 threads) |
| H.264 encode, Apple M-series | 10.4 ms | 3.7 ms (OpenH264 camera mode) |
| Quality (luma PSNR) | 43.5 dB | 54.3 dB |
| Conversion + encode, Zen 5 VM | | 0.9 + 8.9 ms |

Since December 23 the pixel loops run with AVX2 and the bit instructions that come with it where the CPU has them,
picked at run time (`crates/agent-sim/src/wide.rs`); a 2x frame is converted on one thread instead of four and a 3x one
on two, into planes the stream keeps. The bytes are the same. CPU time per frame or picture, old and new code in turns in
one program, on six Boat `large` VMs (AMD Zen 4 and 5) with 4 to 15% steal; the hosts with little of it are at the low
end:

| | Before | After |
|---|---|---|
| Colours, 2x phone (804×1748) | 2.1 to 6.3 ms | 0.7 to 1.7 ms |
| Colours, 3x phone (1206×2622, streamed at half size) | 4.3 to 10.9 ms | 1.5 to 3.6 ms |
| Colours and H.264, 2x phone, a real screen scrolling | 10.3 to 17.5 ms | 7.8 to 11.6 ms (23 to 54% less) |
| Colours and H.264, 3x phone | 10.7 to 19.6 ms | 6.6 to 11.6 ms (22 to 52% less) |
| JPEG of a screenshot (402×874) | 1.3 to 2.3 ms | 1.1 to 1.8 ms (17 to 30% less) |

## Not measured yet

- Scrolling performance per phone with several phones animating at once.
- Pinning only lavapipe's drawing threads to their own cores (whole phones pinned were slower, above).
- End-to-end touch-to-pixels in a browser.
