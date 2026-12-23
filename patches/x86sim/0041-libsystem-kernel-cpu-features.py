#!/usr/bin/env python3
"""Tell programs of the phone that the CPU has DotProd, SHA3 and SHA512, as an M1's has.

    python3 0041-libsystem-kernel-cpu-features.py IN OUT

Edits a copy of Darling's libsystem_kernel.dylib as x86Sim 0.8.1 ships it, alone or after 0036, because building that
library takes all of Darling. Any other file is refused. Like the patches here it is under x86Sim's license,
GPL-3.0-or-later.

sysctlbyname("hw.optional.arm.FEAT_DotProd") and its like said 0, although the translator runs those instructions. An
app with a library built to need one of them (some builds of OpenCV need DotProd) quit when it started. The five keys
below get the function that answers 1. FEAT_RDM and FEAT_FHM keep the one that answers 0: the translator has no
SQRDMLAH and no FMLAL. From x86Sim's darling-xnu 15bc863e (in v0.19.1), which changes the same five in sysctl_hw.c.
"""
import hashlib
import struct
import sys

KNOWN = {
    "fa0dfd5d0134c5805b1a3d921c9a5aeb2e65e649181b08a29877cb181f77e2e8": "as x86Sim 0.8.1 ships it",
    "a45a939e673cc19acab736e623d5cb8804c6bf49b8110d8e283cdc580aaa2e13": "after 0036",
}
ZERO, ONE = struct.pack("<Q", 0x46130), struct.pack("<Q", 0x460E0)  # handle_optional_zero, handle_optional_one
KEYS = {  # where the key's entry points to its function
    "hw.optional.arm.FEAT_DotProd": 0xC9E88,
    "hw.optional.arm.FEAT_SHA3": 0xC9F48,
    "hw.optional.arm.FEAT_SHA512": 0xC9F68,
    "hw.optional.armv8_2_sha3": 0xC98C8,
    "hw.optional.armv8_2_sha512": 0xC98E8,
}


def main():
    with open(sys.argv[1], "rb") as f:
        library = bytearray(f.read())
    if hashlib.sha256(library).hexdigest() not in KNOWN:
        sys.exit(f"{sys.argv[1]} is not the libsystem_kernel.dylib of x86Sim 0.8.1")
    for key, at in KEYS.items():
        assert library[at : at + 8] == ZERO, key
        library[at : at + 8] = ONE
    with open(sys.argv[2], "wb") as f:
        f.write(library)


main()
