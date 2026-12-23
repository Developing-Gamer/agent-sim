#!/usr/bin/env python3
"""The order in which the code of iOS lies in the pre-translated image (README.md here). Needs numpy.

  order.py merge DIR OUT.npz                what a recording left in DIR: for each program the blocks it ran, in the
                                            order in which it first ran them, and how often
  order.py write OUT.gz MANIFEST REC.npz... the list for patches/x86sim, from one or more recordings (MANIFEST:
                                            aot/manifest.json beside an image of that runtime)
  order.py check AOT REC.npz [PROGRAM...]   how the code that programs ran lies in an image
"""
import glob
import gzip
import json
import os
import re
import struct
import sys

import numpy as np

# The programs that every phone runs all the time. Their order counts first: what they run lies as they ran it, what
# only others run comes after it.
FIRST = ["SpringBoard", "Preferences", "MobileSafari", "com.apple.WebKit.WebContent", "backboardd"]


def merge(folder, out):
    row = np.dtype([("block", "<u8"), ("count", "<u4"), ("instructions", "<u4")])
    by = {}
    for path in glob.glob(folder + "/*"):
        name = re.match(r"(.*)\.\d+\.[0-9a-f]+$", os.path.basename(path))
        rows = np.memmap(path, dtype=row, mode="r")
        used = 0  # the rows are filled from the start
        while used < len(rows) and rows["block"][used : used + 65536].all():
            used += 65536
        rows = np.array(rows[: used + 65536])
        rows = rows[rows["count"] > 0]
        if name and len(rows):
            by.setdefault(name[1], []).append(rows)
    names, data = sorted(by), {}
    for i, name in enumerate(names):
        # the longest run of the program first, then what only the others ran
        rows = np.concatenate(sorted(by[name], key=len, reverse=True))
        blocks, first, inverse = np.unique(rows["block"], return_index=True, return_inverse=True)
        counts = np.zeros(len(blocks), np.uint64)
        np.add.at(counts, inverse, rows["count"].astype(np.uint64))
        order = np.argsort(first)
        data[f"blocks{i}"], data[f"counts{i}"] = blocks[order], counts[order]
    np.savez_compressed(out, names=np.array(names), **data)
    print(f"{len(names)} programs in {sum(map(len, by.values()))} processes; {os.path.getsize(out) >> 20} MB")


def load(path):
    z = np.load(path)
    return {str(name): (z[f"blocks{i}"], z[f"counts{i}"]) for i, name in enumerate(z["names"])}


def write(out, manifest, recordings):
    runs = [(name, *run) for path in recordings for name, run in load(path).items()]
    runs.sort(key=lambda r: (FIRST.index(r[0]) if r[0] in FIRST else len(FIRST), -len(r[1])))
    with open(manifest) as f:
        manifest = json.load(f)
    starts = np.array(sorted(c["addr"] for c in manifest["chunks"].values()), np.uint64)
    blocks, first = np.unique(np.concatenate([b for _, b, _ in runs]), return_index=True)
    ios = (blocks >= starts[0]) & (blocks < np.uint64(1 << 34))  # not an app's own code, which is not in the image
    programs, most = np.zeros(len(blocks), np.int64), np.zeros(len(blocks), np.uint64)
    listed = np.zeros(len(blocks), bool)
    for program in {name for name, _, _ in runs}:
        seen = np.zeros(len(blocks), np.int64)
        for name, b, counts in runs:
            if name == program:
                i = np.searchsorted(blocks, b)
                seen[i] += 1
                most[i] = np.maximum(most[i], counts)
        programs += seen > 0
        if program in FIRST:
            listed |= seen > 1
    # What only one program ran is left out, unless it is one of the first and did so in two recordings: that keeps the
    # list small. In each library, what runs often, what most programs run and what few run then lie apart, each in the
    # order of the first run.
    listed = (listed | (programs > 1)) & ios
    library = np.searchsorted(starts, blocks, side="right")
    part = np.where(most >= 256, 0, 3) + np.select([programs >= 20, programs >= 5], [0, 1], 2)
    order = np.lexsort((first, part, library))
    order = order[listed[order]]
    steps = np.diff(np.r_[0, (blocks[order] >> np.uint64(2)).astype(np.int64)])
    n = np.where(steps >= 0, 2 * steps, -2 * steps - 1).astype(np.uint64)
    data, used = np.zeros((len(n), 5), np.uint8), np.zeros((len(n), 5), bool)
    more = np.ones(len(n), bool)
    for j in range(5):
        used[:, j] = more
        data[:, j] = n & np.uint64(127)
        n >>= np.uint64(7)
        more = n > 0
        data[more, j] |= 128
    raw = b"A64ORD01" + bytes.fromhex(manifest["cache_uuid"]) + data[used].tobytes()
    with open(out, "wb") as f:
        f.write(gzip.compress(raw, mtime=0))
    size = os.path.getsize(out)
    print(f"{len(order)} of {len(blocks)} blocks; {len(raw) / 1e6:.1f} MB, {size / 1e6:.1f} MB compressed")


def check(image, recording, programs):
    with open(image, "rb") as f:
        count = struct.unpack_from("<6Q", f.read(160), 24)[2]
        index = np.frombuffer(f.read(24 * count), "<u8").reshape(count, 3)
    index = index[np.argsort(index[:, 0])]
    print("program                         blocks  not in the image  next one elsewhere  MB of pages")
    for name, (blocks, _) in load(recording).items():
        if name not in (programs or FIRST):
            continue
        i = np.minimum(np.searchsorted(index[:, 0], blocks), count - 1)
        i = i[index[i, 0] == blocks]
        start = index[i, 1].astype(np.int64) >> 6  # cache lines
        end = (index[i, 1] + np.maximum(index[i, 2], 9) - 9).astype(np.int64) >> 6
        gap = start[1:] - end[:-1]
        apart = ((gap < 0) | (gap > 1)).mean()
        pages = len(np.unique(np.r_[start, end] >> 6)) / 256
        print(f"{name:28} {len(blocks):9} {1 - len(i) / len(blocks):16.1%} {apart:19.0%} {pages:12.0f}")


if __name__ == "__main__":
    what, args = (sys.argv[1:2] or [""])[0], sys.argv[2:]
    if what == "merge" and len(args) == 2:
        merge(*args)
    elif what == "write" and len(args) > 2:
        write(args[0], args[1], args[2:])
    elif what == "check" and len(args) > 1:
        check(args[0], args[1], args[2:])
    else:
        sys.exit(__doc__)
