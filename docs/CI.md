# agent-sim in CI

A UI test suite split across several iOS phones on one Linux machine, with a screenshot, a video and the screen's
text for every failed test attached to the job. No Mac, no GPU, no KVM: x86Sim runs Apple's simulator runtime on
ordinary x86-64 Linux.

```sh
agent-sim pool up 3
agent-sim test --xctestrun build/App.xctestrun --shards 3 --retry-failed 1 \
  --artifacts out/ --junit out/junit.xml
```

```
[pool2] Test Case '-[AppUITests.FeedTests testScroll]' passed (16.864 seconds).
[pool1] Test Case '-[AppUITests.LoginTests testWrongPassword]' failed (19.400 seconds).
agent-sim test: shard 1: pool1 died; replacing it
agent-sim test: shard 1: running again on pool3
...
shard  phone        tests  passed  failed  flaky  skipped  time
1      pool3            5       4       1      0        0   140.0s  (pool1 died; run again on pool3)
2      pool2            4       3       0      1        0    63.6s
9 tests: 7 passed, 1 failed, 1 flaky, 0 skipped; 2 shards in 140.1s (slowest 140.0s)
FAILED AppUITests/LoginTests/testWrongPassword (pool3): LoginTests.swift:10: XCTAssertEqual failed: ...
FLAKY  AppUITests/FeedTests/testRefresh: failed 1 time, then passed
```

