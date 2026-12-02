# Benchmarks

`bench/run` measures one phone: boot time, app launches (first frame and settled screen, median of 3), scrolling a
list in Settings (median of 3; a run counts only when Settings is in front and the list moved), touch-to-frame
latency, CPU at rest and memory. It uses x86Sim's own `tests/perf.py` for the measurements and writes JSON.

All numbers: x86Sim 0.5.2, iOS 27.2 runtime (24B8117), 8 vCPU / 16 GB cloud VMs without a GPU, Ubuntu 24.04.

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
where all of them stay smooth; eight dropped to about 17.

x86Sim 0.8 publishes a frame only for a reader that asks for it (the frame ring's `want_ns`, offset 48): a phone that
nothing reads publishes one frame a second. agent-sim's readers ask; a tool that reads the ring itself must too
(`crates/agent-sim/src/ring.rs`).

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

## Not measured yet

- Scrolling performance per phone with several phones animating at once.
- Pinning the drawing threads to their own cores; Linux 6.11+.
- End-to-end touch-to-pixels in a browser.
