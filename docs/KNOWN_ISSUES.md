# Known issues

What does not work yet, what we know about the cause, and what agent-sim does about it. Issues whose fix belongs in
x86Sim are reported there with the evidence below.

## Fixed or worked around in agent-sim

| Issue | Cause | What agent-sim does |
|---|---|---|
| Every web page crashes ("This webpage was reloaded because a problem occurred") | WebKit's web content process reserves a 16 GB "Gigacage" at startup; the reservation fails under x86Sim (`FATAL: Could not allocate gigacage memory with maxAlignment = 17179869184`) | `phone.sh` sets WebKit's own switch, `GIGACAGE_ENABLED=0`, for `com.apple.WebKit.WebContent` through x86Sim's per-program environment file (`~/.cache/x86sim/a64-penv`) |
| More than a core busy with nothing on screen | x86Sim's `slim` service list leaves out `com.apple.sleepd`; SpringBoard retries reaching it about 780 times a second (each try a burst of `mach_port_construct`/`mach_msg` calls through darlingserver) | `phone.sh` adds sleepd back |
| A phone uses more CPU and memory the longer it runs (more than a core and 1 GB after 40 minutes); Maps, or Settings' Siri page, keeps a core and a half busy while it is open; Remote closes itself | the same with more daemons that were left out: HomeKit's homed asks for `com.apple.CompanionLink` (rapportd's) two minutes after the boot and twice as often every two minutes from then on, Maps for `com.apple.navigationService` (navd's) 1600 times a second, the Siri page for `com.apple.generativeexperiences.ExternalProviderService` (generativeexperiencesd's) 2000 times a second, Remote for `com.apple.tvremotecore.xpc` (tvremoted's) until it gives up | `phone.sh` adds all four |
| Photos closes at once; Wallet and Watch stay black | services they depend on are not in `slim` | `phone.sh` adds back assetsd, passd, financed, nanoregistryd, accountsd, amsaccountsd, mediaremoted, sharingd and medialibraryd |
| Pages that start a web worker or service worker crash ("A problem repeatedly occurred") | WebKit asks for a new thread's stack bounds from the creating thread; x86Sim described the child's native stack, not the guest stack it runs on, and JavaScriptCore's `StackBounds::contains` check failed in `sanitizeStackForVM` | x86Sim itself since 0.8.1, the version setup installs |
| Settings shows gray or blank row icons | Settings finds no rendered icon in the shared icon store and shows a placeholder; the store stays empty because iconservicesagent crashes rendering them: CoreUI force-unwraps `sharedCIContext`, which is nil when the process has no Metal device (x86Sim gives Metal only to the processes named in `X86SIM_METAL`) | `phone.sh` gives iconservicesagent Metal too (`X86SIM_METAL=backboardd,iconservicesagent`). A phone that ran without it keeps the blank icons it cached until its icon store is rebuilt (delete `data/Containers/Shared/SystemGroup/systemgroup.com.apple.lsd.iconscache/Library/Caches/com.apple.IconsCache` with the phone stopped) |
| Apps never get a location prompt, and other system features they use are missing | x86Sim's `slim` list leaves out locationd and every service that only starts on demand (notifications, pasteboard, Spotlight, contacts, calendars, StoreKit, StatusKit...) | `phone.sh` adds them (`AGENT_SIM_SERVICES=apps`, the default) |
| Typing into web fields lost characters | hardware key events reached native fields but most were dropped in web fields | `type` inserts the text into the focused field as the software keyboard does (`--keys` keeps key presses) |
| A key pressed once acted several times: one Return went on through three fields of a contact | iOS repeats a key that is held, and an app that is busy (most of all while it brings up its first keyboard, 2 to 3 s) hears late that the key was let go | agent-sim tells the apps when it holds a key and when it has let it go, and the accessibility hook refuses the repeats of one that was let go. A key held on purpose (`key backspace --ms 1500`, `--down`) still repeats |
| A Return at the end of a text for a web page was lost now and then, and the form was not sent: mostly the first one of a Safari that was just started, on a busy machine | A key comes to a page through iOS's keyboard, which an app connects to the page some time after the page's field has the cursor. A key that arrives in between goes nowhere | The hook says that the text is in only once the keyboard is connected to the page, and the Return is pressed after that (it waits about 2 s for that at most) |
| After an app that showed Safari's sheet was left, `snapshot` read the sheet that was no longer there (`app com.apple.SafariViewService`), on the home screen and in Safari, and `open` waited 5 s and said "it is not in front"; a `snapshot` right after `press home` could still read the app | iOS keeps the sheet's own process marked as in the foreground after the app that showed it is gone, and agent-sim took any process marked so for the app in front. SpringBoard keeps showing the app it leaves until its animation is over, which on a busy machine is after the screen has gone still | The app in front is the one SpringBoard itself shows a scene of. In the middle of a change of screens SpringBoard is read at the end of it, or after 2 s |
| A tap on something `snapshot` had listed did something else: a row at the bottom of Settings opened the search, one behind the keyboard typed a letter, and now and then the text for a conversation in Messages was lost | A page goes on behind the bars that iOS 27 lays over it and behind the keyboard, and what lies there is on the page like the rest of it; but a touch there goes to the bar or the keyboard. The bar at the bottom of a page also stays for up to a second after the next page has come | Before it touches an element, agent-sim asks the app whether a touch gets to it. If not, it touches the element where it is free or scrolls it out from there, and waits 2.5 s at most for something that is about to go. Else it touches nothing and says what lies over the element. A touch at a point (`tap 201 820`) is not asked about |
| On a busy phone, a tap on a row right after Settings' search was closed did nothing | SwiftUI shows a list again up to 0.6 s before it lets touches through to it: until then they end in the view around it | `tap` asks the app whether a list lies in the touch's way that takes none yet, and waits for it, 1.5 s at most |
| `snapshot` did not show web content | WebKit draws web views in its WebContent process | the accessibility hook also reads each page there, and the CLI merges it in screen points |
| The first boot after a VM restart stalls on the Apple logo, or Darling never starts | three causes, all found: x86Sim's user-namespace mode (used when unprivileged namespaces are allowed) stalls its first boot after its holder process is recreated; a Darling prefix made in that mode is refused by system mode; and the first boot of a phone can wait for good on a service | `setup-vm.sh` installs Darling for x86Sim's system mode (sudo); `phone.sh` replaces a prefix from the other mode, and restarts a boot that shows no frame for 3 minutes or uses no CPU for 30 s |
| Cold boots take minutes | x86Sim runs the phone through a desktop throttle (disk reads and writes at 40 MB/s, low CPU weight) | `phone.sh` turns it off (`X86SIM_IO_MAX=0`) |
| News stays black; any app with a crash reporter runs very slowly | An app's `SIGSEGV` handler made Darling replace x86Sim's fault handler, so every routine translator fault (Swift's tagged pointers are non-canonical addresses on x86-64) cost a darlingserver round trip; News' startup spun in Swift string code at a few hundred iterations a second | x86Sim itself since 0.8.1, the version setup installs |
| A permission prompt stays on screen after the app that asked quits or crashes | iOS keeps it: x86Sim's tests found the same on Apple's own simulator (iOS 27.2), where the app's next start shows the question again. Here it would lie over every app an agent opens next | `hooks/springboard.c`, loaded into SpringBoard by `phone.sh`, checks each alert once a second and cancels it when the process that posted it, or the app a permission prompt names, is gone. tccd records the canceled prompt as "denied, prompt canceled" (reason 13); reset with `x86sim privacy reset`. While the app still runs, its prompt stays over other apps as on iOS: SpringBoard ignores Home as long as one is up ("an alert item or sheet is showing and can't be dismissed") |
| Sign in with Apple fails at once with ASAuthorizationError 1000 (the log has `com.apple.ak.authorizationservices.xpc was invalidated: Connection init failed at lookup with error 3 - No such process`) | Apple's account daemon, akd, serves that connection; it starts only when asked for and is in neither x86Sim's service lists nor agent-sim's | `phone.sh` adds `com.apple.akd` to the `apps` set. Continue with Apple then shows Apple's "Sign in to your Apple Account" alert on a phone with no account, as iOS does. At rest akd does not run, so the boot and idle cost did not change (docs/BENCHMARKS.md method, before and after) |
| Built-in apps' permission prompts get in the way of other apps | a prompt stays up over every app until answered, as on iOS | `setup-vm.sh` grants the built-in apps their permissions up front, as on a phone that has been set up; apps you install still ask |
| Web pages stayed blank (or froze) for good; `agent-sim open` after Safari had quit left the home screen; an app read right after it launched sometimes died | `snapshot` (and `wait`, `type` and the other commands that read the screen) asked processes for their elements with SIGUSR2, whose default action ends a process. A process that was still starting, before the hook had installed its handler, was killed: Safari when `wait` polled right after `open` started it, and the WebContent process Safari starts for each new site while the page loaded; its page stayed blank. Measured: 0 of 5 `open`s after quitting Safari came up; 11 WebContent processes piled up over a session and pages took 10-24 s | the hook writes `hooked-<pid>` once its handler is in place, and the CLI signals only processes that have it (a process still starting reads as "not answering yet"). After: 10 of 10 `open`s after a quit, 60 of 60 page loads in 2-14 s with up to 5 WebContent processes. When a WebContent process dies some other way, Safari starts another and loads the page again (6 of 6 after a `kill -9`, within 2 to 3 s) |
| `snapshot` is empty after a fresh setup: `home screen` with no elements, Settings shows only `app com.apple.Preferences`, `wait` times out (issue #8) | UIKit describes controls only while `ApplicationAccessibilityEnabled` and `AccessibilityEnabled` are 1. Setup writes them after the first boot; on one machine both read 0 afterwards, with `AXSDidResetD22Preferences` set, which points to a first-boot preferences migration that ran after the write (not seen on the VMs agent-sim is tested on) | every boot sets both keys before the phone's first program starts (`patches/x86sim/0021`; x86Sim's boot script turned them off), and `phone.sh wait` asks SpringBoard for its icons before it returns: when it describes none, both keys are read and written back (about 1 s), and a running phone takes the change at once. Reproduced by setting both to 0 while the phone starts: before, every snapshot was empty; after, `wait` turns them on again |
| After `agent-sim test` ran UI tests, `snapshot` is as empty as in the row above and stays so until the phone is restarted | XCTest turns both keys on for a UI test's session and off when that ends, up to two seconds after the run has returned | `agent-sim test` waits for the end of the session, 5 s at most, and turns them on again (`phone.sh accessibility`) |
| Stopping an app and starting it again at once: the new process dies during startup, and after a few in a row SpringBoard stops answering while `status` says running (issue #6) | Probably RunningBoard and FrontBoard still tearing the old process down when the launch arrives (the reporter's logs show the new process dying before `dyld_sim` finishes), with `x86sim launch --terminate-running-process` stopping and starting inside one command; not confirmed. `status` only looked for the SpringBoard and Darling processes, which a hung phone still has | `terminate` (and `launch --logs`, which stops a running app itself) returns when the phone has cleared the app away: RunningBoard has dropped its process, FrontBoard has answered that it let go of it, and the process is gone. Without the 1.5 s pause that stood in for this before, 64 of 64 starts right after a stop lived and came to the front (Settings, Messages, Contacts, Safari and Maps on an 8 vCPU EPYC, 32 of them next to two or four cargo builds). An app that still dies during its start is started once more 1.5 s later, and `launch` fails when that one dies too. `status` asks SpringBoard and prints `hung` when it stays silent for 8 s, and `snapshot` and any x86Sim command that times out say the phone is hung and that `agent-sim up` restarts it. The startup deaths themselves were never reproduced on the test VMs; a hung SpringBoard was simulated by stopping its process |
| An app that needs more than about 110 s to show its first screen quits while it is starting (`killed ... app in the background 91 s (no visible scene)` in the phone's `jetsam.log`) (issue #61) | x86Sim's memory watcher, `jetsam.py`, reclaims an app 90 s after it went to the background and took an app older than 20 s without a scene for one; an app has no scene until its `App.init` or `didFinishLaunching` returns | `patches/x86sim/0016-cli-keep-an-app-that-is-still-launching.patch`: an app iOS is still launching counts as in front for the first 15 minutes of its life; one that hangs before its first screen is reclaimed after that. Without the patch, `X86SIM_JETSAM_LAST=900 agent-sim up` gives every app that much time in the background |
| Metro, `tsc --watch`, an editor or another program that watches files does not start beside two or three phones: `EMFILE: too many open files, watch` | Linux lets a user's programs hold 128 inotify instances together, and the programs of one phone hold about 30 after a boot and 40 to 64 once apps have run | `setup-vm.sh` raises the limit to 8192 (`fs.inotify.max_user_instances`); on a machine set up before, run it again. `agent-sim doctor` says when the limit is low |
| A phone keeps more and more processes and memory the longer it is used (103 to 112 processes and 1.8 to 2.2 GB at rest, 2.5 to 4.4 GB after eight apps were opened twice), and its `jetsam.log` never names a `daemon` or an `extension` among what it killed | x86Sim's memory watcher, `jetsam.py`, stops daemons that are idle and extensions that iOS has suspended. It learns of both from files the phone's programs write in the container's `/private/var/run`. That folder belongs to root where setup installs Darling (`/opt/x86sim/darling`), the programs run as the user, and every write failed | `patches/x86sim/0030-cli-let-the-phone-record-its-state.patch`: the boot gives each phone a folder of its own there. On an 8 vCPU EPYC: 69 processes and 1.4 to 1.6 GB at rest, 1.6 to 2.4 GB after the eight apps. An app that needs such a daemon again waits for its start, 0.3 s on average when an app is opened. `X86SIM_JETSAM_DAEMONS=0 agent-sim up` leaves the daemons alone |
| A document copied into On My iPhone with an accented or non-Latin name is listed in Files but does not open ("not found") | Foundation looks files up by their decomposed (NFD) name, as on HFS+; the Linux disk compares bytes, and Linux tools write composed (NFC) names | `files push` writes every name decomposed; `files ls` and `files rm` take names as typed |
| On x86Sim 0.7.2 and later the phone never drew a frame ("shows no frame after 3 minutes", "Darling did not start"); the container's launchd sat idle and `darling shell` found no `shellspawn.sock` | Since 0.7.2 the boot creates `System/Library/LaunchDaemons` in the phone's Darling prefix (to make some of the container's own daemons start on demand). Under a umask of 0002, Ubuntu's default for a user with their own group and the umask of the test VM's systemd user session, that folder is group-writable, and Darling's launchd loads no system daemon from it, so nothing ever starts. The same folder, made 0755, boots in 85 s | `phone.sh` and `setup-vm.sh` run with umask 022, the phone's systemd unit gets `UMask=0022`, and `phone.sh` makes the system folders of a prefix created before this not group-writable |
| On x86Sim 0.7.x with its pre-translated image, SpringBoard restarted over and over and no app came to the front; Safari, Maps, Photos, Files and the photo picker quit at once (`dynarmic: shared code cache full`) | x86Sim gives each process one code cache of at most 2000 MB and loads the shared pre-translated image (up to about 1736 MB) into it, leaving about 260 MB for code the process translates as it runs. With app accessibility on, which `snapshot` needs, apps translate more than that | fixed in x86Sim 0.8.0: a program whose cache is full goes on in a second one of 2016 MB, so every program uses the image. On 0.7.x `phone.sh` gives every app and ExtensionKit extension of the runtime and of the installed apps (by executable, in x86Sim's per-program environment) its own 2000 MB cache without the image (`X86SIM_A64_AOT=0`); daemons keep it, and `install` refreshes the list. `AGENT_SIM_JIT_LIVE=1` does the same on 0.8.1, where it only costs memory |
| The phone stands still for good and answers nothing, or an app with many serial queues at work hangs or quits (`wq_event is NULL, something is going to get stuck forever` in the phone's log) | Darling's `libsystem_kernel.dylib` gave a process at most 64 worker threads, and a worker that asked for one more waited until another one ended. Once all of them waited like that, none did. Seen once in PosterBoard, for which SpringBoard then waited. The table of the events handed to workers had 64 entries too, so some got lost when more queues were at work | `patches/x86sim/0036-libsystem-kernel-512-worker-threads.py`: 512 threads, as on iOS, and room for the events of all of them |
| `agent-sim test` installs and launches an app that hosts unit tests, and no test starts: nothing is printed until x86Sim's limit of 30 minutes a target (issue #73). Only with x86Sim's own translator (`AGENT_SIM_PATCH_X86SIM=0`, or a setup that could not build the patched one) | `phone.sh` gave every process agent-sim's library through `DYLD_INSERT_LIBRARIES` in x86Sim's per-program environment. A test launch brings a list of its own, with `libXCTestBundleInject.dylib`, which loads the test bundle into the app. x86Sim 0.8.1's translator passes the app both, and the last one counts: agent-sim's. The patched translator takes the launch's | `phone.sh` writes its list under the name the phone's own list has there (`X86SIM_A64_DYLD_INSERT_LIBRARIES`), which one from a launch replaces. Hosted XCTest and Swift Testing tests run with either translator; a phone takes the change when it is started again |
| `agent-sim clipboard` (read) timed out and left SpringBoard hung until the phone was restarted | The hook read `UIPasteboard.generalPasteboard.string` on SpringBoard's main queue; iOS's paste authorization needs that same queue. Seen on iOS 27.2 with x86Sim 0.5.3 even when agent-sim had set the text itself (the read hung SpringBoard each time) | The hook answers `unsupported` without touching the pasteboard, so an older `agent-sim` cannot hang a phone with the new hook. `clipboard` reads it through x86Sim's `pbpaste` (0.6 and later) and, on older releases, says so at once; `clipboard TEXT` sets it through SpringBoard |
| On a Boat VM that was stopped and resumed no phone starts ("shows no frame after 3 minutes"), and setup's pre-translation ends with `only 0 of 115 chunks finished` (`Failed to bind socket: Invalid cross-device link`, `Address already in use`) | While Boat fetches the files (8 to 12 minutes measured) the home is on FUSE (`ascii-lazyfs`), on which Linux mounts no overlay. Darling falls back to fuse-overlayfs, where its server cannot make its socket, and records that in the prefix, so the pre-translation failed afterwards too. The same with x86Sim's own darlingserver | `phone.sh` and `setup-vm.sh` wait for the files and make such a prefix anew (`scripts/prefix-fs.sh`). `~/.cache/x86sim`, with the pre-translated image, did not come back after a resume: run `agent-sim setup` again |
| `agent-sim setup` stops while it builds Darling's server: `could not read Username for 'https://github.com'`, `repository 'https://github.com/x86sim/darling-....git/' not found`, or a prompt for a GitHub username (issues #71 and #72) | x86Sim 0.8.1's Darling names about 160 submodules under the x86sim organization, and most of those repositories are no longer public (140 of 158 in December 2026). GitHub answers for a missing repository as for a private one, so git asks for a login; no account has access | `scripts/patch-x86sim.sh` fetches only the four repositories the server is built from and builds it alone (`patches/x86sim/darlingserver`): 70 MB instead of 6 GB, under a minute. git never asks for a login during setup |
| `agent-sim test` stops with `llvm-lipo is needed to thin ... (install llvm)`, also after `apt install llvm` | XCTest's frameworks in an Xcode are universal (arm64 and x86_64) and x86Sim makes an arm64-only copy of them with LLVM's lipo. Ubuntu 24.04's `llvm` calls that program `llvm-lipo-18`, which x86Sim does not look for | `patches/x86sim/0031-cli-thin-xctest-frameworks-without-llvm.patch`: the test runner makes the copy itself and needs no other program |
| A launch argument with a space in it, `-Flag YES` on one line of a scheme or a test plan, has no effect in `agent-sim test` | The `.xctestrun` keeps it as one entry, and Xcode splits it into two arguments when it launches the app that hosts the tests. x86Sim passed it on as one, which `UserDefaults` does not read | `patches/x86sim/0033-cli-split-launch-arguments-as-xcode-does.patch`: the test runner splits each entry into words, as a shell does. The arguments of the app a UI test launches (`UITargetAppCommandLineArguments`) are still passed on whole, as in later x86Sim versions |
| With a newer x86Sim (`X86SIM_VERSION=0.18.0`), `agent-sim setup` stopped at the runtime download (`runtime-fetch.py`) and `agent-sim up` at the boot (`cli/libexec/arm64/boot-a64.sh: No such file or directory`) (issue #73) | x86Sim 0.10.2 replaced the Python and shell scripts agent-sim calls (runtime download, boot, memory watcher, test runner) with its own command line. 0.9.0 to 0.13.2 also took touches only through a part of Xcode, whose download needs an Apple account | agent-sim stays on 0.8.1 and brings later fixes over to it (`patches/x86sim`). A newer release in `X86SIM_VERSION` is refused by the first command, before anything is downloaded, and one that is merely installed is not used. An older one that is installed keeps working |
| With more than one tab in Safari the phone used 2 to 3 cores for good, although nobody used it | With accessibility on, WebKit asks a page for its place on the screen after every commit of its layers. For a tab nobody sees that wakes its sleeping process, which draws what it had put off, commits, and is asked again. A page that owes a commit when it goes to sleep keeps a 60 Hz timer running in Safari, too | the accessibility hook leaves both out for web views that are in no window or whose process is not in the foreground (`leave_unseen_pages_alone` in `hooks/ax.c`): 0.5 cores with three tabs instead of 2.9 |

## Open

### An app's timers are late on a phone nobody uses

A phone nobody has used for a minute is paused (README, "A phone nobody uses"), and while it is, nothing in it runs: a
countdown, a poll every few minutes, a local notification or an alarm waits for the next command, and then all that ran
out fires at once. It is what a locked phone does to an app in front, except that on a real phone the system itself still
rings an alarm or shows a notification on time. A server that expects an answer to its pings may end the connection
meanwhile; the app sees that when the phone wakes. `AGENT_SIM_PAUSE_AFTER=0 agent-sim up` keeps the phone awake;
`agent-sim wait` does for as long as it waits.

What decides that nobody uses the phone does not see everything. An app that talks over UDP (QUIC, a call) without using
a fifth of a core counts as idle. The other way round, an app that never stops drawing (a game) keeps the phone awake,
and so does a web page that has played a sound, until it is closed: its CPU time or its open audio stream looks like an
app at work.

### Running two x86Sim versions side by side

x86Sim keeps its shared symlinks (`cli`, `host`, `darling-prefix`...) in its data directory pointing at the version that
ran last, so two versions must not share one data directory (`X86SIM_DATA`, `X86SIM_CACHE`). A phone killed while Darling's
system mode is setting up its overlay can leave a root-owned `fuse-overlayfs` in the phone's systemd unit, and the next
start then fails with "already loaded"; `sudo pkill fuse-overlayfs` and `systemctl --user reset-failed` clear it.

### Safari can stay frozen with its main thread suspended (probably fixed)

Seen once in about 150 navigations and Safari launches, on an earlier version: Safari stopped answering (`snapshot` said
"not answering yet", `launch` got no reply), with no CPU use. Its main thread was parked in x86Sim's thread-suspend
handler (signal 34 blocked on that thread alone, waiting on darlingserver) while every other thread ran, so a suspend's
matching resume was lost. Safari's JavaScriptCore stops and resumes the main thread for garbage collection
(`thread_suspend`, `thread_get_state`, `thread_resume`, microseconds apart).

One cause of exactly this is found and fixed (x86Sim's fe0cf6a, in
`patches/x86sim/0024-darlingserver-fixes-from-x86sim-2026-12-21.patch`): `thread_suspend` waited until the call the
stopped thread was in returned. When that call had just been woken and went on to wait for something else, such as the
reply of a thread that was already stopped, the suspender waited with it, for good, and the resume never came. A test
that keeps stopping and resuming the threads of processes full of Mach calls got through 0 to 3,000 calls in 10 s before
and gets through 32,000 to 40,000 now. Whether that is what froze Safari is not proven, since it was never reproduced on
demand. If it happens again: reloading does not help, because Safari itself is stuck;
`agent-sim terminate com.apple.mobilesafari`, then `agent-sim open <url>`, does.

### The phone can stop all at once (Darling's server exits)

Every app and service freezes and no new frame is drawn (the stream and `record` show a still picture, `snapshot` and
`launch` time out, the touch socket refuses connections); every process's x86Sim log ends in `native abort()` with no
frames after it. Darling's server process has exited. One cause is found and fixed: with eight or more phones on 8
cores it happened in most sessions, and two cores showed darlingserver freeing the microthread stack a signal's
interrupt was still being handled on, then running on another thread's frames
(`patches/x86sim/0004-darlingserver-keep-the-interrupt-handlers-stack.patch`; docs/BENCHMARKS.md). Before that it had
been seen twice in about six hours of heavy use of one phone, with nothing in the server's log; whether that was the
same cause is not known. More ways for the server to end or to stop answering are fixed by
`patches/x86sim/0024-darlingserver-fixes-from-x86sim-2026-12-21.patch`, among them the memory that each app's exit left
behind. When it happens anyway, the phone's watchdog (`agent-sim watch`) restarts the phone in about
45 s, `agent-sim status` says it is recovering, and touches wait for it; with `AGENT_SIM_WATCH=0`, `agent-sim status`
reports the phone as crashed and `agent-sim up` brings it back.

### A screen that never stops moving is drawn twice a second while nobody looks

Not a fault, but it can surprise. Once the screen has moved for ten seconds and nobody has looked for as long (no
screenshot, snapshot, action, browser viewer, recording or test run of agent-sim's), the phone draws two frames a
second (`hooks/frames.c`): a spinner or an animated page otherwise costs more than a core until the phone is paused
after a minute without use, and for as long as it is open where an app at work keeps the phone from that. The apps go
on meanwhile: an animation is where it would have been when somebody looks again, and a web page still gets its
animation frames. A tool that touches the phone without asking for frames (the ring's `want_ns`) sees the answer up to
half a second later. `AGENT_SIM_UNWATCHED_FPS=0` on `agent-sim up` draws everything.

### Video does not play in Safari

A `<video>` in a web page never loads: pressing Play shows Pause, but the time stays at 0, no frame is decoded and the
length reads "indefinite" (an H.264 MP4 from a server with byte ranges, autoplay or tapped; giving WebKit's GPU process
Metal through `X86SIM_METAL` did not change it). Video outside the browser plays: the same file added with
`x86sim addmedia` plays in Photos at about 27 of its 30 fps. So the gap is in WebKit's media path (its GPU process),
not in decoding. Not investigated further yet. (YouTube asks a datacenter IP to sign in first, so it is no test.)

### `snapshot` is slow while the phone is busy

Once the phone has settled, a snapshot takes 30 to 50 ms on the home screen, in Settings and in a list of 1000 rows, and
about 80 ms on a long web page (Zen 5). An app reads its elements on its main thread, so one that is still starting, or a
page that loads, answers when that thread gets to it: right after a boot the phone keeps every core busy (load 10-12 on
8 vCPUs), and that takes seconds. The first snapshot of an app also translates its accessibility code (0.2-0.4 s). While
a page slides in, an app answers when it has arrived, since nothing on it can be tapped before that; it waits for that
2 s at most, and once for each move.
`snapshot` waits up to 3 s for an app, 5 s for SpringBoard and 8 s for web content, and up to 10 s for an app or
SpringBoard that is at work on something else (it answers when that is done); the first line then says that the app is
"not answering yet".

### A tap can miss what moves without a page change

While a page slides in, iOS says so, and `snapshot` waits for it. It does not wait for other moves. In Settings' search,
"close" rides up to its place above the software keyboard, which takes up to half a second, and a tap at a place read
on the way lands on the keyboard. A new tab in Safari can be read a moment before Safari shows the page, which gets no
touches until then. Both happen when the phone is busy. When a tap did nothing, `snapshot` and tap again.

### A pre-translation pass can fail

`x86sim aot update` sometimes stops with "constant pool conflict" on one library (seen on SpringBoard after training
runs from several phones). The image already built stays in use, so the phone runs; that library's newly hot code is
translated as it runs instead. setup-vm.sh carries on with a warning.

### Siri does not open

Neither the Siri app (`com.apple.SiriApp`; launching it returns no process) nor the Siri button brings up Siri's UI,
with agent-sim's services or x86Sim's standard list: assistantd starts, but the UI (`com.apple.campo`, which
RunningBoard should start on the Siri request) never does.

So a phone does not download Siri's data either. iOS fetches it by itself on a phone's first boot (language
understanding, speech, Spotlight's sentence parser: 400 MB, 870 on disk), and every copy of the phone carries it.
`phone.sh` names a server that does not answer for these four kinds of asset, in the preferences iOS's asset daemon
reads (`com.apple.MobileAsset`). `AGENT_SIM_SIRI_ASSETS=1 agent-sim up` lets them come. A phone that has them keeps
them until it is erased.

### Maps shows no map tiles

The map data comes from a Mac and is not part of the iOS runtime (x86Sim limitation).