(That output is from a run on three real phones with a stand-in for XCTest; see [What has been checked](#what-has-been-checked).)

## The machine

| | Needed |
|---|---|
| CPU | x86-64; 4 vCPUs for one phone, 8 for three (docs/BENCHMARKS.md) |
| Memory | about 2.5 GB a phone (three take 6.8 GB with KSM), plus what the runner uses |
| Disk | 32 GB free for setup, which leaves 28 GB: the iOS runtime (18 GB unpacked), its pre-translated code (6.4 GB), x86Sim and a phone; 1 to 1.5 GB for each further phone |
| OS | Ubuntu 24.04 (glibc 2.39 or newer), a systemd user session (setup turns on lingering) |
| Rights | sudo without a password, once, for packages, Darling's system install and KSM |
| Not needed | KVM, nested virtualization, a GPU, a Mac |

Phones run as systemd user services, so the job needs a real machine or VM: a self-hosted runner, a GitLab shell or
`machine` runner, a CircleCI `machine` executor. A Docker container without systemd does not work.

A booted phone that nobody has used for a minute is paused and uses no CPU, so phones booted early cost the build steps
nothing; the next command wakes them. `agent-sim test`, `record`, a viewer of `serve` and a test driver that talks to an
app keep their phone awake. A step that waits for something an app does by itself uses `agent-sim wait` instead of
`sleep`, or boots the phones with `AGENT_SIM_PAUSE_AFTER=0` in the environment, which never pauses them.

GitHub's standard hosted Linux runner (4 vCPUs, 16 GB of memory) has the CPU and memory for one phone, but its
documented disk (14 GB) is too small for the runtime; `data-dir: /mnt` points x86Sim at the larger temporary disk most
hosted images have. That has not been tried yet. A larger runner (8 vCPUs, 32 GB) or a self-hosted one is the
tested shape: an 8-vCPU, 16 GB Ubuntu 24.04 VM.

## GitHub Actions

```yaml
name: UI tests
on: [pull_request]

jobs:
  ui-tests:
    runs-on: [self-hosted, linux, x64]      # or a larger runner: 8 vCPUs, 32 GB, 100 GB disk
    timeout-minutes: 90
    steps:
      - uses: actions/checkout@v4

      # the tests, built on a Mac job (xcodebuild build-for-testing) and passed on as an artifact
      - uses: actions/download-artifact@v4
        with: { name: ui-test-build, path: build }

      - uses: Developing-Gamer/agent-sim@main
        id: sim
        with:
          phones: 3
          fidelity: compact        # 1x: several phones animating at once stay fast

      - name: Run the UI tests on three phones
        run: |
          agent-sim test --xctestrun build/App.xctestrun --shards 3 --retry-failed 1 \
            --artifacts agent-sim-artifacts --junit agent-sim-artifacts/junit.xml

      - uses: Developing-Gamer/agent-sim/cleanup@main
        if: always()
        with:
          artifacts: agent-sim-artifacts
```

The action (`action.yml`) installs agent-sim (built from the action's own checkout by default, so the binary and the
scripts always match; `agent-sim-version: latest` downloads a release instead), restores the iOS runtime, x86Sim, its
pre-translated code and the prepared phone from the Actions cache, runs the setup (which skips what the cache
restored), saves the cache before any phone boots, and boots `phones` phones as `pool1`..`poolN`.

| Input | Default | |
|---|---|---|
| `phones` | 1 | phones to boot |
| `fidelity` | fast | fast (2x), compact (1x), high (3x, every effect) |
| `agent-sim-version` | source | `source`, `latest` or a release tag |
| `x86sim-version` | 0.8.1 | a newer release does not work and is refused |
| `runtime-build` | 24B8117 | iOS 27.2 |
| `cache` | true | keep the runtime and the prepared phone in the Actions cache |
| `data-dir` | (x86Sim's) | where the runtime and phones go (X86SIM_DATA) |

| Output | |
|---|---|
| `devices` | the phones, `pool1,pool2,pool3` |
| `device` | the first one; `AGENT_SIM_DEVICE` is set to it for later steps |
| `cache-hit` | whether the runtime came from the cache |

**The cache is large.** The runtime is about 18 GB unpacked; with x86Sim, the pre-translated code and the phone the
two cache entries hold some 25 GB before compression. GitHub's default limit is 10 GB a repository, so on hosted
runners the cache needs a higher limit, or `cache: false` and a fresh download from Apple (8 GB) each run. On a
self-hosted runner the files stay on the machine between jobs and setup finds them: use `cache: false` there.

**Cleanup is a step of its own.** A composite action has no post step, so `Developing-Gamer/agent-sim/cleanup` goes
last with `if: always()`: it adds each running phone's screenshot, UI snapshot and state under `phones/`, uploads the
artifacts folder and stops the phones (`pool down`). On a self-hosted runner, stopping them matters: they keep
running otherwise.

`agent-sim test` writes its summary (the table, failed and flaky tests, links to their artifacts) to the job's page
through `$GITHUB_STEP_SUMMARY`.

The same steps are a script, [scripts/ci-action.sh](../scripts/ci-action.sh), for other CI systems:

```sh
scripts/ci-action.sh install latest     # or `source` in a checkout
scripts/ci-action.sh prepare            # x86Sim, the runtime, the base phone (re-runnable)
scripts/ci-action.sh boot 3             # pool1..pool3
# ... tests ...
scripts/ci-action.sh collect artifacts  # phones' screens and states
scripts/ci-action.sh down
scripts/ci-action.sh cache-paths        # what to cache, and the keys
```

### GitLab CI

A shell runner on an Ubuntu 24.04 VM (`tags: [agent-sim]`), where the setup stays between jobs:

```yaml
ui-tests:
  tags: [agent-sim]
  script:
    - scripts/ci-action.sh install latest
    - export PATH="$HOME/.local/bin:$PATH"
    - scripts/ci-action.sh prepare
    - scripts/ci-action.sh boot 3
    - agent-sim test --xctestrun build/App.xctestrun --shards 3 --retry-failed 1
        --artifacts artifacts --junit artifacts/junit.xml
  after_script:
    - export PATH="$HOME/.local/bin:$PATH"
    - scripts/ci-action.sh collect artifacts
    - scripts/ci-action.sh down
  artifacts:
    when: always
    paths: [artifacts/]
    reports:
      junit: artifacts/junit.xml
```

### CircleCI

The `machine` executor is a full VM with systemd. Its large Linux resource class has 4 vCPUs and 15 GB: one or two
phones.

```yaml
version: 2.1
jobs:
  ui-tests:
    machine:
      image: ubuntu-2404:current
    resource_class: large
    steps:
      - checkout
      - run: scripts/ci-action.sh install source
      - run: echo 'export PATH="$HOME/.local/bin:$PATH"' >> "$BASH_ENV"
      - restore_cache:
          keys: [agent-sim-runtime-24B8117]
      - run: scripts/ci-action.sh prepare
      - save_cache:
          key: agent-sim-runtime-24B8117
          paths: [~/.local/share/x86sim/runtimes]
      - run: scripts/ci-action.sh boot 2
      - run: |
          agent-sim test --xctestrun build/App.xctestrun --shards 2 --retry-failed 1 \
            --artifacts artifacts --junit artifacts/junit.xml
      - run:
          when: always
          command: scripts/ci-action.sh collect artifacts && scripts/ci-action.sh down
      - store_test_results:
          path: artifacts/junit.xml
      - store_artifacts:
          path: artifacts
```

## `agent-sim test` for CI

`agent-sim test` runs XCTest and XCUITest bundles through x86Sim's `x86sim test` (docs/PARITY.md): unit tests inside
their app, logic tests, UI tests, and Swift Testing's tests in any of them.

The bundles come from `xcodebuild build-for-testing` on a Mac: the `.xctestrun` and the folders next to it. XCTest's own
frameworks are a part of Xcode, not of the iOS runtime. Point `X86SIM_XCTEST_PLATFORMS` at a folder that holds
`iPhoneSimulator.platform` from the Xcode that built the tests (`Xcode.app/Contents/Developer/Platforms`; of that
platform its `Developer/Library/Frameworks`, `Developer/Library/PrivateFrameworks` and `Developer/usr/lib` are enough).

These options make it a CI runner:

| Option | |
|---|---|
| `--shards N` | split the run over N phones taken from the pool (`agent-sim pool take`), all at once, given back at the end |
| `--shard-by class\|bundle` | what stays on one phone: a test class (default), or a whole test target |
| `--devices a,b,c` | these phones instead of the pool: a shard on each, unless `--shards` asks for fewer |
| `--retry-failed N` | run failed tests again, up to N times, on the same phone; one that then passes is *flaky* |
| `--artifacts DIR` | screenshots, videos, UI snapshots, logs and a report for failed tests (below) |
| `--artifacts-all` | the same for every test, not only failed ones |
| `--bundle-id ID` | the app whose logs go into the artifacts (default: `--app`'s) |
| `--snapshot NAME` | restore each phone from a saved phone before its shard (below) |
| `--shard-timeout S` | a shard running longer counts as a hung phone (default 3600) |
| `--junit FILE` | one JUnit file for every shard |

How a run goes:

1. The tests are listed once (`x86sim test --enumerate-tests`, with `--only-testing` and `--skip-testing` applied),
   grouped by class or target, and the groups dealt to the shards so each has about the same number of tests.
2. Each shard runs on its own phone at once. Its output is passed through with the phone's name in front.
3. A phone is watched while it tests. When it goes down, or a shard runs past `--shard-timeout`, the shard is a dead
   phone's, not a failed test's: a free phone is taken from the pool (or, with none free, the same phone is
   restarted) and the shard runs again once. A second death is an error for that shard.
4. Failed tests run again with `--retry-failed`. A test that passes on a later attempt is flaky: it does not fail the
   run, and the report keeps each failed attempt.
5. The results are merged.

Exit status: **0** every test passed (flaky ones included), **1** a test failed or a shard could not run its tests
(the other shards' results are still reported), **2** nothing ran at all (no test listed, or every shard failed
before its first test).

A test process that is up but has started no test 300 s after its launch is stuck: it is ended, and its target is an error
(`X86SIM_TEST_START_SILENCE` sets other seconds). A target may take 30 minutes in all (`X86SIM_TEST_TIMEOUT`).

The JUnit file has a suite per target and class. A flaky test passes, with a `<flakyFailure>` for each failed
attempt (as Maven Surefire writes them) and a `flaky` property; each test case has `shard`, `phone` and `attempts`
properties; a shard that could not run is an `<error>` test case.

Without `--shards`, `--retry-failed`, `--artifacts`, `--devices` or `--snapshot`, `agent-sim test` runs `x86sim test`
directly as before.

## Artifacts

With `--artifacts DIR`, each phone keeps its last 12 seconds of frames in memory while it tests (3 a second, at half
size: about 50 MB a phone). When a test's failure line comes out of the run, agent-sim writes, right then:

```
DIR/
  index.html                   the report: shards, failed and flaky tests, their screenshots and videos inline
  summary.md                   the same in Markdown (also written to $GITHUB_STEP_SUMMARY)
  junit.xml, results.json      the merged results
  tests/LoginTests.testWrongPassword/
    1-pool1/                   the first failure, on pool1
      screenshot.png           the screen at the failure
      video.mp4                the 12 seconds before it
      snapshot.txt             the screen as text (agent-sim snapshot)
      logs.txt                 the app's os_log and the report of its last run (a crash's cause and backtrace)
      device.txt               the phone: running or not, model, screen, orientation, running apps
    2-pool3/                   the same test failing again (a retry, or the shard re-run on another phone)
    x86sim/                    what x86Sim attached (a failed UI test's own screen recording, on a machine with an
                               NVIDIA card: x86Sim 0.8.1 encodes it there only)
  runs/                        each shard's x86Sim output and results.json
```

Failure lines are XCTest's (`Test Case '-[Class test]' failed`) and Swift Testing's (`✘ Test name() failed`). The
capture happens a moment after the failure, while the next test may already be starting; the video shows what led up
to it.

An app that hosts unit tests has no snapshot: it runs with XCTest's libraries in place of agent-sim's, which `snapshot`
reads an app through, so `snapshot.txt` only says that the app does not answer. Screenshot and video are there.

`agent-sim artifacts collect DIR [--bundle-id ID] [--video SECS]` writes the same for a phone at any time (screenshot,
snapshot, state, an app's logs, and a recording of the next seconds) with its own index.html, for scripted UI checks
that do not go through `agent-sim test`.

## A known starting state

`agent-sim env` sets the phone up in one command:

```sh
agent-sim env --appearance light --language en-US --locale en_US --timezone America/New_York \
  --content-size large --status-bar-time 9:41 --battery 100 --location 37.3349,-122.0090 \
  --grant photos=com.example.app --keychain-reset --restart
agent-sim env      # prints the time zone, language, region and UI settings
```

| Setting | How |
|---|---|
| appearance, status bar, location, permissions | at once, on the running phone |
| text size (Dynamic Type), keychain | at once (`x86sim ui content_size`, `x86sim keychain reset`) |
| time zone | at the next boot (`x86sim timezone`); `--restart` reboots the phone now |
| language and region | each app at its next start (`x86sim locale`). Use `--restart` (or set them while the phone is off): set on a running phone, the region went back to the old one when the phone next stopped. With `--restart` agent-sim stops the phone, sets them and boots it |
| **the clock** | **not possible**: the phone reads this machine's time, and x86Sim has no override. `--status-bar-time` fixes the time the status bar shows, which is what screenshots need; tests that depend on the date have to inject it in the app |

### Saved phones

A phone set up once (the app installed, signed in, settings made) can be saved and brought back before each run.
It is a copy made with x86Sim's `clone` while the phone is off (about 15 s, plus a boot):

```sh
agent-sim -d pool1 install build/App.app
agent-sim -d pool1 env --appearance light --status-bar-time 9:41 --grant photos=com.example.app
agent-sim -d pool1 snapshot-phone save ready      # stops pool1, copies it, boots it again
agent-sim snapshot-phone list
agent-sim -d pool2 snapshot-phone restore ready    # pool2 becomes a copy of it, booted
agent-sim -d pool2 up --snapshot ready             # the same
agent-sim test ... --shards 3 --snapshot ready     # each shard's phone restored before its tests
agent-sim snapshot-phone delete ready
```

A saved phone is an x86Sim device named `snap-NAME`. Restoring deletes the phone and makes it again as a copy, so
whatever the last run left behind is gone; with `--snapshot`, a replacement phone is restored too. `agent-sim erase`
is the slow way to a clean phone (it runs the setup again).

## Visual regression

```sh
agent-sim status-bar --time 9:41 --battery 100
agent-sim screenshot --compare baselines/home.png --diff out/home-diff.png --mask 0,0,804,108
```

```
mismatch: 3.412% of pixels differ (47922 of 1404432; tolerance 0.1%, threshold 8); diff in out/home-diff.png
```

A pixel differs when one of its color channels differs by more than `--threshold` (0-255, default 8), and the
screenshot matches when at most `--tolerance` percent of the compared pixels differ (default 0.1). Exit status 1 on
a mismatch, also when the sizes differ. `--mask X,Y,W,H` (image pixels, repeatable) leaves out a clock, a cursor or an
animation. `--diff` writes the baseline in gray with differing pixels red and masked ones blue. `--update` writes the
screenshot as the baseline when there is none yet; `--image FILE` compares a PNG instead of the phone's screen; `-o`
also saves the screenshot.

Baselines belong to one fidelity and model: a fast phone's screenshot is 804x1748, a compact one's 402x874.

## What has been checked

On an 8-vCPU, 16 GB Ubuntu 24.04 VM with x86Sim 0.8.1:

- `agent-sim test --xctestrun` with bundles that Xcode 27.2 built. x86Sim's demo project (`tests/apps/XCTestDemo`) has 9
  unit tests hosted in an app (7 XCTest, 2 Swift Testing), 4 logic tests and 3 UI tests; five fail on purpose and one
  is skipped. Each test ended as on Apple's simulator on the Mac that built them. The 80 hosted Swift Testing tests
  of an open-source SwiftUI app pass too, except that one of them looks at a task's result without waiting for the
  task, and failed in some runs.
- The demo project over two phones at once, with `--devices`, `--retry-failed 1`, `--artifacts` and `--junit`: the hosted
  tests ran on one phone while the logic and UI tests ran on the other, the five failures ran again, and the merged
  JUnit file and the reports had every test once, each failure with its screenshots and videos.
- `--shards`, `--retry-failed` and `--artifacts` on three pooled phones with a stand-in for `x86sim test` ([bench/fake-xctest.py](../bench/fake-xctest.py),
  through `AGENT_SIM_TEST_RUNNER`) that drives the real phones (launches apps), prints XCTest's lines and writes
  x86Sim's results.json: shards ran at once on pool phones; a phone stopped in the middle of a shard was noticed
  within seconds, replaced from the pool (or restarted in place when none was free) and the shard re-run; a test
  failing once was reported flaky; screenshots, 12-second videos, snapshots and device states were written at each
  failure; the merged JUnit and the reports were written; exit statuses 0, 1 and 2 came out as described.
- `env`, `snapshot-phone save|restore|list|delete`, `up --snapshot`, `screenshot --compare` and `artifacts collect`
  on real phones.
- The splitting, merging, retries, flaky marking, phone replacement and JUnit output also have unit tests with fake
  runners (crates/agent-sim/src/shard.rs).
- `action.yml` and `cleanup/action.yml` are checked by `.github/workflows/action.yml` (actionlint on the workflows, a
  metadata check, shellcheck, and `ci-action.sh` without a phone); `ci-action.sh prepare`, `boot`, `collect` and
  `down` ran on the VM.

Not checked yet:

- A phone that dies in the middle of a real XCTest run (only of the stand-in's).
- The action on GitHub's hosted runners, and its cache with the runtime's real size.
