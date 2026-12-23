# Hooks

Small libraries agent-sim loads into the phone's own processes to fix behavior that differs from a device. They are
built for the iOS simulator from plain C against the Objective-C runtime, so a Mac with Xcode's command line tools
builds them without an iOS SDK: `hooks/build.sh` compiles for arm64 macOS, marks the result as an iOS-simulator
binary (`retag.py`) and signs it ad hoc. The built copies are checked in under `prebuilt/` so a Linux machine needs
no Mac; CI rebuilds them on every change and keeps them as the run's artifact `hooks`. The same script builds
`bench/fixture`, the app `bench/snapshot` measures on.

| Library | Loaded into | What it does |
|---|---|---|
| `libagentsim-springboard.dylib` | SpringBoard | Cancels an alert whose poster died, and a permission prompt whose app quit (Darling loses the dead-name notifications SpringBoard and tccd wait for; see `docs/KNOWN_ISSUES.md`) |
| `libagentsim-ax.dylib` | Every process with UIKit (apps, SpringBoard) and WebKit's WebContent | Reads the screen for `agent-sim snapshot`: a process asked with SIGUSR2 writes its visible accessibility elements to `tmp/agent-sim` in the phone's data directory and wakes the command that waits for them; it also fills text fields and sets the pasteboard |

`scripts/phone.sh` loads them through x86Sim's per-program environment file (`AGENT_SIM_HOOKS=0` turns them off,
`AGENT_SIM_HOOK_LOG=1` logs to `/tmp/agent-sim-springboard.log`).
