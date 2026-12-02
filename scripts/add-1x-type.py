#!/usr/bin/env python3
"""Adds the device type "iPhone 17 Pro (at 1x)" to x86Sim's list: the iPhone 17 Pro's 402x874 points drawn at 1x, a
quarter of the pixels of the 2x fast fidelity (docs/BENCHMARKS.md). x86Sim lists its device types in
cli/lib/devicetypes-a64.json under its data directory (and in the unpacked app it copies it from); a new x86Sim release
brings a list without the entry, so phone.sh adds it again before a phone that uses it boots.

usage: add-1x-type.py JSON...   (files that do not exist are skipped; exits 1 when a list has no "iPhone 17 Pro" to copy,
as a new x86Sim release might drop it)
"""
import json
import os
import sys

NAME = "iPhone 17 Pro (at 1x)"
status = 0
for path in sys.argv[1:]:
    if not os.path.isfile(path):
        continue
    types = json.load(open(path))
    if NAME in types:
        continue
    if "iPhone 17 Pro" not in types:
        print(f"add-1x-type.py: {path} has no iPhone 17 Pro to copy; use FIDELITY=fast or high", file=sys.stderr)
        status = 1
        continue
    t = dict(types["iPhone 17 Pro"])
    t.update(w="402", h="874", scale="1.000000", pitch="153.333333")
    types[NAME] = t
    tmp = path + ".tmp"
    json.dump(types, open(tmp, "w"), indent=1)
    os.replace(tmp, path)
sys.exit(status)
