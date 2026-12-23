# A real Mac next to the phones

`agent-sim mac` runs a real macOS 26 (Tahoe) VM on the same x86-64 Linux host as the x86Sim phones, so an agent can
also use Xcode, `xcodebuild` and Apple's own iOS Simulator when it needs them. It needs no GPU: macOS draws with Metal
on a paravirtual Apple GPU, which runs on the host's Vulkan driver, and on a host without a GPU that is Mesa's
lavapipe on the CPU. A host with a GPU uses it automatically.

**Inspired by [macbox](https://github.com/0xdaniell/macbox)** by 0xdaniell, which showed that macOS 26 with Xcode
and the Simulator runs well on Linux on Reims vGPU. agent-sim's implementation is its own (none of macbox's code or
text is here; macbox's license is PolyForm Noncommercial) and goes further in three places: no GPU is needed, the
install has no human steps, and Macs are copy-on-write clones of one installed disk.

> **Status: early.** On a Boat "large" VM with no GPU: the host stack builds, macOS 26 installs from Apple's recovery
> image to a desktop with SSH with no clicks, and clones boot with Metal on lavapipe ([What was
> measured](#what-was-measured)). Xcode, the Simulator pool and the phone commands on it are built but not yet run:
> Xcode needs an Apple Account to download, which this project does not have.

## Quick start

On Ubuntu 24.04 with KVM (nested KVM on a cloud VM), 8 CPUs, 16 GB of memory and about 60 GB free:

```sh
agent-sim mac doctor        # what the host has and lacks
agent-sim mac build         # Reims vGPU's release (its QEMU, reims-ctl, reims-util), tesseract (23 seconds here)
agent-sim mac install       # macOS 26 from Apple's recovery image to a golden disk, no clicks (asks you once to
                            # confirm Apple's licenses; --accept-apple-licenses where nobody can type)
agent-sim mac create m1     # a Mac: a copy-on-write overlay of the golden disk
agent-sim mac -m m1 up      # boots it and waits for SSH
agent-sim mac -m m1 ssh sw_vers
```

## Commands

Every command takes `-m NAME` (or `$AGENT_SIM_MAC`; the default Mac is `mac`).

| Command | What it does |
|---|---|
| `doctor` | Checks the CPU (AVX2, SSE4.2), KVM, memory, disk, the Vulkan device (a GPU, or lavapipe), the kernel, `/dev/udmabuf`, huge pages, the QEMU build, reims-ctl, tesseract, ssh, and whether a golden image exists |
| `build [deps\|reims\|source]` | Runs [scripts/mac-host.sh](../scripts/mac-host.sh): the Ubuntu packages, then Reims vGPU's own Linux release at a pinned version, checked against its SHA-256: its QEMU, reims-ctl and reims-util. `source` builds the same from their repositories, which a host with a glibc before 2.39, or `REIMS_REF`, does by itself |
| `install` | The unattended install below; `--resume` picks up an install that stopped. It runs on QEMU's VMware SVGA (`--display reims` to install on Reims); Macs made from it run on Reims |
| `create NAME [--checkpoints]` / `delete NAME` | A Mac from the golden image (overlays of the disk, the OpenCore image and OVMF's variables; its own SSH port and MAC address). `--checkpoints` makes one that can be checkpointed (below) |
| `up` / `down` / `status` | Start (and wait for SSH), shut down (`shutdown -h` over SSH, else the power button, then power off), list |
| `ssh [COMMAND]` | A shell, or a command, as the Mac's user |
| `screenshot -o F.png` | The screen, through QMP's screendump |
| `snapshot [--json]` | The text on screen (Tesseract OCR), one line each with a reference: `@e3 "Disk Utility" (869,517)` |
| `click @e3` / `click Terminal` / `click X Y` | A click on a reference of the last `snapshot`, on text found on screen, or on a point (`--right`, `--double`) |
| `type TEXT` / `type -` | Keys for the text (a US layout; `-` reads stdin, so a password stays out of `ps`) |
| `key cmd+space ret` | Chords and keys |
| `scroll down 5`, `wait TEXT [--gone]` | The wheel, and waiting for text |
| `golden [list\|delete NAME]` | The golden image's generations, which Macs stand on each, and deleting one no Mac uses |
| `checkpoint save\|load\|list\|delete NAME` | QEMU's savevm/loadvm memory snapshots, on a Mac made with `--checkpoints` (Reims's device blocks them) |
| `provision` | Sets macOS up for agents (below); the install runs it |
| `xcode PATH.xip` | Installs Xcode from a `.xip` you downloaded, accepts its license, runs its first launch, downloads the iOS runtime |
| `sims pool [N] \| list \| down` | N simulators named `agent-sim 1..N` on the newest runtime, booted; installs agent-device on the Mac, at the version below, and Node for it |

## The phone commands on a Mac's Simulator

A device named `mac:SIMULATOR` or `mac:MAC/SIMULATOR` sends agent-sim's phone commands to Apple's Simulator in a Mac
instead of to x86Sim:

```sh
agent-sim mac -m m1 sims pool 2
agent-sim -d 'mac:m1/agent-sim 1' launch com.apple.Preferences
agent-sim -d 'mac:m1/agent-sim 1' snapshot
agent-sim -d 'mac:m1/agent-sim 1' tap @e2
```

The seam is the device name: `main.rs` hands every command for a `mac:` device to `mac::sim::phone_command` before
x86Sim is looked for, and that maps it onto the Mac over SSH: `xcrun simctl` for apps, the screen, recording,
appearance, location, privacy, push, the status bar and the clipboard; `xcodebuild test-without-building` for
`test --xctestrun`; and [agent-device](https://github.com/callstack/agent-device) (MIT) for the accessibility tree
and touches, whose snapshot becomes agent-sim's own (`@e` references, the same text format and JSON). The MCP server
is the next step: its tools call the same per-command functions, so `mcp.rs` can route a `mac:` device the same way.
None of this has run yet: it needs Xcode, which needs an Apple Account to download.

agent-device's arguments change between its minor versions, so `sims pool` installs the one `mac/sim.rs` is written
for, 0.22.11, and Node 24 from nodejs.org (checked against its SHA-256) where the Mac has none new enough. Every
simulator has an agent-device session of its own, and every `snapshot` begins a new one, which attaches to the app on
screen. On the Home Screen, under an alert, and where an app shows web content, agent-device has no app to attach to:
the snapshot is then SpringBoard's own elements, and names `com.apple.springboard` as its app. A tap by coordinates
goes to the app of the last snapshot, so take one after a tap that opened another app.

## How the install works, with no clicks

1. **Make.** `reims-ctl create` downloads macOS's recovery image from Apple (through reims-util) and makes the VM's
   OpenCore image, which carries Reims vGPU's guest kexts, and OVMF. agent-sim takes those files into a Mac of its
   own: the disk on SATA (the installer finds no disk on NVMe), OVMF's variables as qcow2, OpenCore's boot menu
   turned on (five seconds, edited in the image's `config.plist` with mtools), and a 32 MB FAT volume named
   `AGENTSIM`, the seed, with agent-sim's scripts, the user's name and password, and its SSH public key.
2. **Recovery.** QEMU boots; agent-sim reads the screen with OCR every 10 s until Recovery's window shows, clicks
   **Utilities**, then **Terminal**, and types one line: `bash /Volumes/AGENTSIM/recovery.sh`. It erases the largest
   disk as APFS and runs Apple's `startosinstall --agreetolicense --nointeraction`, logging to the seed, which
   agent-sim reads from the host with mtools.
3. **Install.** The installer downloads macOS from Apple and restarts the VM a few times; agent-sim keeps a screenshot
   a minute in the Mac's `install-screens/` until Setup Assistant's first screen shows.
4. **Recovery again.** The installer moves whatever was on the volume before into `/Previous Content`, so the
   first-boot job cannot ride along from step 2 (tried: it ends up there). agent-sim restarts into the installer's
   Recovery from OpenCore's menu (it finds the entry by its label and moves the highlight, which it reads from the
   tile's colour, with the arrow keys), and `recovery2.sh` puts a LaunchDaemon on the Data volume (found by its APFS
   role), sets `METAL_ERROR_MODE=5`, and restarts; agent-sim picks "Macintosh HD" in the menu.
5. **First boot.** The LaunchDaemon makes the user (`sysadminctl`, an administrator), installs the SSH key, turns on
   Remote Login, writes passwordless sudo, marks the system Setup Assistant done, turns on automatic login, removes
   itself and the password, and restarts. SSH answered 46 s after the restart.
6. **Desktop.** macOS 26 still runs the user's own Setup Assistant at the first login, whatever the preference keys
   say, and quitting it logs the user out. So agent-sim writes the keys macOS 26.7 writes as each screen is passed
   (`skip-setup.sh`, read from a Mac that went through them), restarts once, and clicks through what is left:
   by the buttons' text where OCR reads it, and where it does not (dark text on light-grey buttons over Setup
   Assistant's grey bar), at the button's place in the 800 by 600 point panel, which is always centred: the forward
   button at the bottom right, and the bottom-left one on the Apple Account screen (Other Sign-In Options, then Sign
   in Later in Settings) and on FileVault's offer (Not Now). It answers the age range ("18 or older"), unlocks the
   screen with the password when it locked, and wakes a sleeping display with `caffeinate -u` over SSH. The desktop
   counts as up when the user owns the console, the Dock runs, no Setup Assistant does and the screen is unlocked.
7. **Provision** ([crates/agent-sim/src/mac/provision.sh](../crates/agent-sim/src/mac/provision.sh)): no sleep of any
   kind, no screen saver, Spotlight indexing off, automatic updates off, reduced transparency and motion,
   `DevToolsSecurity` on and the user in `_developer`, FileVault off, automatic login, and the Command Line Tools
   through `softwareupdate` (git, clang, make).
8. **Golden.** macOS shuts down; its disk, OpenCore image (menu off again) and OVMF variables move to `golden/`, and
   the install's Mac becomes an overlay like any other.

Each step is recorded in `macs/NAME/install.json`, so `--resume` goes on from the last one reached.

## Reims vGPU without a GPU

Reims vGPU (steelbrain/reims-vgpu) is a paravirtual Apple GPU for QEMU: macOS's Metal calls become a command stream
that the host library runs on Vulkan through metal2vulkan. On a host without `/dev/dri`, Vulkan is Mesa's lavapipe
(llvmpipe), which metal2vulkan supports; Reims picks a real GPU over lavapipe whenever one is listed, so the same
command line uses a GPU where there is one.

- **Linux 7.2.** Reims (its QEMU device and reims-ctl) refuses kernels before 7.2: before 7.2 a udmabuf over large
  folios has a malformed scatter table, and an AMD GPU's import of it binds the wrong pages of the guest's memory
  (Reims issue 185). That is a GPU's DMA import. Lavapipe does not import the dma-buf into a device; it maps guest
  memory on the CPU. So agent-sim skips the floor with `AGENT_SIM_MAC_KERNEL_FLOOR=off`, which it sets only when the
  host's Vulkan device is a CPU one and the kernel is older than 7.2. The release's QEMU, which it leaves as it is,
  learns the switch from a library loaded in front of it ([host-compat.c](../patches/reims-qemu/host-compat.c): the
  kernel's version reads 7.2.0 then, and Ubuntu 24.04's GLib gains the one function the release misses), a QEMU built
  from source from [a patch](../patches/reims-qemu/0001-kernel-floor-off-for-cpu-vulkan.patch); both are
  GPL-2.0-or-later, like QEMU. Measured: Recovery, and macOS 26.7.3's desktop with Metal 3, run on Ubuntu 24.04's 6.8
  kernel with lavapipe, and Recovery on its 7.0 kernel with the Reims of 2026-12-22. With a GPU on an older kernel,
  `doctor` warns and the floor stays.
- **`/dev/udmabuf`.** Reims maps the guest's IOSurfaces in place through udmabuf; without it, it takes a mapping per
  4 KiB page (or copies). The Boat VM has it (`root:kvm`); `mac-host.sh` adds the user to its group, and an ACL
  for the running session.
- **Pages of 2 MiB.** The guest's memory is shared memory, which Ubuntu gives only pages of 4 KiB, though Reims's QEMU
  asks for larger ones. `mac-host.sh` sets `/sys/kernel/mm/transparent_hugepage/shmem_enabled` from `never` to
  `advise`, for the programs that ask, now and at every start of the host (`/etc/tmpfiles.d/60-agent-sim-mac.conf`).
  Memory a Mac has not used yet then costs a fraction: a program in Recovery wrote 4 GB of it in 9.3, 4.4 and 4.0 s of
  CPU instead of 25.5, 18.8 and 21.9 (three boots each, taking turns; 7.0 kernel). Later uses, the time to Recovery's
  window and QEMU's resident memory (2% more) hardly change. On a host with a GPU `mac-host.sh` does this from Linux
  7.2 on only, because of the bug above. Without a GPU the guest's pages are only ever mapped for the CPU, and that
  mapping finds the right one in the kernels before 7.2 too (`drivers/dma-buf/udmabuf.c` of 6.8, 6.11 and 7.0). On 7.0
  a Mac in Recovery with its memory on such pages checked 2.5 GB with a known content for ten minutes while its Terminal
  scrolled, and for six more beside a web page that redraws itself in every frame: nothing was wrong, in memory or on
  screen. macOS's desktop is not tested. To undo it, delete that file and write `never` to `shmem_enabled`.
- **Headless.** `REIMS_VGPU_WINDOW=0` and `-display none`: no window, and QMP's screendump reads the display back
  from the library.
- **An idle Mac.** macOS asks its USB keyboard for a report every 24 ms even while no key moves. QEMU's keyboard sends
  it 41 times a second, and taking one in is some 26 exits to the emulated USB controller: about half of what an idle
  Mac in Recovery cost its host. agent-sim's keyboard reports a key's change and nothing else: the release's QEMU
  through the same library, a QEMU built from source through [a second
  patch](../patches/reims-qemu/0002-no-idle-reports-from-the-usb-keyboard.patch). Measured at Recovery's Terminal with
  nothing running in it, two windows of 20 s in each of six boots: 0.16 to 0.25 cores with QEMU's own reports, 0.10 to
  0.12 without them, and 0.26 once while the host the VM shares was busy. `AGENT_SIM_MAC_IDLE_REPORTS=on` when a Mac
  starts brings QEMU's own behaviour back.

## macOS on an AMD CPU

The guest sees `Skylake-Client-noTSX-IBRS` with `vendor=GenuineIntel` (`kvm=on,+invtsc,vmware-cpuid-freq=on`), as
reims-ctl uses: a model XNU knows, with no AVX-512, whose register state XNU saves at Intel's offsets only. On a host
with AVX-512 (the Boat VM's EPYC) agent-sim adds Reims's `x-avx512-xstate=on`, as reims-ctl does there. It also passes
on SHA-NI, which a Skylake lacks: with it Node's OpenSSL computes SHA-256 at 2.33 GiB/s on one thread instead of 0.80
and SHA-1 at 2.47 instead of 1.65 (medians of 6 and 12 rounds in Recovery on that VM); macOS's own `sha256sum` gains
nothing. QEMU drops features the host lacks (`check`): the Boat VM lacks `rdseed`, and macOS runs without it. OpenCore
(reims-util's image) presents an iMac20,1.

## Golden image and clones

Each install writes a new generation, `golden/<version>-<build>-<time>/` (the installed, provisioned disk, the OpenCore
image, OVMF's code and variables, `golden.json`), and points `golden/current` at it. `agent-sim mac create` gives
each Mac qcow2 overlays of the current generation's disk, OpenCore image and OVMF variables, so a new Mac costs well
under a megabyte and writes only what it changes, and records the generation in its `mac.json`. The overlays name
their base by its path, so a generation is never moved or rewritten: a newer install leaves older generations, and
the Macs standing on them, as they are. `agent-sim mac golden list` shows the generations and the Macs on each;
`golden delete NAME` refuses the current one and any a Mac still stands on.

An agent-sim that names a newer Reims vGPU needs `agent-sim mac build` once more. The golden image and its Macs stay as
they are, with the guest kexts of the Reims they were made with in their OpenCore image: Recovery boots with those on
the QEMU of 2026-12-22 as it does with its own (below). A new `agent-sim mac install` takes the new ones. What an
earlier build from source left in `src/reims-vgpu` in the Mac home (9 GB) is not used by the release and can be
deleted.

**Checkpoints (savevm/loadvm), measured.** QEMU refuses `savevm` on every Mac made the usual way because of the CPU's
invariant-TSC flag ("State blocked by non-migratable CPU device (invtsc flag)"). A Mac with Metal has none without that
flag either: the Reims of 2026-12-02 blocked them outright, and that of 2026-12-22 fails the save once macOS draws with
it ("rvg_graphics_device_snapshot_save failed", at Recovery's window), after which the Mac runs on. `agent-sim mac
create NAME --checkpoints` makes a Mac without both (SVGA, no `invtsc`): macOS boots and runs there, and checkpoints
work. Such a Mac has no Metal, so it is for build and test work over SSH, not for the Simulator.

## What was measured

On a Boat "large" VM: 8 vCPUs of an AMD EPYC (nested KVM, AVX2 and AVX-512, no `rdseed`), 16 GB, Ubuntu 24.04,
kernel 6.8, no `/dev/dri`, Mesa 25.2.8's lavapipe (LLVM 20), on 2026-12-02.

| What | Result |
|---|---|
| `agent-sim mac build`, which built from source then (packages, Rust nightly, Reims's library, QEMU, reims-ctl, reims-util) | 7 min 21 s; about 10 GB (sources 5.8 GB, build cache 2.2 GB, toolchain 1.1 GB, installs 0.9 GB) |
| `agent-sim mac doctor` | passes (one warning: no golden image yet) |
| macOS's recovery image and installer from Apple | 961 MB download, 2.7 GB raw installer image |
| QEMU start to Recovery's window (Reims on lavapipe) | 31 s |
| QEMU start to `recovery.sh` running (SVGA, OCR, Utilities, Terminal, typed command) | 70 s |
| `startosinstall` to Setup Assistant (download and install of macOS 26.7.3, 25G342) | 37 min |
| Second Recovery pass, the first-boot job, SSH | SSH 46 s after the restart into macOS |
| Golden image | 37 GB qcow2 (macOS, the Command Line Tools for Xcode 26.6) |
| `agent-sim mac create m1` | 36 ms; 596 KB on disk, 0.3 GB after its first boot to the desktop |
| Clone boot to SSH | 37 s on Reims, 38 s on SVGA, 25 s on SVGA without `invtsc` |
| Metal | macOS reports "AMD - llvmpipe (LLVM 20.1.2, 256 bits)", **Metal 3**, 1920x1080 |
| Frames on lavapipe | idle desktop: 21.9 screendumps/s; the aerial screen saver (video, decoded in software, composited with Metal): at least 9.3 distinct frames/s, measured as distinct screendumps (the dump rate, 14.4/s, bounds it); QEMU then uses 4.5 to 5.4 of the 8 cores |
| Memory | QEMU 9.9 GB resident for an 8 GB Mac on Reims |
| `savevm` / `loadvm` on a `--checkpoints` Mac (6 GB) | 12.7 s / 13.9 s, 5.5 GiB of state; a file written after the save was gone after the load |
| `savevm` on Reims, or with `invtsc` | refused by QEMU (above) |

**The Reims of 2026-12-22 against that of 2026-12-02**, both on one VM of that type on 2026-12-22 (Ubuntu 24.04's 7.0
kernel; Recovery on Reims with 4 CPUs and 8 GB, no macOS installed). Each row's runs are in the order they were made,
the columns taking turns. The host the VM shares was busy during the first two (steal time up to 0.24 cores) and quiet
from the third on.

| | 2026-12-02 | 2026-12-22 |
|---|---|---|
| Built from source, its packages installed | 9 min 5 s, 11.9 GB | 7 min 44 s, 12.6 GB |
| QEMU's start to Recovery's window, s | 40.0, 34.7, 23.1, 28.6, 22.6, 24.1 | 40.2, 51.2, 24.6, 24.6, 22.1, 23.6 |
| QEMU's CPU time until then, s | 92, 83, 46, 59, 47, 50 | 95, 129, 51, 52, 46, 47 |
| QEMU's CPU with the window at rest, cores | 0.36, 0.40, 0.18, 0.16, 0.16, 0.18 | 0.39, 0.20, 0.20, 0.17, 0.18, 0.18 |
| QEMU's resident memory there | 2.9 GB | 3.2 GB |

A Mac made with the Reims of 2026-12-02, whose OpenCore image has that one's guest kexts, on the QEMU of 2026-12-22:
38.8, 48.4 and 24.1 s to the window, in turn with the first three runs above, and 2.9 GB. The installer, the desktop and
the Simulator have not run on the Reims of 2026-12-22 yet.

**Reims's release against a build of it from source**, the same commit on the same VM and day, Recovery as above, the
two taking turns:

| | Built from source | The release |
|---|---|---|
| `mac build source` / `mac build`, the packages installed | 7 min 44 s, 12.6 GB | 10 s, 0.4 GB |
| The same on a clean Ubuntu 24.04 (a container) | not run | 15 s for the packages, 8 s for the release |
| QEMU's start to Recovery's window, s | 26.6, 29.1, 42.2 | 28.8, 27.1, 29.7 |
| QEMU's CPU time until then, s | 54, 61, 101 | 61, 58, 64 |
| QEMU's CPU with the window at rest, cores | 0.21, 0.28, 0.26 | 0.24, 0.18, 0.29 |
| QEMU's resident memory there | 3.2 GB | 3.2 to 3.3 GB |

**The unattended install, step by step** (`install.json`'s times). The first install was the development run, with
the install's code changed and resumed many times; the second, from nothing, found three more bugs (below) and was
resumed after each fix; the third ran from nothing to the golden image with no intervention at all:

| Step | Third run (no intervention) | Second run |
|---|---|---|
| Recovery's window | 42 s | 42 s |
| `recovery.sh` running | 59 s | 1 min 0 s |
| the installer running | 1 min 9 s | 1 min 10 s |
| macOS installed, Setup Assistant up | 36 min 42 s | 37 min 34 s |
| the second Recovery pass done | 37 min 41 s | 38 min 34 s |
| SSH (the first-boot job) | 38 min 25 s | 39 min 11 s |
| the desktop | 45 min 15 s | 1 h 51 min 38 s (about 70 minutes of it stopped for fixes) |
| provisioned, with the Command Line Tools from Apple | 51 min 43 s | 1 h 57 min 18 s |
| **golden image** | **54 min 45 s** | 2 h 0 min 19 s |

In the third run the desktop step answered the system's Terms (by text, then by place), typed the password at the
login window twice, restarted once after 3 minutes of blank screen, and found the desktop 6 min 10 s after SSH. No
user Setup Assistant screen appeared: the preference keys found on the first install were enough. The bugs the second
run found: "Agree" was read inside the licence's text and clicked there; the system's own Setup Assistant (as
`_mbsetupuser`) was not counted as Setup Assistant; and the login window, when automatic login did not take, had no
step.

### Known problems

- **Lavapipe under load.** During the first login (Setup Assistant, Spotlight, the aerial wallpaper's video, Metal's
  shader cache) QEMU took over 4.5 cores and Reims's screendumps came back black: the library answers a readback that
  waits more than 3 s with what the console last showed. That is why the install runs on SVGA. A desktop at rest reads
  back fine (21.9 dumps/s).
- **Setup Assistant's buttons.** Tesseract does not read Setup Assistant's light-grey buttons on its grey bar, even
  enlarged, thresholded or cropped; agent-sim clicks them by their place in the panel. A future macOS that moves them
  needs that table changed.
- **`sysadminctl` and FileVault.** The first-boot job's user has no secure token (sysadminctl logs error -14120), and
  Setup Assistant's FileVault screen then never finishes; agent-sim declines FileVault there, and provisioning turns it
  off if it is on.
- **The power button.** With a user logged in, macOS answers the power button with a dialog; `agent-sim mac down`
  shuts down over SSH first.

## Apple's licenses

agent-sim is a tool; what it installs, and where, is up to you.

- **No Apple software or keys in agent-sim.** macOS's recovery image and installer come from Apple's servers onto your
  machine, and Xcode is a `.xip` you download from Apple yourself. The key macOS asks the SMC for is not in agent-sim
  either: `agent-sim mac build` fetches reims-ctl, with the file of its source that holds the key, and agent-sim copies
  the key from there into `smc-key` in the Mac home (readable by you only) the first time a Mac starts;
  `AGENT_SIM_MAC_SMC_KEY` overrides it.
  CI runs [scripts/check-no-apple.sh](../scripts/check-no-apple.sh) on every change, which fails if the key, an Apple
  image or installer, or a VM disk is ever committed.
- **You accept Apple's licenses, once.** Installing macOS accepts its license (`startosinstall --agreetolicense`) and
  `mac xcode` accepts Xcode's (`xcodebuild -license accept`), so before either runs for the first time agent-sim shows
  Apple's terms and asks you to type `yes`, or to pass `--accept-apple-licenses`
  (`AGENT_SIM_MAC_ACCEPT_APPLE_LICENSES=1`) where nobody can type. The answer is kept in
  `apple-licenses-acknowledged` in the Mac home. An agent driving agent-sim should ask its user, not pass the flag
  for them.
- **Apple's terms.** Apple's macOS license allows macOS in a virtual machine only on Apple-branded hardware, and
  Xcode's allows it on Apple-branded computers; running them on other hardware is outside those terms. agent-sim also
  runs on Apple hardware: Linux on an Intel Mac, with KVM. Read the licenses at https://www.apple.com/legal/sla/ and
  make sure your use complies; that is your responsibility.
- **Don't share installed Macs.** A golden image or a Mac's disk is an installed copy of macOS (and Xcode, once added):
  keep it on your machines, and don't publish or sell it.

agent-sim is not affiliated with or endorsed by Apple; macOS, Xcode and Metal are Apple's trademarks. If you hold rights
in something in this repository and think it should not be here, open an issue and it will be looked at promptly.

## Credits and licenses

agent-sim runs these as separate programs; it links none of them.

| Project | What it does here | License |
|---|---|---|
| [macbox](https://github.com/0xdaniell/macbox) | the inspiration: macOS 26 with Xcode and the Simulator on Linux on Reims vGPU (no code used) | PolyForm Noncommercial 1.0.0 |
| [Reims vGPU](https://github.com/steelbrain/reims-vgpu) | the paravirtual Apple GPU, its QEMU device and guest kexts, and reims-ctl | GPL-2.0-or-later OR LGPL-3.0-or-later |
| [qemu-reims-vgpu](https://github.com/steelbrain/qemu-reims-vgpu) / [QEMU](https://www.qemu.org/) | the VM | GPL-2.0 |
| [metal2vulkan](https://github.com/steelbrain/metal2vulkan) | Metal on Vulkan, inside Reims's library | GPL-2.0-or-later OR LGPL-3.0-or-later |
| [reims-util](https://github.com/steelbrain/reims-util) | the OpenCore image, and macOS's recovery image from Apple | GPL-2.0-or-later OR LGPL-3.0-or-later |
| [OpenCore](https://github.com/acidanthera/OpenCorePkg) | boots macOS (in reims-util's image) | BSD-3-Clause |
| [EDK II / OVMF](https://github.com/tianocore/edk2) | the VM's UEFI firmware | BSD-2-Clause-Patent |
| [Mesa](https://www.mesa3d.org/) (lavapipe) | Vulkan on the CPU | MIT |
| [SDL3](https://github.com/libsdl-org/SDL) | built into Reims's library (its window, unused headless) | Zlib |
| [Tesseract](https://github.com/tesseract-ocr/tesseract) | reads the screen | Apache-2.0 |
| [mtools](https://www.gnu.org/software/mtools/), [dosfstools](https://github.com/dosfstools/dosfstools) | the seed volume | GPL-3.0-or-later |
| [OpenSSH](https://www.openssh.com/) | into the Mac | BSD |
| [agent-device](https://github.com/callstack/agent-device) | the Simulator's accessibility tree and touches, on the Mac | MIT |
| [cocoon-macos](https://github.com/cocoonstack/cocoon-macos) | showed the general shape of an unattended install (QMP input, OCR, Recovery's Terminal) | MIT |
