# A real Mac next to the phones

`agent-sim mac` runs a real macOS 26 (Tahoe) VM on the same x86-64 Linux host as the x86Sim phones, so an agent can
also use Xcode, `xcodebuild` and Apple's own iOS Simulator when it needs them. It needs no GPU: macOS draws with Metal
on a paravirtual Apple GPU, which runs on the host's Vulkan driver, and on a host without a GPU that is Mesa's
lavapipe on the CPU. A host with a GPU uses it automatically.

**Inspired by [macbox](https://github.com/0xdaniell/macbox)** by 0xdaniell, which showed that macOS 26 with Xcode
and the Simulator runs well on Linux on Reims vGPU. agent-sim's implementation is its own (none of macbox's code or
text is here; macbox's license is PolyForm Noncommercial) and goes further in three places: no GPU is needed, the
install has no human steps, and Macs are copy-on-write clones of one installed disk.

> **Status: early.** See [What was measured](#what-was-measured) for which parts ran end to end on a Boat "large" VM
> and which are built but not yet run (Xcode needs an Apple Account to download, which this project does not have).

## Quick start

On Ubuntu 24.04 with KVM (nested KVM on a cloud VM), 8 CPUs, 16 GB of memory and about 60 GB free:

```sh
agent-sim mac doctor        # what the host has and lacks
agent-sim mac build         # QEMU with Reims vGPU, reims-ctl, reims-util, tesseract (about 10 minutes)
agent-sim mac install       # macOS 26 from Apple's recovery image to a golden disk, no clicks
agent-sim mac create m1     # a Mac: a copy-on-write overlay of the golden disk
agent-sim mac -m m1 up      # boots it and waits for SSH
agent-sim mac -m m1 ssh sw_vers
```

## Commands

Every command takes `-m NAME` (or `$AGENT_SIM_MAC`; the default Mac is `mac`).

| Command | What it does |
|---|---|
| `doctor` | Checks the CPU (AVX2, SSE4.2), KVM, memory, disk, the Vulkan device (a GPU, or lavapipe), the kernel, `/dev/udmabuf`, the QEMU build, reims-ctl, tesseract, ssh, and whether a golden image exists |
| `build [deps\|reims]` | Runs [scripts/mac-host.sh](../scripts/mac-host.sh): the Ubuntu packages, then Reims vGPU, its QEMU, reims-ctl and reims-util from their own repositories, at a pinned commit |
| `install` | The unattended install below; `--resume` picks up an install that stopped; `--display svga` installs on QEMU's VMware SVGA instead of Reims |
| `create NAME` / `delete NAME` | A Mac from the golden image (overlays of the disk, the OpenCore image and OVMF's variables; its own SSH port and MAC address) |
| `up` / `down` / `status` | Start (and wait for SSH), shut down (macOS's own shutdown, then power off), list |
| `ssh [COMMAND]` | A shell, or a command, as the Mac's user |
| `screenshot -o F.png` | The screen, through QMP's screendump |
| `snapshot [--json]` | The text on screen (Tesseract OCR), one line each with a reference: `@e3 "Disk Utility" (869,517)` |
| `click @e3` / `click Terminal` / `click X Y` | A click on a reference, on text found on screen, or on a point (`--right`, `--double`) |
| `type TEXT` / `type -` | Keys for the text (a US layout; `-` reads stdin, so a password stays out of `ps`) |
| `key cmd+space ret` | Chords and keys |
| `scroll down 5`, `wait TEXT [--gone]` | The wheel, and waiting for text |
| `checkpoint save\|load\|list\|delete NAME` | QEMU's savevm/loadvm memory snapshots (see below: they work on SVGA, and Reims blocks them) |
| `provision` | Sets macOS up for agents (below); the install runs it |
| `xcode PATH.xip` | Installs Xcode from a `.xip` you downloaded, accepts its license, runs its first launch, downloads the iOS runtime |
| `sims pool [N] \| list \| down` | N simulators named `agent-sim 1..N` on the newest runtime, booted |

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
and touches, whose snapshot becomes agent-sim's own (`@e` references, the same text format and JSON). The MCP tools
take the same route next (`mcp.rs` calls the same functions per device). None of this has run yet: it needs Xcode.

## How the install works, with no clicks

1. **Make.** `reims-ctl create` downloads macOS's recovery image from Apple (through reims-util) and makes the VM's
   OpenCore image, which carries Reims vGPU's guest kexts, and OVMF. agent-sim takes those files into a Mac of its
   own: the disk on SATA (the installer finds no disk on NVMe), OVMF's variables as qcow2, and a 32 MB FAT volume
   named `AGENTSIM`, the seed, with three scripts, the user's name and password, and agent-sim's SSH public key.
2. **Recovery.** QEMU boots; agent-sim reads the screen with OCR every 10 s until Recovery's window shows (31 s on
   the Boat VM), clicks **Utilities**, then **Terminal**, and types one line: `bash /Volumes/AGENTSIM/recovery.sh`.
   That script erases the largest disk as APFS, leaves a LaunchDaemon and its script in the new volume's
   `/Library` (the installer keeps the volume as the system's Data volume), and runs Apple's `startosinstall
   --agreetolicense --nointeraction`. It logs to the seed, which agent-sim reads from the host with mtools.
3. **Install.** The installer downloads macOS from Apple and restarts the VM a few times. agent-sim keeps a screenshot
   a minute in the Mac's `install-screens/`, presses Return if OpenCore's menu waits, and waits for SSH.
4. **First boot.** The LaunchDaemon makes the user (`sysadminctl`, an administrator), installs the SSH key, turns on
   Remote Login, writes passwordless sudo, sets `METAL_ERROR_MODE=5` (without it macOS 26's icon service crashes on
   Reims vGPU), marks the system Setup Assistant done and the user's first-login screens seen, turns on automatic
   login, removes itself and the password, and restarts once.
5. **Desktop.** Over SSH, agent-sim waits for the user's Dock with no Setup Assistant process; any first-login screen
   left is clicked through by its button's text (Not Now, Set Up Later, Skip, Continue, Agree...).
6. **Provision** ([crates/agent-sim/src/mac/provision.sh](../crates/agent-sim/src/mac/provision.sh)): no sleep of any
   kind, no screen saver, Spotlight indexing off, automatic updates off, reduced transparency and motion,
   `DevToolsSecurity` on and the user in `_developer`, automatic login, and the Command Line Tools through
   `softwareupdate`.
7. **Golden.** macOS shuts down; its disk, OpenCore image and OVMF variables move to `golden/`, and the install's Mac
   becomes an overlay like any other.

Each step is recorded in `macs/NAME/install.json`, so `--resume` goes on from the last one.

## Reims vGPU without a GPU

Reims vGPU (steelbrain/reims-vgpu) is a paravirtual Apple GPU for QEMU: macOS's Metal calls become a command stream
that the host library runs on Vulkan through metal2vulkan. On a host without `/dev/dri`, Vulkan is Mesa's lavapipe
(llvmpipe), which metal2vulkan supports; Reims picks a real GPU over lavapipe whenever one is listed, so the same
command line uses a GPU where there is one.

- **Linux 7.2.** Reims (its QEMU device and reims-ctl) refuses kernels before 7.2: before 7.2 a udmabuf over large
  folios has a malformed scatter table, and an AMD GPU's import of it binds the wrong pages of the guest's memory
  (Reims issue 185). That is a GPU's DMA import. Lavapipe does not import the dma-buf into a device; it maps guest
  memory on the CPU. agent-sim patches Reims's QEMU at build time
  ([patches/reims-qemu](../patches/reims-qemu/0001-kernel-floor-off-for-cpu-vulkan.patch), GPL-2.0-or-later like
  QEMU) so the floor is skipped when `AGENT_SIM_MAC_KERNEL_FLOOR=off`, and sets that only when the host's Vulkan
  device is a CPU one and the kernel is older than 7.2. Measured: Recovery and the installer run on Ubuntu 24.04's
  6.8 kernel with lavapipe. With a GPU on an older kernel, `doctor` warns and the floor stays.
- **`/dev/udmabuf`.** Reims maps the guest's IOSurfaces in place through udmabuf; without it, it takes a mapping per
  4 KiB page (or copies). The Boat VM has it (`root:kvm`); `mac-host.sh` adds the user to its group, and an ACL
  for the running session.
- **Headless.** `REIMS_VGPU_WINDOW=0` and `-display none`: no window, and QMP's screendump reads the display back
  from the library.

## macOS on an AMD CPU

The guest sees `Skylake-Client-noTSX-IBRS` with `vendor=GenuineIntel` (`kvm=on,+invtsc,vmware-cpuid-freq=on`), as
reims-ctl uses: a model XNU knows, with no AVX-512, whose register state XNU saves at Intel's offsets only. On a host
with AVX-512 (the Boat VM's EPYC) agent-sim adds Reims's `x-avx512-xstate=on`, as reims-ctl does there. QEMU drops
features the host lacks (`check`): the Boat VM lacks `rdseed`, and macOS runs without it. OpenCore (reims-util's
image) presents an iMac20,1.

## Golden image and clones

`golden/disk.qcow2` is the installed, provisioned disk; `agent-sim mac create` gives each Mac qcow2 overlays of it,
of the OpenCore image and of OVMF's variables, so a new Mac costs a few megabytes and writes only what it changes.
Checkpoints (`savevm`) live inside each Mac's overlay.

## What was measured

On a Boat "large" VM: 8 vCPUs of an AMD EPYC (nested KVM, AVX2 and AVX-512), 16 GB, Ubuntu 24.04, kernel 6.8, no
`/dev/dri`, Mesa 25.2.8's lavapipe (LLVM 20).

MEASUREMENTS

## Disclaimer

agent-sim ships no Apple software: macOS's recovery image and installer come from Apple's servers onto your machine,
and Xcode is something you download from Apple yourself. Apple's macOS license allows macOS to run in a virtual
machine only on Apple hardware; running it on other hardware is outside those terms. It is your responsibility to
check that your use complies with Apple's licenses. agent-sim is not affiliated with Apple; macOS, Xcode and Metal
are Apple's trademarks.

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
