# Changelog

## 0.3.1

- `snapshot` lists a share sheet (`UIActivityViewController`), which runs in another process (SharingUIService) and
  listed nothing: its controls are read from that process and placed where the sheet is (`app X (modal
  SharingUIService)`); `tap Copy` works in it. A popover is listed (only the modal view behind it was), and the App
  Switcher is named `app switcher` instead of `home screen` or the app under it. From PR #33 by Nyasha D. Chiroro.
- `snapshot` leaves out controls covered by an opaque view in front of them (an overlay that is not a modal sheet),
  which it listed as if they could be tapped; `snapshot --no-occlusion`, MCP `no_occlusion: true` or
  `AGENT_SIM_NO_OCCLUSION=1` lists them. From PR #38 by Nyasha D. Chiroro.
- Taps on a sheet from another process land: `snapshot` placed Save to Files (and other out-of-process sheets) as if
  it filled the screen from the top, 71 points above where it is, so `tap Cancel` missed; it is now placed where the
  app shows it. An app built for an older iOS (laid out on a 393 x 852 phone, zoomed up to a 402 x 874 screen) is read
  in screen points: its points were 2-3% short, enough to miss a row near the bottom of the screen (and `type --into`
  filled the field below the one named).
- A first boot on a slower host is no longer restarted halfway: x86Sim's boot watchdog restarted a phone with no frame
  180 s into its boot, which a first boot without a GPU (about 500 s) always hit. It is off for agent-sim's phones
  (`A64_BOOTWATCH=1` turns it back on); `wait` has a stall check of its own. From PR #60 by blkb12.

## 0.3.0

- A phone whose SpringBoard exited and was not started again (launchd_sim missed its exit once, as SpringBoard
  restarted for a new language, and left it a zombie) is restarted by its watchdog after a minute, instead of having
  no home screen until `agent-sim up`; commands meanwhile say the watchdog is restarting it.
- Pool: `take --wait SECS` waits its turn for a phone (first come, first served); `--pid PID` and `--lease SECS` (with
  `renew`) end a hold when its holder exits or stops renewing, so a crashed agent does not keep its phone. `release`
  puts the phone back as it was made from the pool's base phone, a clean phone for the next taker in about 20 s: each
  phone is kept as it is after its first boot (`pool-clean` in x86Sim's data folder, 1.2 GB a phone;
  `AGENT_SIM_POOL_KEEP_CLEAN=0` keeps none), so a release copies back only the files the last run changed (rsync, 1-2 s)
  and boots it as a restart, where a new copy of the base phone took 15 s and its first boot a minute. `--keep` only
  restarts it. A phone nobody holds is paused with the kernel's cgroup freezer (no CPU, against about a tenth of a core
  idle) and wakes in milliseconds when taken or named by any command; `phone.sh freeze|thaw` do it for any phone.
- x86Sim fixes (`patches/x86sim`, built by setup): x86Sim 0.13.1's translator on 0.8.1 (faster translated code, a
  thread dying while suspended no longer hangs, more instructions), 14 of x86Sim's later darlingserver fixes (a call
  or thread that throws ends its process instead of the whole phone, kqueue races, a dying thread's suspend), and a
  boot race in x86Sim's boot script. Run `agent-sim setup` again to build them; the pre-translated image is rebuilt
  for the new translator.
- `press unlock` (CLI and MCP) wakes and opens a locked phone: Home, then a swipe up from the bottom edge (0.5-0.6 s);
  on an unlocked phone it says so.
- `env --language` on a running phone waits for SpringBoard to restart for the new language (about 15 s on the test
  VM) instead of returning while it is about to: a launch or tap sent in those seconds was lost. A language the phone
  already has does not wait.
- `install` takes 2 to 3 s instead of 20 to 64 s, and `uninstall` half a second instead of 14 to 16 s (a one-screen
  app on the test VM): x86Sim's ahead-of-time translation of the app into the shared image is skipped, as agent-sim
  runs installed apps on their own code caches, without that image. With `AGENT_SIM_JIT_LIVE=0` (apps on the image)
  x86Sim translates as before.
- MCP actions answer once the screen stops moving, read from the phone's frames, instead of after a fixed 900 ms
  (2.4-3.9 s after `launch` and `open_url`). A screen that has not moved after a second (1.2 s after a button) is taken
  as unchanged; one that moved is read 250 ms after it stopped; one that never stops (a video, a game) is read at 3 s,
  saying so. A blinking cursor, the clock or a spinner do not count as moving. Snapshots are no longer taken in the
  middle of a page sliding in, and a step that changed nothing is answered in one line. `agent-sim wait` with no text
  waits for the screen to stop moving.
