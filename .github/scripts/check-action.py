#!/usr/bin/env python3
"""Checks a composite action's metadata (action.yml) beyond what YAML parsing does, since actionlint reads only
workflows: every step runs something with a shell or uses an action, every `inputs.X` and `steps.ID` it names
exists, outputs come from steps that set ids, and the scripts it runs are in the repository and executable."""
import os
import re
import sys

import yaml


def check(path):
    errs = []
    a = yaml.safe_load(open(path))
    for k in ("name", "description", "runs"):
        if k not in a:
            errs.append("no %s" % k)
    runs = a.get("runs") or {}
    if runs.get("using") != "composite":
        errs.append("runs.using is not composite")
    inputs = set((a.get("inputs") or {}).keys())
    steps = runs.get("steps") or []
    ids = set()
    here = os.path.dirname(os.path.abspath(path))
    for i, s in enumerate(steps):
        where = "step %d (%s)" % (i + 1, s.get("name", "unnamed"))
        if ("run" in s) == ("uses" in s):
            errs.append("%s: needs exactly one of run and uses" % where)
        if "run" in s and "shell" not in s:
            errs.append("%s: a run step in a composite action needs shell" % where)
        if "uses" in s and not re.match(r"^[\w.-]+/[\w./-]+@[\w.-]+$", s["uses"]):
            errs.append("%s: uses %r is not owner/repo@ref" % (where, s["uses"]))
        text = yaml.safe_dump(s)
        for ref in re.findall(r"steps\.([\w-]+)\.", text):
            if ref not in ids:
                errs.append("%s: steps.%s is not an earlier step's id" % (where, ref))
        for script in re.findall(r"\$GITHUB_ACTION_PATH/([\w./-]+\.sh)", text):
            p = os.path.normpath(os.path.join(here, script))
            if not os.path.isfile(p):
                errs.append("%s: %s does not exist" % (where, p))
            elif not os.access(p, os.X_OK):
                errs.append("%s: %s is not executable" % (where, p))
        if "id" in s:
            ids.add(s["id"])
    text = open(path).read()
    for ref in set(re.findall(r"inputs\.([\w-]+)", text)):
        if ref not in inputs:
            errs.append("inputs.%s is not an input" % ref)
    for name, o in (a.get("outputs") or {}).items():
        m = re.search(r"steps\.([\w-]+)\.outputs", str(o.get("value", "")))
        if not m or m.group(1) not in ids:
            errs.append("output %s does not come from a step with an id" % name)
    return errs


bad = False
for p in sys.argv[1:]:
    for e in check(p):
        print("%s: %s" % (p, e))
        bad = True
    if not bad:
        print("%s: ok" % p)
sys.exit(1 if bad else 0)
