# Hooks

Small libraries agent-sim loads into the phone's own processes to fix behavior that differs from a device. They are
built for the iOS simulator from plain C against the Objective-C runtime, so a Mac with Xcode's command line tools
builds them without an iOS SDK: `hooks/build.sh` compiles for arm64 macOS, marks the result as an iOS-simulator
binary (`retag.py`) and signs it ad hoc. The built copies are checked in under `prebuilt/` so a Linux machine needs
no Mac; CI rebuilds them on every change and keeps them as the run's artifact `hooks`. The same script builds
`bench/fixture`, the app `bench/snapshot` measures on. One library is for Linux, for the process that draws the
phone; on Linux `hooks/build.sh` builds that one (it needs a C compiler and the Vulkan headers, `libvulkan-dev`).

| Library | Loaded into | What it does |
|---|---|---|
| `libagentsim-springboard.dylib` | SpringBoard | Cancels an alert whose poster died, and a permission prompt whose app quit (iOS keeps such a prompt, where it would lie over the next app; see `docs/KNOWN_ISSUES.md`). It also starts the pasteboard's and the keyboard's daemon ten seconds after SpringBoard, so that no app's first text field has to wait for them |
| `libagentsim-ax.dylib` | Every process with UIKit (apps, SpringBoard) and WebKit's WebContent | Reads the screen for `agent-sim snapshot`: a process asked with SIGUSR2 writes its visible accessibility elements to `tmp/agent-sim` in the phone's data directory and wakes the command that waits for them (an app does so when no page slides in or out any more, SpringBoard when no app is opening or being left; they wait 2 s for that at most); it says whether a touch gets to an element or to a bar or the keyboard that lies over it, and scrolls the element out from there; it also fills text fields (a web page's, too), keeps a key that was let go from repeating, and sets the pasteboard |
| `libagentsim-frames.dylib` | backboardd | Once nobody has looked for ten seconds (no reader of the frames, no snapshot, no test run), a screen that has moved for as long is drawn twice a second instead of as fast as it goes: a spinner cost more than a core. A reader is told to wait for the frame after a pause |
| `libagentsim-vkwait.so` | mtlvk (Linux) | A Vulkan layer: on Mesa's CPU driver, mtlvk's completion thread sleeps while a frame is drawn. Mesa's wait for any of several semaphores spins, which cost about as much CPU as all the rest of mtlvk. `vkwait_test.c` checks it |

`scripts/phone.sh` loads the dylibs through x86Sim's per-program environment file (`AGENT_SIM_HOOKS=0` turns them off,
`AGENT_SIM_UNWATCHED_FPS=0` the one for backboardd; `AGENT_SIM_HOOK_LOG=1` logs to `/tmp/agent-sim-springboard.log`),
and the Vulkan layer through the Vulkan loader's variables (`AGENT_SIM_VKWAIT=0` turns it off).