- MCP `screenshot` is a JPEG at one pixel per screen point (34 KB instead of a 165 KB PNG for a phone screen), so a
  point in the image is a point `tap` takes; `format`, `scale`, `region` and `quality` change it. The CLI takes
  `--scale`, `--region` and a `.jpg` output. The JPEG encoder is agent-sim's own (no new dependency).
- `snapshot` lists only the sheet or alert in front (`accessibilityViewIsModal`, as VoiceOver reads it): what is
  behind it cannot be tapped. Each element's point is where a tap activates it: a row holding a switch (Settings,
  SwiftUI `Toggle`) is tapped on its switch, which toggles it, where its middle is its label, which does not; other
  elements use the activation point the app gives (Apple's `accessibilityActivationPoint`), else their middle.
- A tap is never sent as a system edge gesture, even on an element at the screen's edge.
- `type --into FIELD` (MCP `type` with `into`) puts text straight into a field through the app's own text input
  (`insertText:` on the field under that point), so it does not wait on the keyboard and takes any language; `--replace`
  replaces what the field holds. A field named by text is preferred over a button of the same name. A web page's field
  is tapped and typed into, and anything that is not a field is an error instead of a tap somewhere else.
- `agent-sim key NAME` and MCP `key` press one key by name (`return`, `tab`, `escape`, an arrow, `cmd`) or character,
  or hold it down and let it go; `press --ms` holds a button (MCP `press` with `ms`).
- MCP `wait` waits for the screen to stop moving (up to `seconds`), and MCP `batch` runs several steps in one call,
  checking every step before the first runs and answering with one snapshot at the end (a launch, a URL and a wait:
  one call instead of three).

## 0.2.1

- Phones start on a resumed Boat VM. While Boat fetches a resumed VM's files (8 to 12 minutes) the home is on FUSE, where
  Darling's overlay cannot be mounted: no phone booted, setup's pre-translation failed ("Failed to bind socket"), and
  the pre-translation kept failing afterwards, because the fallback was recorded in its prefix. `up` and `setup` now
  wait for the files (`AGENT_SIM_RESTORE_WAIT`) and make such a prefix anew. `up` says when the pre-translated image
  is missing, as it is after a resume; `agent-sim setup` builds it again.

## 0.2.0

- Three fixes x86Sim made after 0.8.1, built into the translator and server by `patch-x86sim.sh` (patches/x86sim
  0005-0007): an app asking `task_info(TASK_DYLD_INFO)` no longer crashes, freeing received Mach data no longer reads
  `/proc/self/maps`, and a bad kqueue message no longer ends the phone's server. Setup now also builds the translator
  (5-10 minutes and about 2 GB more) and pre-translates the runtime with it. agent-sim stays on x86Sim 0.8.1: from
  0.9.0 a phone has no touch input without Apple's files from the user's own Xcode.xip.

- `agent-sim mac` carries no Apple key: the key macOS asks QEMU's SMC for is copied from the reims-ctl source that
  `mac build` fetches into `smc-key` in the Mac home the first time a Mac starts (`AGENT_SIM_MAC_SMC_KEY` overrides
  it), and `mac doctor` checks it. Macs and golden images made before keep working with no step. `mac install` and
  `mac xcode` show Apple's licensing terms and ask once for a confirmation (`--accept-apple-licenses` or
  `AGENT_SIM_MAC_ACCEPT_APPLE_LICENSES=1` where nobody can type). CI runs `scripts/check-no-apple.sh`, which fails if
  the key, an Apple image or installer, or a VM disk is committed. docs/MAC.md has a new "Apple's licenses" section.

