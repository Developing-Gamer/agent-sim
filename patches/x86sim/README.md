# Fixes to x86Sim

Patches against x86Sim's tagged source (currently `v0.8.1`), built and installed by `scripts/patch-x86sim.sh`
(`scripts/setup-vm.sh` runs it unless `AGENT_SIM_PATCH_X86SIM=0`). They change x86Sim's code, so they are under
x86Sim's license, GPL-3.0-or-later. A patch named `NNNN-darlingserver-*.patch` changes Darling's server, the process
that carries every Mach call of a phone (`external/darling/src/external/darlingserver` in x86Sim's tree, paths in the
patch relative to it); one named `NNNN-cli-*.patch` changes x86Sim's own scripts (`cli/` in its tree), patched in place
where x86Sim is installed; the others change x86Sim's ARM translator (`linux/arm64jit`). `dynarmic.commit` names the
dynarmic commit the translator builds against when the patches need a newer one than the release's.

`patch-x86sim.sh` applies each patch on its own. A patch that the x86Sim release already contains, or that no longer
matches because that code changed, is skipped with a note, and when none apply x86Sim's own file is used, so a patch
never stops setup. Which releases agent-sim can run is in `scripts/x86sim-version.sh`: the default and older ones, not
newer ones. The translator is rebuilt from x86Sim's source and dynarmic, the server
from the parts of x86Sim's Darling it uses. Each replaced file is kept next to it as `<name>.orig`, and
`patch-x86sim.sh restore` puts them back. x86Sim's scripts are made from that copy at every run, each patch in the order
of its number, so one can build on another.

`darlingserver/CMakeLists.txt` builds the server without the rest of Darling. Darling's own build wants all of its about
160 submodules (6 GB), and the pins of x86Sim 0.8.1 name copies under the x86sim organization, most of which are no
longer public. The server needs its own repository, libsimple from Darling's tree, and MIG (`bootstrap_cmds`) with the
headers MIG includes from xnu and libpthread; those three repositories are darlinghq's, which have the same commits.
That is a 70 MB fetch and a build of under a minute on 8 cores (Zen 5), with the flags of Darling's own build.

