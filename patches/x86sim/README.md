# Fixes to x86Sim

Patches against x86Sim's tagged source (currently `v0.8.1`), built and installed by `scripts/patch-x86sim.sh`
(`scripts/setup-vm.sh` runs it unless `AGENT_SIM_PATCH_X86SIM=0`). They change x86Sim's code, so they are under
x86Sim's license, GPL-3.0-or-later. A patch named `NNNN-darlingserver-*.patch` changes Darling's server, the process
that carries every Mach call of a phone (`external/darling/src/external/darlingserver` in x86Sim's tree, paths in the
patch relative to it); the others change x86Sim's ARM translator (`linux/arm64jit`).

`patch-x86sim.sh` applies each patch on its own. A patch that the x86Sim release already contains, or that no longer
matches because that code changed, is skipped with a note, and when none apply x86Sim's own file is used. A newer
x86Sim release therefore never breaks setup. The translator is rebuilt from x86Sim's source and dynarmic; the server
from x86Sim's Darling (about 6 GB with its submodules; only the `darlingserver` target is built). Each replaced file is
kept next to it as `<name>.orig`, and `patch-x86sim.sh restore` puts them back.

| Patch | In x86Sim v0.8.1 |
|---|---|
| `0001-guest-stacks-of-new-threads.patch` | this code was rewritten (a `g_stacks` table the creating thread waits on, in `linux/arm64jit/handlers.cpp`); web workers work on an unpatched v0.8.1, and the patch no longer applies |
| `0002-keep-the-fault-handler-after-guest-sigaction.patch` | fixed in x86Sim ([6433b48](https://github.com/x86sim/x86sim/commit/6433b48)); no longer applies to v0.8.1 |
| `0003-release-unused-reservation-tails.patch` | in x86Sim since v0.7.0; no longer applies to v0.8.1 |
| `0004-darlingserver-keep-the-interrupt-handlers-stack.patch` | applies |
| `0005`, `0006`, `0007` | fixes x86Sim made after v0.8.1, taken back to it (below) |

| Patch | What it fixes |
|---|---|
| `0001-guest-stacks-of-new-threads.patch` | Every page that starts a web worker or service worker crashed ("A problem repeatedly occurred"). WebKit reads a new thread's stack bounds from the thread that created it, `pthread_get_stackaddr_np(child)`; x86Sim answered correctly only for the calling thread and otherwise described the native stack, which guest code never runs on, so JavaScriptCore's worker VM failed its `StackBounds::contains` check. The creating thread now maps the child's guest stack and records it under the child's handle. |
| `0002-keep-the-fault-handler-after-guest-sigaction.patch` | An app that installs a `SIGSEGV` handler (any crash reporter) slowed to a crawl; News never drew. Darling's `sigaction` put its own handler on the Linux signal in place of x86Sim's, so the translator's routine faults (a Swift tagged pointer is a non-canonical address on x86-64) each took a darlingserver round trip of about 1.4 ms instead of a few microseconds. x86Sim's handler, which also delivers real faults to the app's handler, is put back after every such `sigaction`. |
| `0003-release-unused-reservation-tails.patch` | Long-running Metal sessions eventually crashed `metalhostd` (`gheap: large allocation failed (reserve 0, errno 17)`), taking down `backboardd` and `SpringBoard`. `reserve_aligned()` passed `size + align` to `reserve_low()` (which rounds up to 16 KB) but trimmed only to `r + size + align`, leaking a 4–12 KB `PROT_NONE` VMA on every non-16K mapping until `[12 GB, 63 GB)` was fragmented with fenceposts. |
| `0004-darlingserver-keep-the-interrupt-handlers-stack.patch` | With eight or more phones on 8 cores, a phone stopped all at once in most sessions: darlingserver died of a `SIGSEGV` (in its log: `fatal signal 11`, at a different place each time: a jump into the heap, a `std::function` call through a path string, a `std::ostringstream` built in garbage), then every process of the phone aborted with `native abort() ... native frames:` and nothing after it, backboardd included, so the phone drew no new frame and its touch socket refused connections. Two cores showed the cause. A thread waiting in a Mach call with a continuation (`mach_msg` receive) gets a signal (a `thread_suspend`, which Darling delivers as `SIGRTMIN`; JavaScriptCore's garbage collector suspends threads this way); the server handles the interrupt on a new microthread stack and runs the interrupted continuation from the handler's frame there. When that continuation blocks again with a new continuation (under load the message has not come yet), `doWork` freed the thread's current stack, which was the handler's stack, still holding the frame and `_syscallReturnHereDuringInterrupt` that the new continuation's syscall return jumps back to. Another thread took the stack from the pool, and the jump back ran on its frames. The interrupt now keeps the handler's stack until execution is back on it, then frees the continuation's stack instead. |
| `0005-task-dyld-info.patch` | An app that asked `task_info(TASK_DYLD_INFO)` about itself got Darling's x86_64 dyld instead of the simulator's and crashed reading it (x86Sim [#166](https://github.com/x86sim/x86sim/issues/166), reported on 0.8.1). From x86Sim 455cbad7 and 4cc27e70. |
| `0006-free-ool-without-reading-maps.patch` | Every free of a received out-of-line Mach buffer read `/proc/self/maps`, thousands of lines in a translated process, with the memory lock held. x86Sim measured round trips carrying such data going from 271-305 to 111-126 us. From x86Sim 436b427d, except that a range with more than 64 mappings is still checked in full. |
| `0007-darlingserver-close-a-failing-kqueue-channel.patch` | A bad message on one kqueue channel ended darlingserver, and with it every process of the phone. The channel is now closed. From x86Sim's darlingserver f675c64. |

After the translator changes, the pre-translated runtime image no longer matches it and is rebuilt
(`x86sim aot update`, which `setup-vm.sh` runs after patching). A new darlingserver needs no rebuild; running phones
keep the old one until they restart.