- `agent-sim mac`: a real macOS 26 VM next to the phones, for Xcode and Apple's iOS Simulator (docs/MAC.md; inspired
  by macbox). `mac build` builds QEMU with Reims vGPU's paravirtual Apple GPU, reims-ctl and reims-util from their own
  repositories (scripts/mac-host.sh); `mac doctor` checks the host. No GPU is needed: Reims runs on Mesa's lavapipe,
  and on Linux before 7.2 agent-sim lets Reims's device start when the Vulkan device is a CPU one
  (patches/reims-qemu). `mac install` goes from Apple's recovery image to a provisioned golden disk with no clicks
  (OCR of QMP screendumps, Recovery's Terminal, `startosinstall`, a second Recovery pass for a first-boot LaunchDaemon
  that makes the user and turns SSH on, Setup Assistant answered by its keys and clicked through): 54 min 45 s on a
  Boat large VM. `mac create` makes Macs as copy-on-write overlays of it (36 ms, under 1 MB; 37 s to SSH, Metal 3 on
  lavapipe); `--checkpoints` makes ones that savevm/loadvm work on. Each install is a new golden generation that
  never moves (`mac golden list|delete`), so Macs made from an older one keep working. `up`, `down`, `status`, `ssh`,
  `screenshot`, `snapshot` (OCR with `@e` references), `click`, `type`, `key`, `scroll`, `wait`, `checkpoint`
  (savevm/loadvm), `provision`, `xcode PATH.xip` and `sims pool`. Phone commands with `-d mac:MAC/SIMULATOR` go to
  Apple's Simulator in a Mac (simctl, xcodebuild and agent-device over SSH; built, not yet run: it needs Xcode).

- Eight and ten phones on one VM no longer lose a phone: in most such sessions one phone stopped all at once (no new
  frame, its touch socket refusing connections, every process including backboardd ending in `native abort()` with
  no frames printed). The cause was Darling's server (darlingserver) crashing: when a thread waiting in a Mach call with
  a continuation got a signal (a `thread_suspend`) and the interrupted continuation blocked again, the server freed the
  microthread stack the interrupt was still being handled on, another thread took it, and the return to the handler
  ran on its frames. `patches/x86sim/0004-darlingserver-keep-the-interrupt-handlers-stack.patch` keeps that stack
  until the handler is back on it. `scripts/patch-x86sim.sh` now also builds darlingserver from x86Sim's Darling (only
  that target) and installs it next to the translator, keeping each original as `<name>.orig`. Numbers in
  docs/BENCHMARKS.md ("Eight phones and more").
- A watchdog beside every phone (`phone.sh watch`, unit `agent-sim-watch-<phone>`, started and stopped with the phone;
  `AGENT_SIM_WATCH=0` turns it off) brings a phone back when its touch socket stops being served after the boot: a
  backboardd that hangs is ended so launchd_sim starts a new one (then `launchctl kickstart`, then a restart of the
  phone), and a phone whose Darling server exited is restarted (about 45 s). Touch and key commands wait for it instead
  of failing (up to 3 minutes; they also wait the 15 s the watchdog takes to notice), and `agent-sim status` and
  `doctor` show a phone it is bringing back as recovering, and a touch socket that does not answer.
- `setup-vm.sh` repairs a pre-translated image that x86Sim's builders left mostly out: on a fresh machine all builders
  but the first could fail to reach the container's shellspawn, and 928 of 1725 chunks stayed "failed" while the
  image counted as current (`update --force` does not retry them). With more than 300 failed, setup builds them again
  one builder at a time (about 3 minutes); a setup run with phones running only says so.
- Many phones on one VM (docs/BENCHMARKS.md, "Eight phones and more", with a CPU profile of eight phones playing a
  game): `setup-vm.sh` adds compressed swap in RAM (zram, half of RAM, zstd) and lets phones use it where the cloud
  image forbids swap to user services (Boat sets `user.slice` `memory.swap.max=0` at every boot; `phone.sh` lifts it
  again when zram is on). Without it, eight phones on 16 GB lost one to the kernel's OOM killer with 10 GB of swap free;
  with it, 8, 10 and 12 phones ran without one. `AGENT_SIM_HOST_MEMORY=0` leaves the machine as it is.
- `pool.sh up` slows KSM's scan to 100 pages (`AGENT_SIM_KSM_IDLE_SCAN`) two minutes after the last boot: the fast scan
  cost 0.15 to 0.3 of a core with eight phones (now 0.02 to 0.05).

- `agent-sim test --shards N` splits a test run over N phones from the pool at once: the tests are listed once
  (`x86sim test --enumerate-tests`), dealt out by class (or by test target with `--shard-by bundle`) so each phone
  gets about as many, and the results merged into one JUnit file (`--junit`) and a per-shard summary with timings.
  `--devices a,b` names the phones instead. Exit status 0 when every test passed, 1 when one failed or a shard could
  not run, 2 when nothing ran.
- `--retry-failed N` runs failed tests again on the same phone; one that then passes is reported flaky (a
  `flakyFailure` per failed attempt in the JUnit file) and does not fail the run.
