#!/usr/bin/env python3
"""Let a program of the phone keep the members of its port sets and its timers itself: the phone's half of 0052.

    python3 0053-libsystem-kernel-run-loops-without-calls.py IN OUT [CODE]

Edits a copy of Darling's libsystem_kernel.dylib as x86Sim 0.8.1 ships it, alone or after 0036 and 0041, because
building that library takes all of Darling. Any other file is refused. Like the patches here it is under x86Sim's
license, GPL-3.0-or-later.

CODE is what libsystem-kernel/build.sh makes of libsystem-kernel/mach_sq.c and the server's sources with 0052. It takes
the place of the library's own code for shared message queues, and the library's calls for port sets and timers go
through it. The library and the server must have the same format of these queues: with different ones the program does
not use them, and each message is a call to the server. So scripts/patch-x86sim.sh keeps CODE beside the server it was
built with; without CODE the library stays as it is, for a server without 0052.
"""
import hashlib
import os
import struct
import sys

KNOWN = {
    "fa0dfd5d0134c5805b1a3d921c9a5aeb2e65e649181b08a29877cb181f77e2e8": "as x86Sim 0.8.1 ships it",
    "a45a939e673cc19acab736e623d5cb8804c6bf49b8110d8e283cdc580aaa2e13": "after 0036",
    "6610301438623daccdedabe1907f1e317401bfab65c5e34fa1d36fd72c323953": "after 0036 and 0041",
}
START, END = 0x84C60, 0x885E4  # the library's mach_sq.c; an address is the place in the file as well
# where the library calls CODE: a jump at each (libsystem-kernel/entry.S)
INIT, INSERT, EXTRACT, ARM, CANCEL = 0x84C60, 0x84C70, 0x84C80, 0x84C90, 0x84CA0
PREPARE, POSTFORK_CHILD, DEFER_SIGNAL, MSG = 0x84D40, 0x84F00, 0x84F30, 0x84FD0
# the calls that asked the server: where, which function they called, which they call now
CALLS = [
    (0x843D4, 0x97EE0, INSERT),  # mach_port_insert_member
    (0x84404, 0x983F0, EXTRACT),  # mach_port_extract_member
    (0x84BD4, 0xA10B0, ARM),  # mk_timer_arm
    (0x84C07, 0xA10B0, ARM),  # mk_timer_arm_leeway
    (0x84C34, 0xA15A0, CANCEL),  # mk_timer_cancel
]


def call(at, function):
    return b"\xe8" + struct.pack("<i", function - at - 5)


def main():
    with open(sys.argv[1], "rb") as f:
        library = bytearray(f.read())
    if hashlib.sha256(library).hexdigest() not in KNOWN:
        sys.exit(f"{sys.argv[1]} is not the libsystem_kernel.dylib of x86Sim 0.8.1")
    if len(sys.argv) > 3 and os.path.exists(sys.argv[3]):
        with open(sys.argv[3], "rb") as f:
            code = f.read()
        assert len(code) <= END - START, len(code)
        for entry in INIT, INSERT, EXTRACT, ARM, CANCEL, PREPARE, POSTFORK_CHILD, DEFER_SIGNAL, MSG:
            assert code[entry - START] == 0xE9, hex(entry)
        library[START:END] = code.ljust(END - START, b"\xcc")
        for at, old, new in CALLS:
            assert library[at : at + 5] == call(at, old), hex(at)
            library[at : at + 5] = call(at, new)
    with open(sys.argv[2], "wb") as f:
        f.write(library)


main()
