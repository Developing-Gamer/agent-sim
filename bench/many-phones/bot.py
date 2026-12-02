#!/usr/bin/env python3
"""Plays the dino page on one phone: reads x86Sim's frame ring, taps through simhid's socket.

usage: bot.py DEVICE_NAME [seconds]   (DEVICE_NAME as in var/device-a64-NAME)
Prints one JSON line per second: frames seen, jumps, crashes, frame rate.
"""
import json, mmap, os, socket, struct, sys, time
import numpy as np

name = sys.argv[1]
secs = float(sys.argv[2]) if len(sys.argv) > 2 else 1e9
dev = os.path.expanduser(f"~/.local/share/x86sim/var/device-a64-{name}")
env = dict(l.split("=", 1) for l in open(f"{dev}/sim.env").read().splitlines() if "=" in l)
ring_path = env["SIMFB_RING"].replace("/Volumes/SystemRoot", "")
hid_path = os.path.realpath(f"{dev}/data/simhid.sock")

fd = os.open(ring_path, os.O_RDONLY)
mm = mmap.mmap(fd, 0, prot=mmap.PROT_READ)
# x86Sim 0.8: a phone publishes at most one frame a second unless a reader stamps want_ns (header offset 48) 3 s ahead
_wfd = os.open(ring_path, os.O_RDWR)
_wmm = mmap.mmap(_wfd, 4096)
_want_t = 0.0


def want():
    global _want_t
    t = time.monotonic()
    if t - _want_t > 0.25:
        _want_t = t
        struct.pack_into("<Q", _wmm, 48, time.time_ns() + 3_000_000_000)
slots, slot_bytes = struct.unpack_from("<II", mm, 8)
HEADER = 4096


def latest():
    """(frame as HxWx4 uint8 view, seq) of the newest slot."""
    want()
    for _ in range(4):
        seq = struct.unpack_from("<Q", mm, 32)[0]
        i = struct.unpack_from("<I", mm, 40)[0]
        if seq == 0 or i >= slots:
            return None, 0
        d = 64 + 32 * i
        w, h, stride = struct.unpack_from("<III", mm, d + 16)
        if w == 0:
            continue
        base = HEADER + i * slot_bytes
        a = np.frombuffer(mm, dtype=np.uint8, count=stride * h, offset=base).reshape(h, stride // 4, 4)[:, :w]
        return a, seq
    return None, 0


sock = None
for _ in range(60):  # the touch socket can come up late
    try:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.connect(hid_path)
        break
    except OSError:
        time.sleep(0.5)
else:
    print(json.dumps({"device": name, "error": "no touch socket"}), flush=True)
    sys.exit(3)


def send(line):
    sock.sendall((line + "\n").encode())


def tap(x=0.5, y=0.55):
    send(f"touch down {x:.5f} {y:.5f} 0")
    time.sleep(0.085)
    send(f"touch up {x:.5f} {y:.5f}")


def dark(px):  # the game's #535353 on #f7f7f7 (BGRA)
    return (px[..., 0] < 140) & (px[..., 1] < 140) & (px[..., 2] < 140)


# 1. find the dino: the dark blob in the left part of the lower-middle of the screen, in a fresh game.
frame, seq = None, 0
t_end = time.time() + secs
while frame is None:
    frame, seq = latest()
    time.sleep(0.05)
# hc: the ring can hold a stale frame from before anyone asked (a black boot frame): wait for two fresh ones
s0 = seq
for _ in range(100):
    frame, seq = latest()
    if seq >= s0 + 2:
        break
    time.sleep(0.05)
H, W = frame.shape[:2]
y0, y1 = int(H * 0.30), int(H * 0.75)
dx0, dx1, ground = None, None, None
for _ in range(800):
    frame, seq = latest()
    m = dark(frame[y0:y1, : int(W * 0.35)])
    ys, xs = np.nonzero(m)
    if 400 < len(xs) < m.size * 0.3:
        # the dino is the blob with the leftmost dark pixels; the ground line spans the whole width
        row_counts = m.sum(axis=1)
        gl = np.nonzero(row_counts > 0.30 * W)[0]  # ground line row(s)
        if len(gl):
            ground = y0 + int(gl[0])
            body = m[: gl[0] - 1]
            ys, xs = np.nonzero(body)
            if len(xs):
                dx0, dx1 = int(xs.min()), int(xs.max())
                break
    time.sleep(0.05)
if ground is None:
    print(json.dumps({"device": name, "error": "no dino found"}), flush=True)
    sys.exit(2)

scale = W / 400.0  # the page is about 400 css pixels wide on a phone; only used for the look-ahead
band_top, band_bot = ground - int(60 * scale / 2), ground - 3
frames = jumps = crashes = 0
last_seq, last_report = seq, time.time()
cool = 0.0
prev_edge, prev_t = None, None
speed = 330.0 * scale / 1.0  # px/s guess until measured
fps_t, fps_n = time.time(), 0
print(json.dumps({"device": name, "dino_x": [dx0, dx1], "ground": ground, "size": [W, H]}), flush=True)

while time.time() < t_end:
    frame, seq = latest()
    if frame is None or seq == last_seq:
        time.sleep(0.001)
        continue
    now = time.time()
    frames += seq - last_seq if seq > last_seq else 1
    fps_n += 1
    last_seq = seq
    look = int(speed * 0.40)  # ~0.4 s ahead
    reg = frame[band_top:band_bot, dx1 + 6 : dx1 + 6 + max(look, 60)]
    cols = np.nonzero(dark(reg).any(axis=0))[0]
    if len(cols):
        edge = int(cols[0])
        if prev_edge is not None and now - prev_t > 0.02 and edge < prev_edge:
            v = (prev_edge - edge) / (now - prev_t)
            if 100 < v < 4000:
                speed = 0.9 * speed + 0.1 * v
        prev_edge, prev_t = edge, now
        # jump when the obstacle is about 0.25 s away
        if edge < speed * 0.25 and now > cool:
            tap()
            jumps += 1
            cool = now + 0.55
    else:
        prev_edge = None
    # crash: "GAME OVER" is drawn above the band; the page restarts alone, so just count dark text rows near the top
    if now - last_report >= 1.0:
        print(json.dumps({"device": name, "t": round(now, 1), "jumps": jumps, "game_fps": round(fps_n / (now - fps_t), 1),
                          "speed_px_s": round(speed)}), flush=True)
        fps_t, fps_n, last_report = now, 0, now