- A phone that goes down or stops answering while it tests (or a shard past `--shard-timeout`) is no longer reported
  as failed tests: the phone is replaced from the pool, or restarted when none is free, and its shard runs again once.
- `--artifacts DIR` writes, for each failed test, the screenshot, the 12 seconds of screen before the failure (kept in
  memory while the tests run, 3 frames a second at half size), the UI snapshot, the app's logs and crash report and
  the phone's state, at the moment the failure line comes out, plus index.html and summary.md (also written to
  `$GITHUB_STEP_SUMMARY`). `--artifacts-all` does it for every test. `agent-sim artifacts collect DIR` does the same
  for a phone at any time.
- `agent-sim env` sets appearance, language and region, time zone, text size, status bar, location, permissions and
  the keychain in one command (`--restart` reboots the phone for a new time zone). The phone's clock cannot be set:
  it reads the machine's time and x86Sim has no override.
- `agent-sim snapshot-phone save|restore|list|delete` saves a phone (apps, data, settings) as a copy made with x86Sim's
  `clone` while it is off (about 15 s) and makes a phone that copy again; `agent-sim up --snapshot NAME` and
  `agent-sim test --snapshot NAME` start from one.
- `agent-sim screenshot --compare BASELINE.png` compares the screen with a baseline and exits 1 when more than
  `--tolerance` percent of the pixels differ (`--threshold` per channel, `--mask` for regions to leave out, `--diff`
  for an image of what changed, `--update` to write a missing baseline).
- A GitHub Action (`uses: Developing-Gamer/agent-sim@main`) installs agent-sim, caches the iOS runtime, x86Sim and the
  prepared phone, and boots N phones; `Developing-Gamer/agent-sim/cleanup` collects the phones' screens, uploads the
  artifacts and stops them. `scripts/ci-action.sh` is the same steps for GitLab CI, CircleCI and other systems
  (docs/CI.md). A workflow checks the action with actionlint, a metadata check and shellcheck.
- New setups use x86Sim 0.8.1 (from 0.7.3). Its own translator already has what `patches/x86sim` fixed (web workers
  work unpatched), so setup now uses it as it is. x86Sim 0.8 gives freed guest memory back to the machine, and it
  copies a frame into the ring only for a reader that asks.
- agent-sim asks x86Sim for frames when it reads the ring (`want_ns`, ring version 3 and up): screenshots, `record`,
  `snapshot`'s settling and `serve` would see a screen up to a second old, and a recording one frame a second,
  from a phone on 0.8 without it.
- `agent-sim setup --fidelity compact` makes a phone that draws the iPhone 17 Pro's 402x874 points at 1x, a quarter of
  fast's pixels: six of them playing a game at once ran at 27 frames per second each on one 8-vCPU VM, against 17 at 2x
  (docs/BENCHMARKS.md). `AGENT_SIM_SERVICES=min` starts only sleepd on top of x86Sim's slim list (Safari and Settings
  open; Photos and Wallet do not).
- `scripts/pool.sh up N` makes the phones as copies of one prepared phone (`x86sim clone`, about 15 s each) instead
  of running setup for each; `AGENT_SIM_POOL_CLONE=0` brings the old way back.
- Phones start with their open-files limit raised to the hard one: since x86Sim 0.8 every thread of a phone process
  keeps a dup'ed socket at fd 1001 or above, a user unit starts at 1024, and the 24th thread of `launchd_sim` died
  ("Failed to create socket", SIGABRT), so no phone drew a frame.
- `phone.sh wait` checks that the touch socket (simhid) accepts connections once the home screen is up and restarts the
  phone once when it does not (one phone in eight on a cold pool start came up without it, and every touch failed);
  `agent-sim`'s touch client also retries a missing socket for a second. `add-1x-type.py` exits with an error, and
  `phone.sh` stops with a message, when an x86Sim release's device list no longer has the iPhone 17 Pro it copies.
- Tested on x86Sim 0.8.1: phones boot under umask 002 and launch and snapshot Safari, Settings, Maps, Photos and
  Files without the per-app code caches, so the umask 022 and `AGENT_SIM_JIT_LIVE` workarounds are needed only on
  0.7.x (0.7.5 and 0.8.0 fixed them in x86Sim). They stay on by default: the benchmarks ran with them.
