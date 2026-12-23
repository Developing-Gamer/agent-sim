---
name: agent-sim
description: Test and drive iOS apps in an iOS simulator on a Linux machine with the agent-sim CLI. Use when asked to run, test, check or demo an iOS app (.ipa or simulator .app), reproduce an iOS bug, or look at an iOS screen, and the machine is Linux with agent-sim installed.
---

# agent-sim

`agent-sim` runs Apple's iOS simulator runtime on Linux (through x86Sim) and drives it from the command line.
Every command takes `--device NAME` (default `p`, or `$AGENT_SIM_DEVICE`).

## The loop

1. `agent-sim status`: is a phone running? If it is stopped, `agent-sim up` (15-40 s); if it is starting, ask again in
   a few seconds (`up` would start it over).
2. `agent-sim install path/to/App.ipa` (or a simulator `.app`, a `.tar.gz` or `.zip` holding one such as an EAS Build artifact, or an http(s) URL of any of these), then `agent-sim launch <bundle id>` (add `--env KEY=VALUE` and `-- -arg value` to pass environment variables and launch arguments).
   It returns when the app is on screen and answers, and fails when the app dies while it starts.
   `agent-sim apps` lists installed apps and their bundle ids.
3. `agent-sim snapshot`: read the screen. One element per line:
   `@e4 button "Sign in" id="login.submit" (201,640)`: reference, role, label, value/id, and the point a tap
   activates it at (its middle, or its switch in a row that has one). `focused` marks the text field that has the
   cursor. While a sheet or alert is up, only it is listed.
4. Act:
   - `agent-sim tap @e4` (reference from the last snapshot; the tap goes to where that element is by now, and fails when
     it is gone), `agent-sim tap "Sign in"` (text), `agent-sim tap 201 640` (screen points). An element behind a bar or
     the keyboard is scrolled out from there first
   - `agent-sim type "me@example.com" --into "Email"`: into that field (its label, placeholder or `@e3`), the way
     the app's own input does it, which is quicker and does not depend on the keyboard; `--replace` replaces what it
     holds. Without `--into`, tap the field first; `\n` presses Return
   - `agent-sim key return` (or `tab`, `escape`, `backspace`, an arrow, a character); `--down`/`--up` hold a key
   - `agent-sim scroll down` (shows what is below), `agent-sim swipe x1 y1 x2 y2`
   - `agent-sim press home` (`--ms 800` holds it); `agent-sim press unlock` opens a locked phone
   - `agent-sim open https://example.com` or a deep link
5. `agent-sim wait "Welcome" --timeout 20` instead of sleeping; `--gone` waits for something to disappear, and
   `agent-sim wait` with no text waits until the screen stops moving (an animation, a page loading). A phone nobody
   uses is paused after a minute and wakes with the next command, so an app's own timers stand still during a long
   `sleep` but not during a `wait`.
6. Snapshot again after every action. `agent-sim snapshot --diff` prints only what changed since the last snapshot it
   printed (`+` new, `~` changed, `moved by`, `gone`), and an element keeps its reference: `@e4` is the same button as
   before. Without `--diff` references begin at `@e1` again. A command that reads or touches the screen first waits
   until what the one before it set off is over, so do both in one call:
   `agent-sim tap "Sign in" && agent-sim snapshot --diff` shows what the tap did. (A response from a server may take
   longer: `agent-sim wait TEXT`.)

## Tips

- Prefer `snapshot` over `screenshot`. To check visual details, `screenshot -o screen.jpg --scale 1` is a small JPEG
  whose pixels are screen points: a quarter of the pixels, so fewer tokens to look at. Add `--region X,Y,W,H` for a part
  of the screen, and use `screenshot -o screen.png`, at full size, for fine print or to show a human.
- System alerts (permission prompts) appear first in the snapshot; answer them with `tap "Allow"` or
  `tap "Don't Allow"`.
- A tap on an element that does not react: check it is not `disabled` in the snapshot, or scroll it into view.
- App Store downloads are encrypted and cannot be installed; use an Ad Hoc / Development export or a simulator
  build.
- To give an app documents to open, `agent-sim files push report.pdf --to Inbox` copies them into the Files app's
  On My iPhone (`files ls`, `files rm` to check and clean up); then pick them in the app's document picker.
- `agent-sim pool take --wait 600 --pid $$` hands out an already booted phone when several agents share a machine
  (waiting its turn; held until that process exits); give it back with `agent-sim pool release NAME`, which resets it.
- `agent-sim screenshot --compare baseline.png --diff diff.png` checks for a visual change (exit 1 on a mismatch);
  `agent-sim env --appearance light --status-bar-time 9:41` first makes the screen repeatable.
- `agent-sim artifacts collect DIR --bundle-id ID` saves the screen, its text, the app's logs and the phone's state
  when reporting a bug.
- As an MCP server (`agent-sim mcp`) the same commands are tools, and actions return the next snapshot (when it lists
  the same elements, only those that changed).

## A real Mac (when Xcode or Apple's own Simulator is needed)

If `agent-sim mac status` lists a Mac (docs/MAC.md), it is a real macOS 26 VM on this machine:

- `agent-sim mac -m NAME up` boots it and waits for SSH; `agent-sim mac -m NAME ssh 'xcodebuild -version'` runs
  commands there (passwordless sudo).
- Its screen: `agent-sim mac -m NAME snapshot` (OCR text with `@e` references), `click @e3` or `click "Terminal"`,
  `type "text\n"`, `key cmd+space`, `screenshot -o mac.png`.
- With Xcode installed, `agent-sim mac -m NAME sims pool 2` boots simulators, and every phone command takes
  `-d 'mac:NAME/agent-sim 1'` to act on Apple's Simulator there instead of an x86Sim phone.
- `agent-sim mac install` and `agent-sim mac xcode` accept Apple's licenses for macOS and Xcode, so the first time they
  ask for a confirmation. Ask your user to confirm it; don't pass `--accept-apple-licenses` for them.