| Patch | In x86Sim v0.8.1 |
|---|---|
| `0001-guest-stacks-of-new-threads.patch` | this code was rewritten (a `g_stacks` table the creating thread waits on, in `linux/arm64jit/handlers.cpp`); web workers work on an unpatched v0.8.1, and the patch no longer applies |
| `0002-keep-the-fault-handler-after-guest-sigaction.patch` | fixed in x86Sim ([6433b48](https://github.com/x86sim/x86sim/commit/6433b48)); no longer applies to v0.8.1 |
| `0003-release-unused-reservation-tails.patch` | in x86Sim since v0.7.0; no longer applies to v0.8.1 |
| `0004-darlingserver-keep-the-interrupt-handlers-stack.patch` | applies |
| `0007` to `0011`, `0014`, `0016`, `0033` | fixes x86Sim made after v0.8.1, taken back to it (below) |
| `0031-cli-thin-xctest-frameworks-without-llvm.patch` | not in x86Sim: its test runner, up to v0.18.0, asks for LLVM's lipo |

| Patch | What it fixes |
|---|---|
| `0001-guest-stacks-of-new-threads.patch` | Every page that starts a web worker or service worker crashed ("A problem repeatedly occurred"). WebKit reads a new thread's stack bounds from the thread that created it, `pthread_get_stackaddr_np(child)`; x86Sim answered correctly only for the calling thread and otherwise described the native stack, which guest code never runs on, so JavaScriptCore's worker VM failed its `StackBounds::contains` check. The creating thread now maps the child's guest stack and records it under the child's handle. |
| `0002-keep-the-fault-handler-after-guest-sigaction.patch` | An app that installs a `SIGSEGV` handler (any crash reporter) slowed to a crawl; News never drew. Darling's `sigaction` put its own handler on the Linux signal in place of x86Sim's, so the translator's routine faults (a Swift tagged pointer is a non-canonical address on x86-64) each took a darlingserver round trip of about 1.4 ms instead of a few microseconds. x86Sim's handler, which also delivers real faults to the app's handler, is put back after every such `sigaction`. |
| `0003-release-unused-reservation-tails.patch` | Long-running Metal sessions eventually crashed `metalhostd` (`gheap: large allocation failed (reserve 0, errno 17)`), taking down `backboardd` and `SpringBoard`. `reserve_aligned()` passed `size + align` to `reserve_low()` (which rounds up to 16 KB) but trimmed only to `r + size + align`, leaking a 4–12 KB `PROT_NONE` VMA on every non-16K mapping until `[12 GB, 63 GB)` was fragmented with fenceposts. |
| `0004-darlingserver-keep-the-interrupt-handlers-stack.patch` | With eight or more phones on 8 cores, a phone stopped all at once in most sessions: darlingserver died of a `SIGSEGV` (in its log: `fatal signal 11`, at a different place each time: a jump into the heap, a `std::function` call through a path string, a `std::ostringstream` built in garbage), then every process of the phone aborted with `native abort() ... native frames:` and nothing after it, backboardd included, so the phone drew no new frame and its touch socket refused connections. Two cores showed the cause. A thread waiting in a Mach call with a continuation (`mach_msg` receive) gets a signal (a `thread_suspend`, which Darling delivers as `SIGRTMIN`; JavaScriptCore's garbage collector suspends threads this way); the server handles the interrupt on a new microthread stack and runs the interrupted continuation from the handler's frame there. When that continuation blocks again with a new continuation (under load the message has not come yet), `doWork` freed the thread's current stack, which was the handler's stack, still holding the frame and `_syscallReturnHereDuringInterrupt` that the new continuation's syscall return jumps back to. Another thread took the stack from the pool, and the jump back ran on its frames. The interrupt now keeps the handler's stack until execution is back on it, then frees the continuation's stack instead. |
| `0007-darlingserver-close-a-failing-kqueue-channel.patch` | A bad message on one kqueue channel ended darlingserver, and with it every process of the phone. The channel is now closed. From x86Sim's darlingserver f675c64. |
| `0008-translator-from-x86sim-0.13.1.patch` | x86Sim's translator as of v0.13.1 (30 commits, codegen 0x4b, against dynarmic 2f16a399): faster translated code (dynarmic's inline dispatch probes), `thread_get_state` of another thread that keeps it alive while reading it (with 0009, a thread dying while suspended no longer hangs), a guest's own `svc #0x80`, SQRSHL/UQRSHL, guest fault handlers that switch stacks safely. It holds what were 0005 (`task_info(TASK_DYLD_INFO)` of itself answered with the simulator's dyld, x86Sim [#166](https://github.com/x86sim/x86sim/issues/166)) and 0006 (frees of received out-of-line Mach buffers without reading `/proc/self/maps`, with agent-sim's fallback for ranges of more than 64 mappings). The header lists each commit. |
| `0009-darlingserver-robustness-from-x86sim.patch` | 14 of x86Sim's darlingserver fixes up to v0.13.1, server-internal only: a call, a thread's work, kernel work or a monitor callback that throws, and a `thread_terminate` of a process's thread, end that process instead of the server (and with it the whole phone); `thread_suspend` of a dying thread ends the wait; memory entries over several mappings; two kqueue-channel races; the wait-timer lock; the server looks for the next call for up to 20 us only while calls come close together. The header lists each commit. |
| `0010-cli-boot-inner-reads-a-vanished-process.patch` | A boot stopped when a darlingserver process ended between being listed and its command line being read (`set -e`, x86Sim [#124](https://github.com/x86sim/x86sim/issues/124)). |
| `0011-cli-image-builders-wait-for-the-container.patch` | Most of the pre-translated image was missing on a fresh machine (1506 of 1721 chunks on 8 vCPUs), so phones translated that code as they ran: all builders but the first joined their Darling container before it could start programs, and ended ("Error connecting to shellspawn"). |
| `0014-cli-a-kept-phone-has-no-time-limit.patch` | A phone ended a day after its start: x86Sim ran its container under `timeout 86400` (x86Sim [#763](https://github.com/x86sim/x86sim/issues/763)). |
| `0016-cli-keep-an-app-that-is-still-launching.patch` | An app that needed more than about 110 s to show its first screen (a long `App.init`, a slow machine) was killed by x86Sim's memory watcher, `jetsam.py`, as one in the background ("no visible scene"). FrontBoard's bootstrapping assertion, which a launching app has until its first scene connects, now counts as in front, for the first 900 s of the process: an app that hangs there is still reclaimed. The watcher also waits for the answer to its own question before a kill; it took the one to the question before, which does not say whether the app is launching. From x86Sim e0e07208 ([#315](https://github.com/x86sim/x86sim/pull/315)) and 58d8b222. |
| `0031-cli-thin-xctest-frameworks-without-llvm.patch` | `agent-sim test` stopped with "llvm-lipo is needed to thin ... (install llvm)" on a machine without LLVM's tools. XCTest's frameworks in an Xcode are universal, and a test process needs them arm64 only. x86Sim's test runner now takes the arm64 part out of each file itself. |
| `0033-cli-split-launch-arguments-as-xcode-does.patch` | A launch argument that a scheme or a test plan holds as one line, `-ProbeFrench YES`, reached the app that hosts the tests as one argument with a space in it and had no effect. Xcode splits each entry of an `.xctestrun`'s `CommandLineArguments` into words when it launches; x86Sim's test runner now does too. From x86Sim 1aedebe0. |

After the translator changes, the pre-translated runtime image no longer matches it and is rebuilt
(`x86sim aot update`, which `setup-vm.sh` runs after patching). A new darlingserver needs no rebuild; running phones
keep the old one until they restart.