- `agent-sim test` (and the MCP tool `test`) runs XCTest and XCUITest bundles on the phone through x86Sim 0.7's
  `x86sim test`: an `.xctestrun` from `xcodebuild build-for-testing`, an app's unit tests, logic tests, a UI test
  runner with its app, or a Swift package; `--only-testing`, `--skip-testing`, `--junit`. Exit status 0 when every
  test passed, 1 when one failed, 2 when nothing could run. XCTest's frameworks come from Xcode, which x86Sim sets up
  from an Xcode .xip.
- A phone that draws no frame in 3 minutes is restarted with a new Darling prefix (a machine that went down with the
  phone running left one that Darling's server died on), and stopping a phone ends root-owned leftovers in its unit
  when sudo needs no password, so the restart is not refused as "already loaded".
- `clipboard` without text prints the pasteboard again, through x86Sim's `pbpaste` (0.6 and later; 0.2 s, also when an
  app owns the pasteboard). It never reads it from SpringBoard, which hung the phone.
- Earlier setups use x86Sim 0.7.3 (from 0.5.3): about half the memory per phone, native fast and high fidelity
  (`x86sim fidelity`, so no "(at 2x)" device type is added, and a phone made for an older release is moved to the new
  setting when setup runs again), and its own XCUITest runs (`x86sim test`). Machines set up earlier keep the release
  they have until `agent-sim setup` runs.
- Phones boot under a umask of 0002 (Ubuntu's default for a user with their own group): x86Sim 0.7.2 and later made the
  container's system daemons folder group-writable there, and Darling's launchd then started none of them, so the
  phone never drew a frame. Phones and setup now run with umask 022, and older prefixes are repaired.
- On x86Sim 0.7.x apps no longer quit with "shared code cache full" and SpringBoard no longer restarts in a loop: apps
  and app extensions translate their own code in a full code cache of their own, and daemons keep sharing the
  pre-translated image.
- `wait` keeps asking a phone that is up but busy (SpringBoard still starting) until its timeout, instead of failing
  at the first slow answer.
- Setup fetches dynarmic only when one of x86Sim's translator patches applies, so a release that includes them all no
  longer fails there.
- `agent-sim doctor` checks what a phone needs on this machine (Linux x86-64, memory, user namespaces, the systemd
  user session, curl, tar, python3, ffmpeg, a Vulkan driver, x86Sim, the hooks, the iOS runtime, the phone and whether
  SpringBoard answers) and says what is missing, so a failed setup can be reported with something to go on.
- Sign in with Apple reaches Apple's own sheet (or its "Sign in to your Apple Account" alert on a phone without one)
  instead of failing at once with ASAuthorizationError 1000: the `apps` service set starts Apple's account daemon,
  akd, which only runs when asked for.
- `tap "TEXT"`, `wait` and the MCP tools that find elements by text match accented and non-Latin text whatever its
  Unicode normalization: the Files app and other Foundation-backed labels come decomposed (NFD), so a typed (NFC)
  `tap "Απολυτίκιο"` found nothing.
- `install` takes an archive holding an .app (.tar.gz, .tgz, .tar, .zip), as EAS Build and CI artifacts come, and an
  http(s) URL of any file it takes, so an EAS simulator build installs with `agent-sim install <artifact URL>`.
- `files push PATH... [--to DIR]`, `files ls [DIR]` and `files rm PATH` (and the MCP tool `files`) put documents in the
  Files app's On My iPhone, list and remove them. Names are written decomposed (NFD), so files with accented or
  non-Latin names open; copied in by hand with the composed names Linux tools write, they were listed but "not found".
- `snapshot`, `tap`, `swipe`, `scroll` and `record` work in landscape: elements right of the portrait width are no
  longer dropped, taps land where they are aimed, and recordings come out upright. Portrait-locked apps stay portrait.
- `tap "Settings" --hold-ms 900` no longer reads the flag as part of the target; `type --keys` no longer leaves Shift
  stuck or drops characters, covers all printable US ASCII, and refuses other characters with a clear message.
- `logs` finds the right app's os_log and last run when several apps share an executable name (every Flutter app is
  `Runner`), and reports signal crashes (SIGABRT, SIGSEGV...) as crashed.
- `snapshot` of a web view inside another app's in-app browser no longer lists the app behind it, and
  SafariViewService windows that UIKit shows late are no longer empty.
