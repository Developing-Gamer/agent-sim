#!/usr/bin/env python3
"""Let a process of the phone have 512 worker threads, as on iOS, instead of 64.

    python3 0036-libsystem-kernel-512-worker-threads.py IN OUT

Edits a copy of Darling's libsystem_kernel.dylib as x86Sim 0.8.1 ships it, because building that library takes all of
Darling. Any other file is refused. Like the patches here it is under x86Sim's license, GPL-3.0-or-later.

A worker that asked for one more thread waited in the library until another worker ended. With all 64 of them waiting
like that, none did, and the process stood still for good. The library also lists the events it handed to workers, in a
table of 64 entries that running workers and waiting requests share: from about 32 of each on, a worker's return could
find its entry missing ("wq_event is NULL, something is going to get stuck forever").

x86Sim's darling-xnu 4ee8403c has the limit of 512 too, but only for Intel programs, as each thread of an arm64 one
used to need a lot of memory. It needs about 50 KB with today's translator. In C, against the darling-xnu of x86Sim
0.8.1 (5610befe), workq_kernreturn.c, the edits below are:

    -static int workq_sem = WQ_MAX_THREADS;
    +static int workq_sem = 512;

    -static struct wq_kevent_data* wq_events_inflight[WQ_MAX_THREADS];
    +static struct wq_kevent_data* wq_events_inflight[WQ_EVENTS];

with WQ_EVENTS (320) instead of WQ_MAX_THREADS in both loops over the table. No more than 304 entries are in use at a
time: one for each of the 256 workloops a process can have and one for each of the 48 batches of the kevent manager
(kevent_qos.c). The larger table lies after the library's variables, in the unused rest of their last page.
"""
import hashlib
import struct
import sys

X86SIM_0_8_1 = "fa0dfd5d0134c5805b1a3d921c9a5aeb2e65e649181b08a29877cb181f77e2e8"
TABLE, ENTRIES = 0x472400, 320  # the variables end at 0x47235c, their page at 0x473000


def i32(value):
    return struct.pack("<i", value).hex()


EDITS = [  # the address, which is the place in the file as well; the bytes there; the new ones
    (0xD04B8, i32(64), i32(512)),  # workq_sem
    # wq_event_inflight_add, which goes through the table four entries at a time (%rdx counts them, %rax their bytes)
    (0x52B1A, "488d0d" + "7f7f1400", "488d0d" + i32(TABLE - 0x52B21)),  # leaq wq_events_inflight(%rip), %rcx
    (0x52B65, "4883fa40", f"80fc{ENTRIES * 8 >> 8:02x}" + "90"),  # cmpq $64, %rdx: cmpb $(ENTRIES * 8 / 256), %ah; nop
    # wq_event_inflight_take
    (0x53158, "488d0d" + "41791400", "488d0d" + i32(TABLE - 0x5315F)),  # leaq wq_events_inflight(%rip), %rcx
    (0x53174, "483d" + i32(64 * 8), "483d" + i32(ENTRIES * 8)),  # cmpq $(64 * 8), %rax
]


def main():
    with open(sys.argv[1], "rb") as f:
        library = bytearray(f.read())
    if hashlib.sha256(library).hexdigest() != X86SIM_0_8_1:
        sys.exit(f"{sys.argv[1]} is not the libsystem_kernel.dylib of x86Sim 0.8.1")
    for at, old, new in EDITS:
        old, new = bytes.fromhex(old), bytes.fromhex(new)
        assert library[at : at + len(old)] == old and len(new) == len(old), hex(at)
        library[at : at + len(new)] = new
    with open(sys.argv[2], "wb") as f:
        f.write(library)


main()
