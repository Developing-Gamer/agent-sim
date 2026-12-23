# agent-device clients

[agent-device](https://github.com/callstack/agent-device) drives phones from a command line, a Node library or an MCP
server, and can do so on another machine over HTTP. `agent-sim serve-rpc` answers that protocol, so a script or an
agent written for agent-device runs on agent-sim's phones: the client stays as it is and gets two environment
variables.

For a new agent `agent-sim mcp` is the shorter way: nothing sits in between, and an action answers with the screen
that follows.

## Try it

On the Linux machine:

```sh
agent-sim up          # first: the client gives a command 90 s, and a boot can take most of that
agent-sim serve-rpc
```

It prints what the client needs. The token is made up at each start; give your own (16 or more letters and digits) in
`AGENT_SIM_TOKEN` to keep it.

```
agent-sim: serving agent-device clients at http://127.0.0.1:7980
  export AGENT_DEVICE_DAEMON_BASE_URL=http://127.0.0.1:7980
  export AGENT_DEVICE_DAEMON_AUTH_TOKEN=<token>
```

In another shell, after those two `export` lines (agent-device needs Node 22.12 or later):

```sh
npm install -g agent-device
agent-device install Demo ./Demo.app          # uploaded from where the client runs; an .ipa works too
agent-device open Demo
agent-device snapshot -i
agent-device fill 'id="email"' me@example.com
agent-device fill 'id="password"' hunter22
agent-device press 'label="Sign in"'
agent-device wait text "Welcome" 10000
agent-device screenshot ./welcome.png         # saved where the client runs
agent-device close
```

From another machine, forward the port and set the same two variables there:

```sh
ssh -N -L 7980:127.0.0.1:7980 my-linux-vm
```

## What is served

| Commands | Notes |
|---|---|
| `devices`, `boot`, `shutdown`, `capabilities`, `apps` | every phone of the machine except the pool's and saved ones |
| `install`, `reinstall`, `uninstall` | an `.app`, or an `.ipa`, `.zip` or `.tar.gz` that holds one; device builds are converted |
| `open`, `close`, `session list` | an app by name or bundle id, a link, or both; `--relaunch`, `--launch-args` |
| `snapshot`, `screenshot` | `--pixel-density` up to what the phone draws (2), `--scale`, `--crop-on` |
| `press`, `click`, `longpress`, `fill`, `type`, `focus` | by ref, selector or point (`focus`: a point); `--settle`, `--verify`, `--count`, `--double-tap`, `--delay-ms` |
| `scroll`, `swipe`, `gesture pan\|fling\|swipe\|pinch` | `scroll` also to `top` and `bottom`, `--until` a selector, and `refresh`; `gesture swipe right-edge` goes back |
| `wait`, `is`, `get`, `find` | a time, a text, a ref, a selector, `absent`, `stable` |
| `back`, `home`, `app-switcher`, `lock-screen`, `orientation` | `back` presses the bar's back button, else swipes from the edge |
| `keyboard enter\|press`, `hardware-button`, `clipboard` | keys but `home`, `end`, `page-up`, `page-down` and `forward-delete`; the volume and power buttons |
| `push`, `settings` | `appearance light\|dark`, `location`, `permission` (not `notifications`) |

What is not served says so by name (`UNSUPPORTED_OPERATION`), and so does an option: none is left out silently.

- `replay`, `test`, `batch` and Maestro flows. agent-device runs them inside its own daemon, which is what agent-sim
  stands in for here: their steps have to be sent one by one.
- `record`, `logs`, `network`, `perf`, `alert`, installing from a URL, and leases (`agent-device connect`). On the machine
  itself there are `agent-sim record`, `logs`, `install URL` and `pool`.
- `snapshot --scope`, `--diff` and `--actions`, `screenshot --overlay-refs`, and selectors by `checked` or `focused`.

## Where it differs from a Mac

- `--device` takes the name of an agent-sim phone (`p`) or its UDID, not a model such as "iPhone 17 Pro". Without it a
  session gets the phone the server was started for (`agent-sim -d NAME serve-rpc`), or another one that runs and is
  free.
- A phone belongs to one session at a time, until its `close`. `agent-device session list` shows a session's address,
  and `close --session ADDRESS` ends one that was left open, from any folder.
- A snapshot is a flat list of what can be reached: no containers, and nothing that is covered. `-i`, `--depth` and
  `--raw` change nothing.
- `is hidden` also passes for what is not there at all: neither is in the snapshot.
- A switch is a button with the value 0 or 1.
- `close` leaves the phone running, also when `open` started it; `close --shutdown` stops it.

## Versions

The protocol is version 3, which agent-device speaks since 0.21.40 (November 2026); a client refuses any other. Checked
with 0.22.11 and 0.21.45.

## Security

Who has the token drives the phones and installs apps on them, and apps run without a sandbox
([SECURITY.md](../SECURITY.md)): treat it as a login to the machine. Everything but `/health` needs it. The server
listens on the machine itself unless `--listen` says otherwise. It speaks plain HTTP, on which a token and all that is
typed can be read on the way, so the client refuses to send its token that way to another host: use the tunnel above,
or a proxy with TLS. A caller cannot name a file of the machine: an upload and a screenshot are known by random ids. An
upload is good for one install, a screenshot can be fetched for 15 minutes.
