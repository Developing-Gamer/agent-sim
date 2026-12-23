# agent-sim

**iOS simulators for AI agents, on ordinary Linux machines.** No Mac, no GPU.

<p align="center"><img src="docs/images/dino.gif" width="540" alt="The dino game in Safari on an iOS simulator running on a Linux VM, played by a script that reads the screen and taps"></p>

<p align="center">Safari on Apple's iOS runtime, on a Linux VM, recorded at 60 fps (the GIF is 15).
<a href="https://github.com/Developing-Gamer/agent-sim/releases/download/v0.1.0/dino.mp4">Full clip</a> ·
<a href="https://github.com/Developing-Gamer/agent-sim/releases/download/v0.1.0/agent-sim-demo.mp4">An agent driving
Settings and Safari</a></p>

> **agent-sim is built on [x86Sim](https://github.com/x86sim/x86sim) by [designgears](https://github.com/designgears).**
> x86Sim is what runs Apple's iOS simulator on Linux, and it has done that since its first release. agent-sim is the
> agent layer on top of it. If agent-sim is useful to you, [star x86Sim](https://github.com/x86sim/x86sim) too.

agent-sim takes the iOS simulator that x86Sim runs on an x86-64 Linux VM and gives agents what they need to test iOS
apps: install an `.ipa`, read the screen as text, tap, type, scroll, and watch it live in a browser. One command line
for scripts and CI, and an MCP server for Claude Code, Cursor, Codex and other agents.

```
$ agent-sim launch com.apple.Preferences && agent-sim snapshot
app com.apple.Preferences
@e1 button "Apple Account, Sign in to access your iCloud data, the App Store, Apple services, and more." (201,213)
@e2 button "General" id="com.apple.settings.general" (201,320)
@e3 button "Accessibility" id="com.apple.settings.accessibility" (201,372)
...
$ agent-sim tap @e2
tapped @e2 button "General"
```

> **Status: early.** It works end to end; expect rough edges, and see [what does not work yet](docs/KNOWN_ISSUES.md).

## Quick start

On an x86-64 Linux machine with Ubuntu 24.04 (8+ CPUs, 16 GB of memory, 40 GB of free disk):

```sh
curl -fsSL https://raw.githubusercontent.com/Developing-Gamer/agent-sim/main/install.sh | bash
agent-sim setup      # once, 4 to 10 minutes: x86Sim, Apple's iOS runtime (8 GB, from Apple), a first phone
agent-sim up         # boot it: 12-30 s, depending on the CPU
agent-sim snapshot
```

To update, run the first three commands again: setup brings the new version's fixes to x86Sim and keeps your phones.

From a checkout instead: `cargo build --release`, then `scripts/setup-vm.sh` and `target/release/agent-sim`. Install
`nasm` first: without it the browser stream's encoder is built without its assembly and takes twice the time.

`agent-sim setup --fidelity high --device hifi` adds a phone that looks exactly like Apple's simulator (3x, every
blur and animation) for screenshots; the default draws at 2x with reduced effects and scrolls twice as fast.
`--fidelity compact` draws at 1x for pools of many phones that animate at once (six at 27 fps on one 8-vCPU VM).

## Use it from an agent

As an MCP server:

```sh
claude mcp add agent-sim -- agent-sim mcp          # Claude Code
```

```json
{ "mcpServers": { "agent-sim": { "command": "agent-sim", "args": ["mcp"] } } }
```

An agent on another machine (your laptop) runs the same server over SSH; MCP's stdio passes through unchanged:

```sh
claude mcp add agent-sim -- ssh my-linux-vm agent-sim mcp
```

The tools are `snapshot`, `tap`, `type`, `key`, `scroll`, `swipe`, `press`, `launch`, `terminate`, `install`,
`uninstall`, `apps`, `open_url`, `wait`, `wait_for`, `screenshot`, `boot` and `batch`, which runs several steps in one
call and answers with one snapshot at the end. Actions answer with the screen that follows
once it stops moving (read from the frames, not a fixed sleep), so an agent sees the result of each step without
asking again. A step that changed nothing says so in one line, and one after which the same elements are there lists
only those that changed (a field that was typed into, a switch). With `agent-sim mcp --diff` they answer with what
changed wherever that is shorter than all of it, which takes fewer tokens. `screenshot` is a JPEG at one pixel per screen
point, so a point in the image is a point `tap` takes. For agents that work in a shell,
[skills/agent-sim/SKILL.md](skills/agent-sim/SKILL.md) teaches the command line.

Scripts and agents written for [agent-device](https://github.com/callstack/agent-device) drive these phones too:
`agent-sim serve-rpc` answers its remote protocol ([docs/AGENT_DEVICE.md](docs/AGENT_DEVICE.md)).

## The command line

```sh
agent-sim install MyApp.ipa        # a device build is converted for the simulator; a simulator .app works too
agent-sim install https://expo.dev/artifacts/eas/<id>.tar.gz   # or an archive (.tar.gz, .zip) holding an .app, by path or URL
agent-sim launch com.example.myapp
agent-sim snapshot                 # the screen as text, one element per line (--json for frames, ids, states)
agent-sim snapshot --diff          # only what changed since the last one: an element keeps its @e4 from one to the next
agent-sim tap @e4                  # an element from the last snapshot; or: tap "Sign in"; or: tap 201 320
agent-sim type "hello@example.com"
agent-sim type "hello@example.com" --into "Email" --replace   # straight into a field, no tap or key presses
agent-sim key return               # one key by name or character; --down / --up hold it (cmd, shift)
agent-sim scroll down
agent-sim wait "Welcome" --timeout 20
agent-sim screenshot -o screen.png  # or -o screen.jpg --scale 1 (one pixel per point), --region X,Y,W,H
agent-sim wait                     # no text: until the screen stops moving
agent-sim press home               # --ms 800 holds it
agent-sim open https://example.com
agent-sim serve-rpc                # answer agent-device clients on 127.0.0.1:7980 (docs/AGENT_DEVICE.md)
```

A command is back once the phone has its input. The next one that reads or touches the screen first waits until what
that input set off is over, so `agent-sim tap "Sign in" && agent-sim snapshot` shows the screen the tap led to.
Coordinates (`tap 201 320`, `swipe`, `pinch`) go out at once.

`snapshot` reads the accessibility tree of the app in front, the web pages it shows, and SpringBoard, so system
alerts, the home screen and the status bar are in it too. While a sheet or an alert is up, only it is listed (what is
behind it cannot be tapped), and each element's point is where a tap activates it: a row with a switch is tapped on
its switch. Controls covered by an opaque view in front of them are left out too (`snapshot --no-occlusion`, or
`AGENT_SIM_NO_OCCLUSION=1`, lists them). Out-of-process pickers (the photo picker) are read as
`app <bundle> (modal PhotosPicker)`, and a locked phone reads `lock screen`. Every command takes `--device NAME`; `agent-sim --help`
lists them all; `agent-sim doctor` says what is missing when a setup or a boot fails.

The simulator controls Apple's `simctl` has are here too: `appearance dark`, `status-bar --time 9:41`, `clipboard [TEXT]`,
`rotate right`, `orientation landscapeLeft`, `pinch`, `record -o video.mp4`, `erase`, `logs`, plus x86Sim's `location`, `push`, `privacy` and `addmedia`.
`files push Scores/ --to Library`, `files ls` and `files rm` put documents in the Files app's On My iPhone for apps
to open.
[docs/PARITY.md](docs/PARITY.md) compares every feature with Apple's Simulator on a Mac.

React Native and Expo apps, development builds with Metro included: [docs/REACT_NATIVE.md](docs/REACT_NATIVE.md).

Device builds run when they are not encrypted. App Store downloads are (FairPlay), so use an Ad Hoc, Development or
Enterprise export, or build for the simulator.

## Watch it in a browser

```sh
agent-sim serve --listen 0.0.0.0:7979
```

It prints a URL with an access token. The page streams the screen as H.264 over a WebSocket (decoded with
WebCodecs, so a recent Chrome, Edge or Safari) and sends touches, keys, scrolling and the Home and Lock buttons
back. Touches that start at a screen edge are system gestures: a swipe up from the bottom goes home. Keep the token
private.

## A phone nobody uses

An agent edits and builds for minutes and looks at the phone for seconds. In between, the phone gives the machine back:
once nobody has used it for a minute, its processes are paused and use no CPU, and the next command wakes it in a few
milliseconds. A command at work, a touch, a viewer in the browser, a recording, a test run or a test driver that talks
to an app keeps it awake, and so does an app that computes, loads something or plays audio. What arrives for the phone
wakes it too: a connection, a push, a module Metro sends after an edit.

Clocks go on meanwhile, as on a locked phone: a timer that ran out fires when the phone wakes, and the first screenshot
waits until what that changed is drawn (a second at most). To wait for something the app does by itself, use
`agent-sim wait "text" --timeout 120` rather than `sleep`: it keeps the phone awake. `AGENT_SIM_PAUSE_AFTER=300
agent-sim up` waits five minutes instead of one, `0` never pauses the phone.

Five minutes into a pause the phone gives most of its memory back too: what its programs wrote moves to compressed swap
in RAM (zram, which setup makes), where it takes about a fifth of the room. Then the phone wakes for a moment, so that
what the next command needs first is back in its place; the first app opened after that takes up to a second longer.
(On Linux 6.16 or later. `AGENT_SIM_HOST_MEMORY=0 agent-sim up` leaves the memory alone.)

An app that never stops drawing or computing, a game for instance, keeps its phone awake. Once nobody has used such a
phone for 15 s it gets a tenth of the CPU share of a build beside it, and the next command gives it its full share back.

## Many phones

```sh
agent-sim pool up 3                # prepare and boot pool1..pool3
phone=$(agent-sim pool take --wait 600 --pid $$)   # a booted phone nobody else holds, in turn; held while this shell runs
agent-sim --device "$phone" snapshot
agent-sim pool release "$phone"    # put back as it was made, in the background, for the next taker
```

`take --wait` queues takers first come, first served. A hold ends by itself when the `--pid` process exits or a `--lease
SECS` runs out (`pool renew NAME` extends it), so an agent that crashes does not keep its phone. A released phone is put
back as it was first made from the pool's base phone (what the last holder installed or changed is gone; `release
--keep` only restarts it): each phone is kept as it is after its first boot, and a release copies back only the files
the last run changed and restarts it, so the phone is free again in about 20 s. A phone nobody holds is paused at
once, and wakes in milliseconds when taken or when a command names it (`AGENT_SIM_POOL_PAUSE=0` keeps the pool's phones
running, held or not).

Phones share memory through the kernel's KSM: three take 6.8 GB together instead of 8.7 GB. `pool up` turns KSM on
with sudo (it asks on a terminal; without one it needs a cached sudo, or skips KSM and says so; `AGENT_SIM_KSM=0`
leaves it off). On a cloud provider with VM memory snapshots, a booted phone can be saved and brought back running in
about 20 seconds ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)).

## In CI

A UI suite split across several phones on one Linux machine, with a screenshot, a video and the screen's text for
every failed test:

```sh
agent-sim pool up 3
agent-sim test --xctestrun build/App.xctestrun --shards 3 --retry-failed 1 --artifacts out/ --junit out/junit.xml
```

Each shard runs on its own phone at once; a phone that dies or hangs is replaced and its shard run again; a test that
passes on a retry is reported flaky; the JUnit file covers every shard; `out/index.html` shows each failure's
screenshot and video. `agent-sim env` sets appearance, language, time zone, status bar and permissions in one go,
`agent-sim snapshot-phone save|restore` brings a phone back to a saved state, and `agent-sim screenshot --compare
baseline.png` fails on a visual change. For GitHub Actions:

```yaml
- uses: Developing-Gamer/agent-sim@main
  with: { phones: 3 }
- run: agent-sim test --xctestrun build/App.xctestrun --shards 3 --artifacts agent-sim-artifacts
- uses: Developing-Gamer/agent-sim/cleanup@main
  if: always()
```

[docs/CI.md](docs/CI.md) has the machine it needs, GitHub Actions, GitLab CI and CircleCI setups, and what has and
has not been run end to end.

## What it can and cannot tell you

Pick the checks you need before putting agent-sim in CI:

| Check | agent-sim today |
|---|---|
| Agent-driven or scripted UI checks (launch, tap, type, read the screen, record) | yes |
| XCTest and XCUITest suites | `agent-sim test` runs Xcode-built bundles (`--xctestrun`, `--ui-test-runner` with `--app`) through x86Sim, sharded over pooled phones with `--shards`; needs XCTest's frameworks from Xcode on the machine; hosted unit tests, logic tests and UI tests [checked against Apple's simulator](docs/CI.md#what-has-been-checked) |
| Visual regressions | `agent-sim screenshot --compare baseline.png` (pixel diff, tolerance, masks) |
| Real-device behavior (camera, push delivery, signing, FairPlay/DRM, device performance) | no: use a real device |

[docs/PARITY.md](docs/PARITY.md) compares every feature with Apple's Simulator on a Mac.

## A real Mac, when you need one

`agent-sim mac` runs a real macOS 26 VM on the same Linux host, for Xcode, `xcodebuild` and Apple's own iOS
Simulator next to the x86Sim phones. No GPU is needed (Reims vGPU's paravirtual Apple GPU runs Metal on Mesa's
lavapipe, or on a GPU when there is one), the install from Apple's recovery image has no human steps, and each Mac
is a copy-on-write clone of one installed disk. Inspired by [macbox](https://github.com/0xdaniell/macbox); see
[docs/MAC.md](docs/MAC.md) for how it works, what was measured, every dependency's license, and Apple's licensing
terms (macOS's license limits it to Apple hardware; agent-sim ships no Apple software or keys, and asks you to
confirm Apple's licenses once).

```sh
agent-sim mac build && agent-sim mac install    # once: the host's tools, then macOS to a golden disk
agent-sim mac create m1 && agent-sim mac -m m1 up
agent-sim mac -m m1 ssh sw_vers
```

## How it works

[x86Sim](https://github.com/x86sim/x86sim) runs Apple's arm64 simulator runtime on x86-64 Linux: Darling provides
the macOS kernel interfaces, dynarmic translates the ARM code, and Mesa's CPU Vulkan driver draws Metal through
metal2vulkan. agent-sim builds the agent-facing product on top of it:

- **A phone set up for speed:** a pre-translated runtime, the services apps need and none they do not, the screen
  drawn at 2x, and reduced transparency and motion. Scrolling runs at about 55 fps on a Zen 5 VM, and a touch
  reaches the screen in about 14 ms ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- **Fixes in x86Sim** ([patches/x86sim](patches/x86sim)): a server crash that stopped phones when many ran at
  once, and the ARM translator of x86Sim 0.18 with fixes from 0.19 on the pinned 0.8.1 release: faster, and with
  fixes for apps that inspect the dynamic linker or themselves.
- **Hooks in the phone** ([hooks](hooks)): an accessibility reader for `snapshot`, and stale permission prompts
  dismissed as on a device.
- **The agent interface:** the CLI, the MCP server, `.ipa` conversion, the phone pool and the browser stream.

## Documentation

- [docs/MAC.md](docs/MAC.md): a real macOS VM for Xcode and Apple's Simulator, inspired by macbox
- [docs/CI.md](docs/CI.md): sharded test runs, failure artifacts, the GitHub Action, GitLab CI and CircleCI
- [docs/AGENT_DEVICE.md](docs/AGENT_DEVICE.md): agent-device clients on agent-sim's phones, what is served and what is not
- [docs/PARITY.md](docs/PARITY.md): feature by feature against Apple's Simulator on a Mac
- [docs/BENCHMARKS.md](docs/BENCHMARKS.md): speed, memory, several phones, snapshots
- [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md): what does not work yet and why
- [docs/ROADMAP.md](docs/ROADMAP.md): what comes next
- [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md)

## Credits

agent-sim builds on [x86Sim](https://github.com/x86sim/x86sim), which runs Apple's simulator runtimes on Linux
through [Darling](https://github.com/darlinghq/darling), [dynarmic](https://github.com/azahar-emu/dynarmic) and
[metal2vulkan](https://github.com/steelbrain/metal2vulkan). Fixes agent-sim needs in x86Sim itself live in
[patches/x86sim](patches/x86sim), each dropped once an x86Sim release no longer needs it.

Apple's runtimes are downloaded from Apple onto your own machine and are never part of this repository.

agent-sim is an independent project. It is not affiliated with, endorsed by or sponsored by Apple, and iOS, Safari and
Xcode are trademarks of Apple Inc. Apple's simulator runtimes come with Apple's own license terms; check that your use
complies with them.

`agent-sim mac` is inspired by [macbox](https://github.com/0xdaniell/macbox) by 0xdaniell and runs
[Reims vGPU](https://github.com/steelbrain/reims-vgpu), its QEMU, [reims-util](https://github.com/steelbrain/reims-util)
and [metal2vulkan](https://github.com/steelbrain/metal2vulkan) as separate programs (GPL-2.0-or-later OR
LGPL-3.0-or-later), with [Tesseract](https://github.com/tesseract-ocr/tesseract) for OCR; docs/MAC.md lists them all.

## License

[Apache-2.0](LICENSE), except the patches in `patches/x86sim`, which follow x86Sim's GPL-3.0-or-later, and what is in
`patches/reims-qemu`, which follows QEMU's GPL-2.0-or-later.
