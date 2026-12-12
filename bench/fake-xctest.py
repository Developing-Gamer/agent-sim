#!/usr/bin/env python3
"""A stand-in for `x86sim test`, to try `agent-sim test --shards/--retry-failed/--artifacts` on real phones without
XCTest (which needs Xcode's frameworks):

    AGENT_SIM_TEST_RUNNER=bench/fake-xctest.py agent-sim test --app /dev/null --shards 3 --retry-failed 1 \
        --artifacts out/ --junit out/junit.xml

It takes x86sim test's arguments (--enumerate-tests ... --enumeration-output F, --only-testing T, --json F,
--out D), lists FAKE_TESTS (or a built-in suite), and for each selected test drives the real phone in X86SIM_DEVICE
(launches an app through agent-sim, so the screen changes), prints XCTest's lines and writes results.json as x86Sim
does. Tests are decided by name:

    test*Fails*      fail every time
    test*Flaky*      fail the first time they run, pass after
    testKillsPhone   the first time it runs anywhere, stops its phone (as a phone that dies under a run)

State for the flaky and phone-killing tests is kept in FAKE_STATE (default /tmp/agent-sim-fake-xctest).
"""
import json
import os
import subprocess
import sys
import time

SUITE = [
    "AppUITests/LoginTests/testSignIn()", "AppUITests/LoginTests/testSignOut()",
    "AppUITests/LoginTests/testWrongPasswordFails()",
    "AppUITests/FeedTests/testScroll()", "AppUITests/FeedTests/testRefreshFlaky()",
    "AppUITests/SettingsTests/testDarkMode()", "AppUITests/SettingsTests/testKillsPhone()",
    "AppTests/ParserTests/testDates()", "AppTests/ParserTests/testNumbers()",
]
APPS = ["com.apple.Preferences", "com.apple.mobilesafari", "com.apple.Maps"]


def arg(a, name, many=False):
    out = [a[i + 1] for i, x in enumerate(a[:-1]) if x == name]
    return out if many else (out[0] if out else None)


def selected(tests, only):
    if not only:
        return tests
    norm = lambda s: s.replace("()", "")  # noqa: E731
    return [t for t in tests if any(norm(t) == norm(o) or norm(t).startswith(norm(o) + "/") for o in only)]


def main():
    a = sys.argv[1:]
    tests = os.environ.get("FAKE_TESTS", "").split() or SUITE
    dev = os.environ.get("X86SIM_DEVICE", "")
    phone = os.path.basename(dev).replace("device-a64-", "", 1)
    tests = selected(tests, arg(a, "--only-testing", many=True))
    if "--enumerate-tests" in a:
        v = {"errors": [], "values": [{"disabledTests": [], "enabledTests": [{"identifier": t} for t in tests],
                                       "testPlan": "Fake"}]}
        with open(arg(a, "--enumeration-output"), "w") as f:
            json.dump(v, f, indent=1)
        return 0
    state = os.environ.get("FAKE_STATE", "/tmp/agent-sim-fake-xctest")
    os.makedirs(state, exist_ok=True)
    agent_sim = os.environ.get("AGENT_SIM_BIN", "agent-sim")
    scripts = os.environ.get("AGENT_SIM_SCRIPTS", os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "scripts"))
    targets, failed_any = {}, False
    for i, t in enumerate(tests):
        target, cls, name = t.split("/")
        name = name.replace("()", "")
        print("Test Case '-[%s.%s %s]' started." % (target, cls, name), flush=True)
        t0 = time.time()
        subprocess.run([agent_sim, "--device", phone, "launch", APPS[i % len(APPS)]],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(1.5)
        mark = os.path.join(state, t.replace("/", "_"))
        if name == "testKillsPhone" and not os.path.exists(os.path.join(state, "killed")):
            open(os.path.join(state, "killed"), "w").write(phone)
            # its own session: agent-sim ends this run's process group when it sees the phone go
            subprocess.Popen([os.path.join(scripts, "phone.sh"), "stop", phone], start_new_session=True,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(600)
        if "Fails" in name:
            result = "failed"
        elif "Flaky" in name and not os.path.exists(mark):
            open(mark, "w").close()
            result = "failed"
        else:
            result = "passed"
        d = round(time.time() - t0, 3)
        fails = []
        if result == "failed":
            failed_any = True
            msg = "XCTAssertEqual failed: (\"%s\") is not equal to (\"expected\")" % name
            print("/src/%s/%s.swift:%d: error: -[%s.%s %s] : %s" % (target, cls, 10 + i, target, cls, name, msg),
                  flush=True)
            fails = [{"file": "/src/%s/%s.swift" % (target, cls), "line": 10 + i, "message": msg}]
        print("Test Case '-[%s.%s %s]' %s (%.3f seconds)." % (target, cls, name, result, d), flush=True)
        targets.setdefault(target, []).append({"class": "%s.%s" % (target, cls), "name": name,
                                               "identifier": "%s/%s" % (cls, name), "result": result,
                                               "duration": d, "failures": fails})
    s = {"phone": phone, "result": "failed" if failed_any else "passed",
         "targets": [{"name": k, "result": "failed" if any(x["result"] == "failed" for x in v) else "passed",
                      "tests": v} for k, v in targets.items()]}
    out = arg(a, "--out")
    if out:
        os.makedirs(out, exist_ok=True)
        with open(os.path.join(out, "results.json"), "w") as f:
            json.dump(s, f, indent=1)
    if arg(a, "--json"):
        with open(arg(a, "--json"), "w") as f:
            json.dump(s, f, indent=1)
    return 1 if failed_any else 0


if __name__ == "__main__":
    sys.exit(main())
