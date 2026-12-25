# Changelog

## 0.4.1

- Watching a phone (`agent-sim serve`) takes a quarter less CPU for each frame, and up to half on a busy machine: the
  colours are converted with AVX2 where the CPU has it, and no longer on four new threads for every frame. Recordings
  convert their frames the same way, and a JPEG screenshot is made in about a fifth less time. The pictures are the same.
- A phone takes less CPU, 15 to 20% while a game plays at the same frame rate: the run loops of its programs wait
  without asking Darling's server, which took two of three of their 9,000 calls a second. A phone that runs during an
  update has this once it was started again, as `agent-sim up` does.
- Four rare faults in the messages between a phone's programs are fixed: a program could miss a message that was there,
  go on getting those of a port it had stopped listening to, or, when a port was closed at that moment, get a message of
  the one that came in its place or wait for room in it.

## 0.4.0

Setup and start

- Setup works again on a new machine: it no longer clones Darling with its 160 submodules, most of which are not public
  any more, to build x86Sim's Darling server (#71, #72). Releases bring that server and x86Sim's translator with
  agent-sim's fixes built, so setup compiles neither (two minutes on 8 cores, more on fewer).
- Setup downloads and unpacks the iOS runtime at the same time, over eight connections and on every core: about 50 s
  instead of 4 to 5 minutes on a fast network. It needs 40 GB of free disk instead of 60.
- Setup builds the pre-translated image once instead of three or four times, before the phone's first boot, and all of
  the runtime's code is in it. On some new machines most of that code was missing (1506 of 1721 chunks once), so phones
  translated it as they ran.
- Setup after an update that changes the translator builds the pre-translated image anew, as on a new machine, and clears
  away what the old one left behind (1.6 GB after 0.3.1). It used to keep the old image's places, where the new code did
  not all fit: a quarter of the libraries were left out, and stayed out.
- Setup allows 8192 inotify instances per user: two or three phones used up the usual 128, and Metro, `tsc --watch` or
  an editor beside them failed with "too many open files, watch".
- A new phone no longer downloads 410 MB of language data for Siri, which does not open here: each phone takes 870 MB
  less disk, and copies of it (`pool up`, saved phones) are quicker. `AGENT_SIM_SIRI_ASSETS=1` lets the data come.
- Setup waits while another package job is running, such as the updates a new Ubuntu machine starts by itself. It stopped
  with "Could not get lock".
- The installer says to run `agent-sim setup` again after an update: only setup brings a new version's fixes to x86Sim.
- Setup installs `patch` where it is missing (Debian, Arch, Fedora, minimal Ubuntu). Without it, every fix to x86Sim's
  scripts was left out.
- `X86SIM_VERSION` with an x86Sim release agent-sim cannot run (newer than 0.8.1) stops at once and says so, instead of
  failing halfway through setup or at the phone's boot (#73).
