#!/usr/bin/env python3
"""Wait until a phone that boots can be used.

    phone-ready.py home RING [SECS]     until its screen shows more than the boot logo

Exits 0 when it does and 1 when it does not within SECS (30). phone.sh runs it (`wait`).

`home` follows the frame ring simfb writes (crates/agent-sim/src/ring.rs describes it) and looks at each new frame as
it comes. The boot logo and a respring's spinner are gray on black: under a tenth of the screen is lit, and nothing has
a color. A home screen is lit by its wallpaper or, on a black one, colored by its icons.
"""
import mmap
import os
import struct
import sys
import time

COLS, ROWS = 48, 104  # the grid of pixels looked at


def shows_home(ring):
    """whether the newest frame shows more than a logo on black"""
    slot, = struct.unpack_from("<I", ring, 40)
    size, = struct.unpack_from("<I", ring, 12)
    width, height, stride = struct.unpack_from("<III", ring, 64 + 32 * slot + 16)
    if not width or not height:
        return False
    lit = colored = 0
    for row in range(ROWS):
        at = 4096 + slot * size + (2 * row + 1) * height // (2 * ROWS) * stride
        line = ring[at:at + 4 * width]
        for col in range(COLS):
            x = (2 * col + 1) * width // (2 * COLS) * 4
            b, g, r = line[x:x + 3]
            lit += r + g + b > 120
            colored += max(r, g, b) - min(r, g, b) > 40
    return lit > 0.1 * ROWS * COLS or colored > 0.03 * ROWS * COLS


class Screen:
    """a phone's frame ring, looked at again and again while the phone boots"""

    def __init__(self, path):
        self.path = path
        self.ring = self.ident = None
        self.seen = self.asked = 0

    def home(self):
        """whether there is a new frame and it shows a home screen"""
        try:
            st = os.stat(self.path)
            if (st.st_ino, st.st_size) != self.ident and st.st_size > 4096:
                with open(self.path, "r+b") as f:  # a phone that restarted has a new ring
                    self.ring = mmap.mmap(f.fileno(), 0)
                self.ident, self.seen = (st.st_ino, st.st_size), 0
        except OSError:
            self.ring = self.ident = None
        if not self.ring or self.ring[:4] != b"SFBR":
            return False
        # simfb copies every frame only while a reader asks for them, by moving this time ahead
        if time.monotonic() - self.asked > 0.5:
            struct.pack_into("<Q", self.ring, 48, time.time_ns() + 3 * 10**9)
            self.asked = time.monotonic()
        seq, = struct.unpack_from("<Q", self.ring, 32)
        if seq == self.seen:
            return False
        self.seen = seq
        return shows_home(self.ring)


def home(path, end):
    screen = Screen(path)
    while time.monotonic() < end:
        if screen.home():
            return 0
        time.sleep(0.02)
    return 1


def main():
    what, args = sys.argv[1], sys.argv[2:]
    end = time.monotonic() + (float(args[1]) if len(args) > 1 else 30)
    return {"home": home}[what](args[0], end)


if __name__ == "__main__":
    sys.exit(main())