- Back-to-back `status-bar`, `clipboard` and `type` requests no longer wait out a 15 s timeout.
- The MCP server lists `appearance`, `status_bar`, `clipboard`, `logs` and `type`'s `keys` (26 tools).
- Dead `hooked-<pid>` markers are removed before SpringBoard looks processes up, so long sessions keep `snapshot` fast.
- Setup and the scripts find x86Sim's data and cache directories as its AppRun does (`X86SIM_DATA`, `X86SIM_CACHE`),
  reuse an iOS runtime that is already unpacked, create the phone on `RUNTIME_BUILD`, keep the user-namespace
  Darling prefix under `X86SIM_DARLING_MODE=userns`, and take the Vulkan driver and Metal programs from `x86sim.env`.
- `pool up` goes on without KSM when sudo cannot ask for a password.
- `rotate left|right`, `orientation [NAME]` and `pinch CX CY R1 R2` (two fingers), in the CLI and the MCP server.
- `snapshot` reads a phone on the Lock Screen as `lock screen` (Cover Sheet and status bar only), not as the home screen.
- `snapshot` reads out-of-process modals such as the photo picker (`app <bundle> (modal PhotosPicker)`), and `type`
  goes into their fields; before, only the covered app was listed.
- `snapshot` shows the status bar clock as overridden by `status-bar --time`, as the screenshot does.
- `clipboard` no longer reads the pasteboard (it hung SpringBoard until the phone was restarted); `clipboard TEXT` still
  sets it.
- `snapshot` is no longer empty on a phone whose first-boot reset turned app accessibility off: every boot checks the
  two settings and turns them back on (issue #8).
- `status` reports a phone whose SpringBoard does not answer as `hung`, and `snapshot` and x86Sim commands that time
  out say so and that `agent-sim up` restarts it (issue #6).
- `launch` waits out 1.5 s after `terminate` of the same app, and `launch --logs` stops a running app itself, so a
  quick relaunch does not die during startup (issue #6).
- `location set|clear`, `addmedia`, `privacy grant|revoke|reset` and `push`, in the CLI and the MCP server.
- `scroll` slows into its end point and holds before lifting, so the list stops where `scroll` returns and the next
  tap lands (it kept coasting in 5 of 6 tries before, 0 of 6 now).
- x86Sim fix 0003: long-running phones no longer leak a 4-12 KB reserved mapping per allocation in the Metal
  processes (backboardd grew by 625 such mappings over three rounds of use before, 61 now).
- `patch-x86sim.sh` skips a fix that the x86Sim release already contains or has fixed its own way, so a new x86Sim
  release does not stop setup.
- `launch --env KEY=VALUE -- ARGS`, Return as a real key press in `type`, sign-in sheets in `snapshot`, and setup on
  Arch and Fedora.
- New setups use x86Sim 0.5.3 (Arch and other distributions with libxml2 2.14 or later, correct thread CPU time).
  A machine set up on an older release keeps using it until `agent-sim setup` runs again, which upgrades it.
- `install` thins universal (x86_64 + arm64) simulator builds to arm64, so Flutter's and Xcode's default simulator
  builds launch.
- `phone.sh` leaves `VK_ICD_FILENAMES` unset when lavapipe is not installed, so desktops use their GPU's driver.
- Web pages no longer stay blank, and `open` brings Safari up after it was quit: reading the screen sent SIGUSR2 to
  processes still starting, which ended them; now only processes whose hook is ready are asked.
- `open` checks that Safari started for a web link and asks again once if it did not.
- `phone.sh` passes Darling's `DSERVER_*` log settings through to the phone.
- `status` reports a phone whose Darling server exited as crashed, and commands that read the screen say how to
  restart it, instead of timing out.
- The README opens with the dino-game clip.

## 0.1.0

First release.

- `agent-sim` command line: `setup`, `up`, `down`, `status`, `snapshot` (the screen as accessibility elements
  with references), `tap`, `type`, `scroll`, `swipe`, `press`, `wait`, `screenshot`, `install` (.app, and .ipa
  device builds converted for the simulator), `uninstall`, `launch`, `terminate`, `apps`, `open`, `logs`, `pool`,
  `serve` (live H.264 view in a browser) and `mcp` (Model Context Protocol server).
- Setup for one command on Ubuntu 24.04: x86Sim, Apple's iOS 27.2 runtime, a pre-translated runtime, an iPhone 17
  Pro drawn at 2x, the system services apps expect, reduced effects and app accessibility.
- Fixes to x86Sim (patches/x86sim): web workers in Safari; apps with crash reporters no longer crawl.
- Hooks in the phone (hooks/): the accessibility reader, and permission prompts dismissed when their app quits.
- Several phones per VM with shared memory (KSM), and a pool of booted phones.