- A phone no longer shuts down by itself two hours (or a day) after it was started.
- A phone starts with less work: each of the 250 programs of a boot sets its translator up in about 60 ms less and finds
  its libraries with less work (3 s of CPU a boot), the boot script's fixed waits are gone (about 4 s), and the live
  wallpaper service no longer starts (200 MB; the phone's `features.json` turns it on). The next `agent-sim setup`
  rebuilds the pre-translated image for this. Without an up-to-date image, SpringBoard loads the code it translated
  before in a tenth of the time (6.2 to 0.5 s).
- A boot no longer repeats what an earlier one has already done: it listed what the next boot should read ahead from the
  disk (8 s of CPU, 14 s with a second phone running) and checked the pre-translated image (3 to 7 s of CPU and up to
  0.7 GB of memory). One phone now does it for all of them, and only after one of these files has changed; the check also
  runs once a day.
- Phones that start at the same moment no longer write into each other's cache files. That could leave a file with which
  no phone started any more.
- `agent-sim up` and the MCP `boot` tool return once a snapshot lists the home screen's icons; before, the first
  snapshot could miss all of them.
- `agent-sim status` says "starting" while a phone boots. It called the phone crashed, stopped or hung and advised
  `agent-sim up`, which started the boot over.

Apps

- The translator that runs the phone's ARM code is x86Sim 0.18's with fixes from 0.19, still on x86Sim 0.8.1. An app
  that symbolicates its own stack traces, as Kotlin/Native and some crash reporters do, no longer freezes; one that
  leaves a signal handler with `siglongjmp` is no longer ended by the next signal; apps built with
  `-mbranch-protection` no longer abort; an app with a library that needs the CPU's DotProd, SHA3 or SHA512 starts, as
  it is told that they are there; SwiftUI's `ImageRenderer` no longer returns a blank image while a shader compiles.
  The next `agent-sim setup` brings it and rebuilds the pre-translated image once.
- Darling's server, which carries every Mach call of a phone, has x86Sim's fixes up to December 21: an app whose garbage
  collector stops a thread at the wrong moment no longer freezes (a likely cause of a frozen Safari), an app that exits
  no longer leaves memory behind in the server, and calls into a thread that is ending are answered. It also no longer
  hangs for good when a process closes a kqueue channel at the wrong moment.
- The same server does each Mach call with a third to a half fewer of its own instructions, reads a message out of its
  sender once instead of twice, and uses about 30% less CPU for a boot. Starting apps no longer stops every other app of
  the phone for up to 64 ms while it copies memory that was never used.
- An app that needs more than about 110 s to show its first screen is no longer killed while it starts (#61).
- The phone's interface no longer restarts now and then while apps are opened, which closed every open app (4 times in
  1,077 launches of a stress run): the program that draws the screen read a message from memory that was freed already.
- An app with more than 60 dispatch queues at work at once no longer stands still for good, nor do iOS's own programs: a
  process may have 512 worker threads, as on iOS, instead of 64.
- An app that starts while another phone boots or gets an app no longer comes up without agent-sim's hooks, where
  `snapshot` could not read it.
- A HEIC photo picked in a web page or an app arrives there (as a JPEG). iOS's services for picked videos, App Shortcuts
  and AlarmKit alarms are on the phone now, too.
- Installing a build of an app again replaces only the files that changed: about half a second for a 465 MB app instead
  of 6 to 7, and a first install no longer leaves a second copy of the app in the phone.

Commands and MCP tools

- `agent-sim serve-rpc` answers [agent-device](https://github.com/callstack/agent-device)'s remote protocol (version 3):
  its command line, unchanged, installs, opens, reads and drives apps on agent-sim's phones
  ([docs/AGENT_DEVICE.md](docs/AGENT_DEVICE.md)). `replay`, `test` and recording are not served yet (#7).
- An element keeps its reference (`@e4`) from one snapshot to the next, and `tap @e4` and `type --into @e4` go to where
  it is now, not to where it was when the screen was read. One that is gone is an error, which over MCP comes with the
  screen.
- `snapshot --diff` and `agent-sim mcp --diff` answer with what changed on the screen. Without it, too, an action over
  MCP that changed only a few elements lists those: filling in an app's form costs an agent half the tokens.
- MCP's `wait_for` answers with the screen, so no `snapshot` is needed after it, and actions answer sooner because the
  screen is read while it settles.
- After an action `agent-sim` waits on while the app is still at work on it, and a snapshot of an app at work waits for
  its answer (10 s at most): answers no longer show the screen before.
- A tap or a text right after a page change is no longer lost. `snapshot` answers when the new page has arrived (2 s at
  most), since iOS gives a page no touches while it slides in, and a tap on a busy app is held until the app has seen
  it. Beside six busy loops, 8 of 26 taps on a switch did nothing and 8 of 25 texts went into the wrong field; now all
  25 of each arrive.
- A tap on an element goes to that element. A page goes on behind the bars that iOS 27 lays over it and behind the
  keyboard, and a touch there was theirs: "Screen Time" at the bottom of Settings opened the search, and 5 of 9 links at
  the bottom of a page in Safari did nothing. `tap` and `type --into` ask the app first, touch the element where it is
  free or scroll it out, and say what lies over it when they cannot. A list that iOS shows again before it takes
  touches (Settings, after its search) is waited for.
- `snapshot` no longer names an app that is gone: after an app with Safari's sheet (`SFSafariViewController`) was left,
  it read that sheet on the home screen and in Safari, and right after `press home` on a busy machine it read the app
  that was left.
- `launch`, `open` and `terminate` return when the phone is done: the app is in front, still and can be read, the page
  has loaded, the app is gone. `launch` fails when the app dies while it starts.
- `type` waits until the field that was tapped has the cursor instead of for 1.2 s, so no text ends up in the field
  before on a busy phone, and `snapshot` marks that field as `focused`. `type --into` no longer types a text twice into
  an app that takes more than three seconds over it, and a form in a `batch` is filled about a sixth faster.
- Commands can be run one right after the other: one that reads or touches the screen first waits until what the last
  one set off is over (`agent-sim tap "Sign in" && agent-sim snapshot` shows the screen the tap led to). A tap on a text
  field returns at once instead of after 1.2 s.
- `snapshot`, `screenshot`, `tap`, `swipe` and `scroll` no longer start x86Sim to learn how the phone is turned: about
  140 ms less for each (a tap at a point 221 to 84 ms). `snapshot` and `tap` read the phone's process list from its
  systemd unit instead of walking every process of the machine.
- JPEG screenshots, as agents take them, are ready in about half of the time.
- `snapshot` reads only what is on the screen, so long lists and pages no longer make it slow. A web page is read once
  and in place: a long one takes about 90 ms instead of 1.1 s, one that moves is no longer misplaced, and pages in
  `SFSafariViewController` are listed.
- `wait` returns within about 50 ms of the change it waits for instead of about 650, and costs next to no CPU while
  nothing happens.
- `key` and `type --keys` no longer wait a second before the first key: a key takes 0.1 s instead of 1.1.
- `snapshot`, `wait`, `type --into` and `clipboard` answer as soon as the phone has: they no longer look for its answer
  every 20 ms, and ask the processes on the screen at the same time.
- `clipboard`, `location`, `privacy`, `push`, `addmedia`, `appearance`, `apps` and `open` ask the phone directly instead
  of starting x86Sim (setting a location 80 to 8 ms, the appearance 850 to 15 ms). `open` fails for a URL no app opens,
  `press` for a button that does not exist.
- The MCP server's list of tools is 28% shorter, which an agent pays for on every turn. `clipboard` without a text reads
  the phone's clipboard.
- `clipboard TEXT` returns once the phone's clipboard has the text: a read right after it could come back empty.
- `type --into FIELD --replace` on a web page no longer leaves iOS's edit menu open over the button below the field, and
  an empty text empties the field.
- The first text field of an app takes its text half a second to a second sooner: iOS's pasteboard and keyboard daemons
  run from the phone's start (22 MB). The app stood still until they had started, and x86Sim stopped the pasteboard's
  again after 30 s.
- `type --into` hands a web page its text in one go: a field is filled in about 0.7 s instead of 2.8, and `--replace`,
  text of several lines, text after what the field holds and fields that a script watches come out right (5 of 20 kinds
  of fields did not).
- Text after a Return goes where the Return led: `type $'Ada\nLovelace' --into "First name"` fills two fields of a
  contact. The text used to overtake the Return. A Return at the end sends a web page's search or form, also as the
  first thing typed into a Safari that has just started, where it was lost now and then on a busy machine.
- A key pressed once acts once in an app that is busy: one Return went on through three fields, because the app heard
  late that the key was let go and repeated it.
- A point outside the screen is refused with the screen's size (`tap 800 1700`, taken from a screenshot's pixels). It
  touched the edge nearest to it and said "tapped".
- `wait TEXT --gone` no longer takes the text for gone when the app does not answer.

Tests

- `agent-sim test` takes 31 to 74 s less a run: x86Sim no longer translates the app ahead of time at each install.
- Hosted unit tests (`agent-sim test` with an app that carries its tests) start with x86Sim's own translator too; the
  library that loads them was left out (#73). A test run in which no test starts ends after 5 minutes with the reason,
  not after 30.
- `agent-sim snapshot` works right after UI tests; it read nothing until the phone was restarted.
- XCTest's frameworks from an Xcode are used without LLVM's `lipo`, and a scheme's launch arguments are split into words
  as Xcode does: `-Flag YES` on one line reaches the app as a flag and its value.

Memory and CPU

- A phone nobody has used for a minute is paused and uses no CPU; the next command wakes it in a few milliseconds.
  Commands, touches, viewers, test runs, test drivers, recordings, busy apps and audio keep it awake, and what arrives
  for its apps (an edited module from Metro) wakes it. `AGENT_SIM_PAUSE_AFTER` sets the seconds, `0` turns it off.
- A phone that has been paused for five minutes gives most of its memory back: what its programs wrote moves to
  compressed swap in RAM, 2.5 GB become 0.9. The next command is as fast as before, the first app launch after it takes
  up to a second longer (on Linux 6.16 or later; `AGENT_SIM_HOST_MEMORY=0` turns it off).
- A phone no longer uses more and more CPU and memory the longer it runs: HomeKit's daemon looked for a service that was
  missing, twice as often every two minutes, until it used more than a core and 1 GB after 40 minutes. Maps and
  Settings' Siri page no longer keep 1.5 cores busy looking for two others, and Remote stays open.
- A phone that an app keeps busy while nobody uses it no longer slows a build beside it down: it gets a tenth of the
  build's CPU share, and its full share with the next command.
- Safari with several tabs no longer uses up to 2.9 cores while nobody uses the phone: tabs nobody sees were woken and
  drawn again about nine times a second. (`agent-sim open URL` opens a tab each time.)
- The process that draws the phone sleeps while a frame is being drawn, where Mesa's CPU Vulkan driver used to spin:
  about half a core less while something moves (`AGENT_SIM_VKWAIT=0` turns it off).
- A screen that never stops moving (a spinner, a blinking cursor, an animated page) is drawn twice a second instead of
  at full speed once nobody has looked for ten seconds, which saves half a core to more than one. The first look gets
  the screen as it is. `AGENT_SIM_UNWATCHED_FPS` sets the rate, `0` draws everything.
- Apps run on the shared pre-translated image of iOS's code instead of a private copy each: a phone takes about 0.5 GB
  less memory at rest and 1.2 GB less with four apps opened, and each app about 110 MB less disk. `AGENT_SIM_JIT_LIVE=1`
  brings the private copies back.
- iOS's translated code lies in the order in which it runs, so that the CPU has the next piece ready: a scrolling list
  takes 8% fewer CPU cycles and an app's start 5% fewer.
- That code is shorter, too: it no longer saves condition flags that nobody reads, and goes on to the next piece without
  a jump where that lies right behind. An app's start takes another 3 to 7% fewer CPU cycles and a scrolling list 4 to
  9%, and the image takes 0.3 GB less disk.
- The watchdog beside each phone uses about 0.001 cores instead of 0.03: it no longer starts about two hundred processes
  every five seconds. The memory watcher beside each phone looks at that phone only, with about a third of the CPU.
- That watcher forgets the processes that have ended. It read a file for each of them every two seconds: 3% of a core
  after two days of use.
- A test run no longer leaves a file of 65 KB behind that each later update of the pre-translated image read. Setup
  removes the ones that are there.
- A phone stops daemons and extensions it no longer uses: 0.4 to 0.6 GB less at rest, and 1.6 to 2.4 GB instead of 2.5
  to 4.4 GB after eight apps were used.
- On kernels before 6.14 (Ubuntu 24.04's 6.8) a phone takes 260 to 380 MB less memory: each program kept the page
  tables of iOS's whole shared cache after it had read every library's header at its start.
- The browser viewer hangs up while its tab is hidden and comes back when it is shown, and a viewer whose machine sleeps
  is let go after 10 seconds: the phone draws and encodes nothing for them.

Browser stream and recordings

- Typing in the browser view after a pause of half a minute no longer garbles the first keys.
- `agent-sim record` sends only new frames to the encoder: a still screen costs about 3% of the CPU it did, a scrolling
  one about half. Recordings have a variable frame rate.
- Recordings and the browser viewer show the screen's colours: players took them for another colour matrix, and a green
  came out darker.
- The browser stream's H.264 encoder is built with its assembly, which releases up to 0.3.1 had left out: half the time
  for each frame.
- The browser stream and recordings turn the phone's pictures into video colours with half the CPU.
- The browser viewer shows each picture as soon as it can arrive: a viewer 20 ms away saw half of them 15 ms later than
  that.

agent-sim mac

- `agent-sim mac` moves to Reims vGPU's release of 2026-12-22 and its QEMU, and `mac build` downloads its Linux release,
  checked against its SHA-256, instead of compiling it: 23 seconds on a clean Ubuntu 24.04 instead of 8.5 minutes, and
  0.4 GB instead of 12.6. `mac build source` still compiles. The firmware's and OpenCore's screens show, and Recovery
  opens on its window whatever language it would ask for.
- `agent-sim mac build` starts again: its script was in the repository and in the releases without its executable bit.
- An idle Mac takes about half the CPU it did in Recovery: its keyboard no longer repeats its report 41 times a second
  (`AGENT_SIM_MAC_IDLE_REPORTS=on` brings that back).
- A Mac's CPU has the host's SHA instructions: Node (OpenSSL) in macOS computes SHA-256 2.9 times as fast and SHA-1 1.5
  times.
- A Mac's memory lies on pages of 2 MiB on a host without a GPU, or from Linux 7.2 on: the first use of 4 GB costs 4.4 s
  of CPU instead of 21.9.
- Several commands can read one Mac's screen at once, and `mac click @e3` means the line the last `mac snapshot`
  printed.
- `agent-sim mac sims pool` installs a pinned agent-device (0.22.11) and the Node it needs, and the phone commands on a
  Mac's Simulator speak that version's arguments and sessions.

Benchmarks

- `bench/latency` measures how long an agent waits for each command and each MCP call, and checks that the result was on
  screen when the answer came. `bench/snapshot` measures the time, tokens and idle cost of reading the screen, and
  `bench/screens` compares what is listed on 29 screens.
- `bench/boot` times what an agent waits for at a boot: `up`, the first snapshot, the first tap, the first apps.

Docs

- The skill for agents suggests small screenshots first: a quarter of the pixels, so fewer tokens.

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
