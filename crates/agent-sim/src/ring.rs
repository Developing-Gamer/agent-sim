//! Reader for x86Sim's frame ring: the shared-memory file simfb publishes every presented frame into.
//!
//! Layout (little endian): "SFBR" magic; u32 slot count at 8 and slot size at 12; u64 sequence at 32 and u32 latest
//! slot at 40; 32-byte slot descriptors from 64 (u64 seq, u64 publish time ns, u32 width, height, stride); pixels
//! (BGRA) from 4096, one slot after another. simfb wakes futex waiters on the low word of the sequence.
//!
//! Since x86Sim 0.8 (ring version 3) simfb copies frames only for a reader that asks: a u64 `want_ns` at 48 holds the
//! CLOCK_REALTIME time (ns) until which frames are wanted, and past it simfb publishes a changed screen at most once a
//! second, holding the newest present (u64 `held` at 56 is 1 meanwhile). Every read here moves `want_ns` a second
//! ahead; without that a screenshot is up to a second old and a recording runs at one frame a second.
//!
//! agent-sim's own hook in backboardd (hooks/frames.c) reads `want_ns` too: once nobody has looked for ten seconds, a
//! screen that never stops moving is drawn twice a second. The last two words of the header, which x86Sim leaves alone,
//! are for it. u64 `stale_ns` at 4080: a frame made (published, less the u32 of microseconds at 28 of its slot) by that
//! time is from before the drawing last paused; all ones while it does. u64 `draw_ns` at 4088: until then somebody looks
//! who reads no frames.

use crate::device::Device;
use memmap2::Mmap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HEADER: usize = 4096;
const MAGIC: &[u8; 4] = b"SFBR";
/// Offsets of `want_ns` and `held` in the header, and the ring version that has them.
pub const WANT_NS: usize = 48;
const HELD: usize = 56;
const WANT_VERSION: u32 = 3;
/// Offsets of agent-sim's own `stale_ns` and `draw_ns`.
const STALE_NS: usize = 4080;
const DRAW_NS: usize = 4088;
/// How long one stamp keeps frames wanted, and how often it is renewed.
const WANT_FOR: Duration = Duration::from_secs(1);
const WANT_EVERY: Duration = Duration::from_millis(250);
/// How long a reader waits for the frame after the newest one, when that is on its way.
const CATCH_UP: Duration = Duration::from_millis(250);

/// `sample` reads every GRID-th pixel of every GRID-th row (on a 2x phone, one point in four each way).
const GRID: usize = 8;
/// The share of the grid that has to change for the screen to count as moving: a cursor or a clock is well under it,
/// a page sliding in or a list scrolling is well over it.
const MOVED: f64 = 0.004;
/// A color channel has to change by more than this for its pixel to count (dithering and blending noise do not).
const CHANNEL: i32 = 24;
/// The share of the grid a fade changes from one frame to the next (most of the screen); the slow last moments of
/// a smaller animation (a page settling into place) are not waited for, as nothing they change can be read.
const FADE: f64 = 0.25;

/// Sleeps until a process wakes the waiters on `word` (which lies in a file both map), or `timeout` passes; returns at
/// once when it no longer holds `seen`.
pub fn futex_wait(word: &AtomicU32, seen: u32, timeout: Duration) {
    let ts = libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos() as libc::c_long,
    };
    #[cfg(target_os = "linux")]
    // SAFETY: FUTEX_WAIT only reads the word, which `word` keeps mapped, and `ts` outlives the call.
    #[allow(unsafe_code)]
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAIT,
            seen,
            &ts as *const libc::timespec,
            std::ptr::null::<u32>(),
            0,
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (word, seen, ts);
        std::thread::sleep(Duration::from_millis(4));
    }
}

/// An app that works on one thing for longer than this draws no frame of something that moves, and no timer.
const LONG: Duration = Duration::from_millis(50);

/// How `Ring::settle` waits.
#[derive(Clone, Copy, Debug)]
pub struct Settle {
    /// With no movement since the mark, how long to wait for some before deciding nothing will happen.
    pub react: Duration,
    /// How long the screen must stay still after it moved.
    pub quiet: Duration,
    /// Never return sooner.
    pub min: Duration,
    /// Never wait longer (an animation or a video never goes still).
    pub cap: Duration,
}

impl Settle {
    /// After a tap, a key or a scroll. Measured on a 16-core VM, Settings took 190-450 ms to start moving after a
    /// tap: a screen that has not moved after a second is taken as one the action did not change.
    pub const ACTION: Self = Self {
        react: Duration::from_millis(1000),
        quiet: Duration::from_millis(250),
        min: Duration::ZERO,
        cap: Duration::from_secs(3),
    };
    /// After a hardware button: SpringBoard took 490-545 ms to start going home.
    pub const BUTTON: Self = Self {
        react: Duration::from_millis(1200),
        ..Self::ACTION
    };
    /// Once an app that ran already is in front again and answers. When the screen has not moved by then, it showed that
    /// app before.
    pub const RETURN: Self = Self {
        react: Duration::from_millis(400),
        ..Self::ACTION
    };
    /// Once an app that was started, or given a URL, is in front and answers. Apps fill their first page bit by bit, so
    /// it takes a longer rest to call it done.
    pub const LOAD: Self = Self {
        quiet: Duration::from_millis(400),
        cap: Duration::from_secs(6),
        ..Self::RETURN
    };
}

/// What `Ring::settle` saw.
#[derive(Clone, Copy, Debug)]
pub struct Settled {
    /// The screen moved after the mark.
    pub changed: bool,
    /// It went still (false: it was still moving at the cap).
    pub quiet: bool,
    pub waited: Duration,
    /// When it first moved, after the settle began (None: it had moved already, or never did).
    pub first_move: Option<Duration>,
    /// Whether a frame was read at all (false: the phone is not drawing, so nothing is known of its screen).
    pub seen: bool,
}

/// CLOCK_REALTIME in ns, as the ring has it.
fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// Whether two grids of the same frame size differ in more than `MOVED` of their pixels.
fn moved(a: &[u32], b: &[u32]) -> bool {
    if a.len() != b.len() {
        return true; // a rotation or another screen size
    }
    if a.is_empty() {
        return false;
    }
    let differs = |p: u32, q: u32| {
        (0..3).any(|i| {
            let (x, y) = ((p >> (8 * i)) & 0xff, (q >> (8 * i)) & 0xff);
            (x as i32 - y as i32).abs() > CHANNEL
        })
    };
    let n = a.iter().zip(b).filter(|(p, q)| differs(**p, **q)).count();
    n as f64 > MOVED * a.len() as f64
}

/// Whether more than `FADE` of two grids differ at all: a fade, frame to frame, changes too little for `moved`.
fn drifted(a: &[u32], b: &[u32]) -> bool {
    let n = a
        .iter()
        .zip(b)
        .filter(|(p, q)| (**p ^ **q) & 0x00ff_ffff != 0)
        .count();
    n as f64 > FADE * a.len() as f64
}

/// One frame copied out of the ring, rows packed to `width * 4` bytes.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub seq: u64,
    pub published_ns: u64,
    pub bgra: Vec<u8>,
}

pub struct Ring {
    path: PathBuf,
    map: Option<Mmap>,
    id: (u64, u64, u64),
    /// The ring opened for writing, for `want_ns` only (None until the first stamp, or when the ring is older).
    rw: Option<File>,
    stamped: Option<Instant>,
}

impl Ring {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            map: None,
            id: (0, 0, 0),
            rw: None,
            stamped: None,
        }
    }

    /// Maps the ring, again when a reboot replaced it (another inode or size).
    fn open(&mut self) -> bool {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            self.map = None;
            return false;
        };
        let id = (meta.dev(), meta.ino(), meta.len());
        if self.map.is_some() && id == self.id {
            return true;
        }
        if (meta.len() as usize) < HEADER {
            return false;
        }
        let Ok(file) = File::open(&self.path) else {
            return false;
        };
        // SAFETY: the file is only ever read through this map; simfb writes into it concurrently, and every value
        // read from it is checked (magic, bounds, sequence before and after the copy) before it is used.
        #[allow(unsafe_code)]
        let map = unsafe { Mmap::map(&file) };
        let Ok(map) = map else { return false };
        if &map[..4] != MAGIC {
            return false;
        }
        self.map = Some(map);
        self.id = id;
        self.rw = None;
        self.stamped = None;
        true
    }

    /// Tells simfb frames are wanted for the next second (ring version 3 and up), at most every 250 ms.
    fn want(&mut self) {
        if self.stamped.is_none_or(|t| t.elapsed() >= WANT_EVERY) && self.stamp(WANT_NS, WANT_FOR) {
            self.stamped = Some(Instant::now());
        }
    }

    /// Somebody looks at the phone without reading its frames: it goes on drawing as it does for a reader.
    pub fn keep_drawing(&mut self) {
        if self.open() {
            self.stamp(DRAW_NS, WANT_FOR);
        }
    }

    /// Writes the time `ahead` of now into one of the header's "until" fields.
    fn stamp(&mut self, field: usize, ahead: Duration) -> bool {
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        if Self::u32_at(map, 4) < WANT_VERSION {
            return false;
        }
        if self.rw.is_none() {
            self.rw = OpenOptions::new().write(true).open(&self.path).ok();
        }
        let until = now_ns() + ahead.as_nanos() as u64;
        self.rw
            .as_ref()
            .is_some_and(|rw| rw.write_all_at(&until.to_le_bytes(), field as u64).is_ok())
    }

    /// Whether the newest frame is not the screen as it is, and another is on its way: simfb holds one back (it
    /// publishes it within 100 ms of being wanted), or the drawing paused after this one was made (it goes on within
    /// 10 ms of being wanted).
    fn behind(&self) -> bool {
        let Some(map) = self.map.as_ref() else {
            return false;
        };
        let d = 64 + 32 * Self::u32_at(map, 40) as usize;
        if Self::u64_at(map, HELD) != 0 || d + 32 > HEADER {
            return true;
        }
        let stale = Self::u64_at(map, STALE_NS);
        let made =
            Self::u64_at(map, d + 8).saturating_sub(u64::from(Self::u32_at(map, d + 28)) * 1000);
        // it went on a while ago, and nothing came: there was nothing new to draw
        made <= stale && now_ns() < stale.saturating_add(CATCH_UP.as_nanos() as u64)
    }

    /// Waits for the frame that shows the screen as it is, when the newest does not.
    fn catch_up(&mut self) {
        let start = Instant::now();
        loop {
            let seq = self.seq();
            let left = CATCH_UP.saturating_sub(start.elapsed());
            if left.is_zero() || !self.behind() {
                return;
            }
            self.wait(seq, left);
        }
    }

    /// One of the header's 64-bit words, which simfb and the hook write whole.
    fn u64_at(map: &Mmap, off: usize) -> u64 {
        assert!(off.is_multiple_of(8) && off + 8 <= HEADER);
        // SAFETY: the map is page-aligned and at least a header long, and `off` is 8-byte aligned and inside the header.
        #[allow(unsafe_code)]
        unsafe {
            (*(map.as_ptr().add(off) as *const AtomicU64)).load(Ordering::Acquire)
        }
    }

    fn u32_at(map: &Mmap, off: usize) -> u32 {
        u32::from_le_bytes(map[off..off + 4].try_into().unwrap())
    }

    fn seq_atomic(map: &Mmap) -> &AtomicU64 {
        // SAFETY: offset 32 of a page-aligned map is 8-byte aligned and inside the header.
        #[allow(unsafe_code)]
        unsafe {
            &*(map.as_ptr().add(32) as *const AtomicU64)
        }
    }

    fn slot_seq(map: &Mmap, off: usize) -> u64 {
        // SAFETY: slot descriptors start at 64 + 32 * i: 8-byte aligned, and bounds were checked by the caller.
        #[allow(unsafe_code)]
        unsafe {
            (*(map.as_ptr().add(off) as *const AtomicU64)).load(Ordering::Acquire)
        }
    }

    /// Frames published so far (0 when there is no ring yet).
    pub fn seq(&mut self) -> u64 {
        if !self.open() {
            return 0;
        }
        self.want();
        Self::seq_atomic(self.map.as_ref().unwrap()).load(Ordering::Acquire)
    }

    /// The frames published so far, and whether a newer one is on its way: without asking for frames, which has simfb
    /// copy each one it draws.
    pub fn drawn(&mut self) -> (u64, bool) {
        if !self.open() {
            return (0, true); // not known
        }
        let map = self.map.as_ref().unwrap();
        (Self::seq_atomic(map).load(Ordering::Acquire), self.behind())
    }

    /// Blocks until the sequence differs from `seen` or `timeout` passes; returns the current sequence.
    pub fn wait(&mut self, seen: u64, timeout: Duration) -> u64 {
        if !self.open() {
            std::thread::sleep(timeout.min(Duration::from_millis(100)));
            return self.seq();
        }
        self.want();
        let map = self.map.as_ref().unwrap();
        let cur = Self::seq_atomic(map).load(Ordering::Acquire);
        if cur != seen {
            return cur;
        }
        // One stamp lasts a second: a longer wait is made in slices that renew it.
        if timeout > WANT_FOR / 2 {
            let slice = WANT_FOR / 2;
            let cur = self.wait(seen, slice);
            return if cur != seen {
                cur
            } else {
                self.wait(seen, timeout - slice)
            };
        }
        let map = self.map.as_ref().unwrap();
        // SAFETY: offset 32 of a page-aligned map is 4-byte aligned and inside the header.
        #[allow(unsafe_code)]
        let word = unsafe { &*(map.as_ptr().add(32) as *const AtomicU32) };
        futex_wait(word, seen as u32, timeout);
        self.seq()
    }

    /// How long ago the newest frame was published; zero while a newer one is on its way.
    fn newest_age(&self) -> Duration {
        let Some(map) = self.map.as_ref().filter(|_| !self.behind()) else {
            return Duration::ZERO;
        };
        let d = 64 + 32 * Self::u32_at(map, 40) as usize;
        if d + 32 > HEADER {
            return Duration::ZERO;
        }
        let ns = u64::from_le_bytes(map[d + 8..d + 16].try_into().unwrap());
        SystemTime::now()
            .duration_since(UNIX_EPOCH + Duration::from_nanos(ns))
            .unwrap_or_default()
    }

    /// A coarse grid of the newest frame (one pixel in `GRID` of each row and column), with its sequence: enough to
    /// tell a screen that moved from one that only blinked a cursor, at a hundredth of a frame copy.
    fn sample(&mut self) -> Option<(u64, Vec<u32>)> {
        if !self.open() {
            return None;
        }
        self.want();
        let map = self.map.as_ref().unwrap();
        let slots = Self::u32_at(map, 8) as usize;
        let slot_bytes = Self::u32_at(map, 12) as usize;
        for _ in 0..4 {
            let latest = Self::u32_at(map, 40) as usize;
            if latest >= slots {
                return None;
            }
            let d = 64 + 32 * latest;
            let sseq = Self::slot_seq(map, d);
            let width = Self::u32_at(map, d + 16) as usize;
            let height = Self::u32_at(map, d + 20) as usize;
            let stride = Self::u32_at(map, d + 24) as usize;
            let base = HEADER + latest * slot_bytes;
            if sseq == 0
                || width == 0
                || stride < width * 4
                || stride * height > slot_bytes
                || base + stride * height > map.len()
            {
                continue;
            }
            let mut grid = Vec::with_capacity((width / GRID + 1) * (height / GRID + 1));
            for y in (0..height).step_by(GRID) {
                let row = base + y * stride;
                for x in (0..width).step_by(GRID) {
                    let p = row + x * 4;
                    grid.push(u32::from_le_bytes(map[p..p + 4].try_into().unwrap()));
                }
            }
            if Self::slot_seq(map, d) == sseq {
                return Some((sseq, grid));
            }
        }
        None
    }

    /// The screen before an action, for `settle` to compare with: frames are wanted from here on, and a present
    /// simfb held while no one read is let through first, so the mark is the screen as it is now.
    pub fn mark(&mut self) -> Option<Vec<u32>> {
        self.catch_up();
        self.sample().map(|(_, g)| g)
    }

    /// Waits for the screen to settle after an action: until it has not moved for `quiet` (or, when it has not moved
    /// at all, for `react`), never before `min` and never after `cap`. "Moved" means more than `MOVED` of the grid
    /// changed, so a blinking cursor, the status bar's clock or a spinner does not keep it waiting. A fade, which
    /// changes too little from one frame to the next, moves it once it has changed enough from where it was, and keeps
    /// it waiting while each frame still differs from the last.
    pub fn settle(&mut self, before: Option<&[u32]>, w: Settle) -> Settled {
        self.settle_since(before, Instant::now(), w, |_| false)
    }

    /// The same for an action that was over at `start`, a while ago: the times count from then. `works` says whether the
    /// app works on one thing all through the time it is given. What it does for longer than a moment is what the action
    /// asked for, most likely, and shows when it is done: the screen settles after that.
    pub fn settle_since(
        &mut self,
        before: Option<&[u32]>,
        start: Instant,
        w: Settle,
        works: impl FnMut(Duration) -> bool,
    ) -> Settled {
        self.settle_with(before, start, w, works, |_| {}).0
    }

    /// The same, with the screen as `read` gives it once it has settled. It is read in the last moments of the wait, so
    /// that nobody waits for it after that, and again only if it may be another one by then: something was drawn since,
    /// and what was read does not say that it `holds`.
    pub fn settle_reading<T>(
        &mut self,
        before: Option<&[u32]>,
        start: Instant,
        w: Settle,
        works: impl FnMut(Duration) -> bool,
        mut read: impl FnMut() -> T,
        holds: impl Fn(&T) -> bool,
    ) -> (Settled, T) {
        let mut last = None;
        let (settled, since_it_moved) = self.settle_with(before, start, w, works, |ring| {
            let drawn = ring.drawn();
            last = Some((drawn, read()));
        });
        let held_back = |drawn: (u64, bool)| drawn.1;
        let last = last
            .filter(|_| since_it_moved)
            .filter(|(drawn, t)| (!held_back(*drawn) && *drawn == self.drawn()) || holds(t))
            .map(|(_, t)| t);
        (settled, last.unwrap_or_else(read))
    }

    /// `settle_since`, which calls `soon` each time the screen has been still for so long that half of `quiet` is left
    /// to wait. Also whether it did since the screen last moved (not if this process was held up for that long).
    fn settle_with(
        &mut self,
        before: Option<&[u32]>,
        start: Instant,
        w: Settle,
        mut works: impl FnMut(Duration) -> bool,
        mut soon: impl FnMut(&mut Self),
    ) -> (Settled, bool) {
        let mut prev = self.sample();
        let mut changed = matches!((before, &prev), (Some(b), Some((_, p))) if moved(b, p));
        // it moved before this look at it, and not after its newest frame came
        let mut last_move = changed.then(|| {
            let now = Instant::now();
            now.checked_sub(self.newest_age())
                .map_or(now, |t| t.max(start))
        });
        let mut first_move = None;
        // when the app was done with something long
        let mut worked = None;
        // `soon` was called since the screen last moved
        let mut told = false;
        // the screen as it was when it last moved, to add up changes too small to see from frame to frame
        let mut anchor = before
            .map(<[u32]>::to_vec)
            .or_else(|| prev.as_ref().map(|(_, g)| g.clone()));
        loop {
            let now = start.elapsed();
            if now >= w.cap {
                let settled = Settled {
                    changed,
                    quiet: false,
                    waited: now,
                    first_move,
                    seen: prev.is_some(),
                };
                return (settled, told);
            }
            let quiet = |since: Option<Instant>| {
                since.map_or(Duration::ZERO, |t| w.quiet.saturating_sub(t.elapsed()))
            };
            let left = if changed {
                quiet(last_move)
            } else {
                w.react.saturating_sub(now)
            }
            .max(quiet(worked))
            .max(w.min.saturating_sub(now));
            let ahead = w.quiet / 2;
            let look = left <= ahead && !told;
            let busy = (look || left.is_zero()) && works(LONG);
            if left.is_zero() && !busy {
                let settled = Settled {
                    changed,
                    // nothing read: not known to be still
                    quiet: prev.is_some(),
                    waited: now,
                    first_move,
                    seen: prev.is_some(),
                };
                return (settled, told);
            }
            let seen = prev.as_ref().map_or_else(|| self.seq(), |(s, _)| *s);
            if busy {
                while start.elapsed() < w.cap && works(LONG) {}
                worked = Some(Instant::now());
                told = false;
            } else if look {
                told = true;
                soon(self);
            } else {
                let left = if told { left } else { left - ahead };
                self.wait(seen, left.min(w.cap - now).max(Duration::from_millis(1)));
            }
            let cur = self.sample();
            if let (Some((s0, a)), Some((s1, b))) = (&prev, &cur) {
                if s0 != s1 && (moved(a, b) || anchor.as_deref().is_some_and(|g| moved(g, b))) {
                    if !changed {
                        first_move = Some(start.elapsed());
                    }
                    changed = true;
                    last_move = Some(Instant::now());
                    told = false;
                    anchor = Some(b.clone());
                } else if s0 != s1 && changed && drifted(a, b) {
                    // still fading after it moved
                    last_move = Some(Instant::now());
                    told = false;
                }
            } else if prev.is_none() && cur.is_some() {
                // the first frame of a phone that just started drawing
                changed = true;
                last_move = Some(Instant::now());
                told = false;
                anchor = cur.as_ref().map(|(_, g)| g.clone());
            }
            if cur.is_some() {
                prev = cur;
            }
        }
    }

    /// The newest frame, or None (no ring yet, or it changed under every attempt).
    pub fn latest(&mut self) -> Option<Frame> {
        if !self.open() {
            return None;
        }
        self.catch_up();
        let map = self.map.as_ref()?;
        let slots = Self::u32_at(map, 8) as usize;
        let slot_bytes = Self::u32_at(map, 12) as usize;
        for _ in 0..4 {
            let seq = Self::seq_atomic(map).load(Ordering::Acquire);
            let latest = Self::u32_at(map, 40) as usize;
            if seq == 0 || latest >= slots {
                return None;
            }
            let d = 64 + 32 * latest;
            let sseq = Self::slot_seq(map, d);
            let published_ns = u64::from_le_bytes(map[d + 8..d + 16].try_into().unwrap());
            let width = Self::u32_at(map, d + 16) as usize;
            let height = Self::u32_at(map, d + 20) as usize;
            let stride = Self::u32_at(map, d + 24) as usize;
            let base = HEADER + latest * slot_bytes;
            if sseq == 0
                || width == 0
                || stride < width * 4
                || stride * height > slot_bytes
                || base + stride * height > map.len()
            {
                continue;
            }
            let mut bgra = vec![0u8; width * 4 * height];
            for y in 0..height {
                let src = base + y * stride;
                bgra[y * width * 4..(y + 1) * width * 4]
                    .copy_from_slice(&map[src..src + width * 4]);
            }
            if Self::slot_seq(map, d) == sseq {
                return Some(Frame {
                    width,
                    height,
                    seq: sseq,
                    published_ns,
                    bgra,
                });
            }
        }
        None
    }
}

/// Keeps a phone drawing for as long as it lives, though nobody reads the frames: a test's animations go as they would
/// before a person's eyes.
pub struct KeepDrawing(#[allow(dead_code)] mpsc::Sender<()>);

impl KeepDrawing {
    /// None when the phone has no ring to say so in.
    pub fn on(dev: &Device) -> Option<Self> {
        Some(Self::at(&dev.ring_path().ok()?))
    }

    fn at(path: &Path) -> Self {
        let mut ring = Ring::new(path);
        let (alive, gone) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                ring.keep_drawing(); // opens it again each time: a phone that restarts has a new ring
                if gone.recv_timeout(WANT_FOR / 3) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
        });
        Self(alive)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    const W: usize = 64;
    const H: usize = 64;

    /// A ring as simfb lays it out (version 2: no `want_ns`), with two slots of W x H.
    struct Fake {
        path: PathBuf,
        seq: u64,
    }

    impl Fake {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("agent-sim-ring-{}-{name}", std::process::id()));
            let slot = W * H * 4;
            let mut buf = vec![0u8; HEADER + 2 * slot];
            buf[..4].copy_from_slice(MAGIC);
            buf[4..8].copy_from_slice(&2u32.to_le_bytes());
            buf[8..12].copy_from_slice(&2u32.to_le_bytes());
            buf[12..16].copy_from_slice(&(slot as u32).to_le_bytes());
            std::fs::write(&path, buf).unwrap();
            let mut f = Self { path, seq: 0 };
            f.publish(0, 0);
            f
        }

        /// Publishes a frame of one colour, with a `box_px` square of another in its corner.
        fn publish(&mut self, colour: u8, box_px: usize) {
            let slot = W * H * 4;
            self.seq += 1;
            let i = (self.seq % 2) as usize;
            let mut px = vec![colour; slot];
            // from (1, 1): a small box like a cursor mostly falls between the sampled pixels, as on a real screen
            for y in 1..1 + box_px {
                for x in 1..1 + box_px {
                    let p = (y * W + x) * 4;
                    px[p..p + 4].copy_from_slice(&[255 - colour; 4]);
                }
            }
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path)
                .unwrap();
            f.write_all_at(&px, (HEADER + i * slot) as u64).unwrap();
            let d = 64 + 32 * i;
            let mut desc = [0u8; 32];
            desc[..8].copy_from_slice(&self.seq.to_le_bytes());
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            desc[8..16].copy_from_slice(&(now.as_nanos() as u64).to_le_bytes());
            desc[16..20].copy_from_slice(&(W as u32).to_le_bytes());
            desc[20..24].copy_from_slice(&(H as u32).to_le_bytes());
            desc[24..28].copy_from_slice(&((W * 4) as u32).to_le_bytes());
            f.write_all_at(&desc, d as u64).unwrap();
            f.write_all_at(&(i as u32).to_le_bytes(), 40).unwrap();
            f.write_all_at(&self.seq.to_le_bytes(), 32).unwrap();
            // wake readers on the sequence word, as simfb does
            #[cfg(target_os = "linux")]
            {
                // SAFETY: the test owns the file; the map is only used for the word's address, and FUTEX_WAKE only
                // uses that address, inside the live map.
                #[allow(unsafe_code)]
                unsafe {
                    let map = memmap2::MmapMut::map_mut(&f).unwrap();
                    libc::syscall(
                        libc::SYS_futex,
                        map.as_ptr().add(32),
                        libc::FUTEX_WAKE,
                        i32::MAX,
                    );
                }
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    const QUICK: Settle = Settle {
        react: Duration::from_millis(150),
        quiet: Duration::from_millis(150),
        min: Duration::ZERO,
        cap: Duration::from_millis(1500),
    };

    /// For what has to happen within the wait: on a busy machine a thread can be late by more than QUICK waits.
    const PATIENT: Settle = Settle {
        react: Duration::from_millis(600),
        quiet: Duration::from_millis(600),
        min: Duration::ZERO,
        cap: Duration::from_secs(10),
    };

    #[test]
    fn small_changes_do_not_count_as_movement() {
        let a: Vec<u32> = vec![0; 1000];
        let mut b = a.clone();
        b[..3].fill(0x00ff_ffff); // 0.3%: a cursor
        assert!(!moved(&a, &b));
        b[..10].fill(0x00ff_ffff); // 1%
        assert!(moved(&a, &b));
        let mut c = a.clone();
        c.iter_mut().for_each(|p| *p = 0x0010_1010); // noise under CHANNEL everywhere
        assert!(!moved(&a, &c));
    }

    #[test]
    fn a_still_screen_settles_after_react() {
        let fake = Fake::new("still");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        let s = ring.settle(before.as_deref(), QUICK);
        assert!(s.quiet && !s.changed);
        assert!(s.waited >= QUICK.react, "{:?}", s.waited);
    }

    #[test]
    fn waits_for_movement_to_stop() {
        let mut fake = Fake::new("moving");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        // the screen moves for 400 ms in 50 ms steps, then stops
        let t = std::thread::spawn(move || {
            for i in 0..8u8 {
                std::thread::sleep(Duration::from_millis(50));
                fake.publish(if i % 2 == 0 { 200 } else { 40 }, 0);
            }
            fake
        });
        let s = ring.settle(before.as_deref(), PATIENT);
        let _fake = t.join().unwrap();
        assert!(s.quiet && s.changed, "{s:?}");
        assert!(s.waited >= Duration::from_millis(950), "{:?}", s.waited);
    }

    #[test]
    fn a_slow_fade_is_waited_out() {
        let mut fake = Fake::new("fade");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        // a level every 20 ms for 1.2 s: no frame is far from the last, but the screen goes from black to grey, and it
        // takes longer than `quiet` until it is far from where it was
        let t = std::thread::spawn(move || {
            for i in 1..=60u8 {
                std::thread::sleep(Duration::from_millis(20));
                fake.publish(i, 0);
            }
            fake
        });
        let s = ring.settle(
            before.as_deref(),
            Settle {
                react: Duration::from_secs(3),
                quiet: Duration::from_millis(400),
                ..PATIENT
            },
        );
        let _fake = t.join().unwrap();
        assert!(s.quiet && s.changed, "{s:?}");
        assert!(s.waited >= Duration::from_millis(1200), "{:?}", s.waited);
    }

    #[test]
    fn what_settled_since_the_action_is_not_waited_for_again() {
        let mut fake = Fake::new("since");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        let done = Instant::now();
        fake.publish(200, 0);
        std::thread::sleep(PATIENT.quiet + Duration::from_millis(100));
        // it has moved, and been still for longer than `quiet`
        let look = Instant::now();
        let s = ring.settle_since(before.as_deref(), done, PATIENT, |_| false);
        assert!(s.quiet && s.changed, "{s:?}");
        assert!(look.elapsed() < PATIENT.quiet, "{s:?}");
        // it has not moved for longer than `react`
        let before = ring.mark();
        let look = Instant::now();
        let s = ring.settle_since(before.as_deref(), done, PATIENT, |_| false);
        assert!(s.quiet && !s.changed, "{s:?}");
        assert!(look.elapsed() < PATIENT.react, "{s:?}");
        // it moved a moment ago: what is left of `quiet`
        let look = Instant::now();
        fake.publish(40, 0);
        let s = ring.settle_since(before.as_deref(), done, PATIENT, |_| false);
        assert!(s.quiet && s.changed, "{s:?}");
        assert!(
            look.elapsed() >= PATIENT.quiet - Duration::from_millis(20),
            "{s:?}"
        );
    }

    #[test]
    fn an_app_at_work_is_waited_for() {
        let how = Settle {
            react: Duration::from_millis(100),
            quiet: Duration::from_millis(300),
            min: Duration::ZERO,
            cap: Duration::from_secs(20),
        };
        let mut fake = Fake::new("works");
        let mut ring = Ring::new(&fake.path);
        // it works for longer than a screen has to begin to move, and then shows what it was at
        let start = Instant::now();
        let mut shown = None;
        let works = |time: Duration| {
            if start.elapsed() < Duration::from_millis(400) {
                std::thread::sleep(time);
                return true;
            }
            shown.get_or_insert_with(|| {
                fake.publish(200, 0);
                start.elapsed()
            });
            false
        };
        let read = || start.elapsed();
        let (s, read) = ring.settle_reading(None, start, how, works, read, |_| false);
        let shown = shown.unwrap();
        assert!(s.changed && s.quiet && read > shown, "{s:?} {read:?}");
        assert!(s.waited >= shown + how.quiet, "{s:?} {shown:?}");
        // one that is never done
        let works = |time| {
            std::thread::sleep(time);
            true
        };
        let s = ring.settle_since(None, Instant::now(), QUICK, works);
        assert!(!s.changed && !s.quiet && s.waited >= QUICK.cap, "{s:?}");
    }

    #[test]
    fn the_screen_is_read_before_the_wait_is_over() {
        let mut fake = Fake::new("reading");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        let start = Instant::now();
        // nothing moves: read once, in time for the end
        let mut reads = Vec::new();
        let read = |reads: &mut Vec<Duration>| {
            std::thread::sleep(Duration::from_millis(20));
            reads.push(start.elapsed());
            reads.len()
        };
        let (s, n) = ring.settle_reading(
            before.as_deref(),
            start,
            PATIENT,
            |_| false,
            || read(&mut reads),
            |_| false,
        );
        assert!(s.quiet && !s.changed && n == 1, "{s:?} {n}");
        assert!(reads[0] < s.waited, "{reads:?} {s:?}");
        // something small is drawn after that: read again unless what was read holds
        for (holds, want) in [(true, 1), (false, 2)] {
            let mut n = 0;
            let (s, got) = ring.settle_reading(
                None,
                Instant::now(),
                PATIENT,
                |_| false,
                || {
                    n += 1;
                    fake.publish(0, n);
                    n
                },
                |_| holds,
            );
            assert!(!s.changed && got == want, "{s:?} {got}");
        }
        // it moves after it was read: what was read before is of no use, whatever it says
        let mut n = 0;
        let (s, got) = ring.settle_reading(
            None,
            Instant::now(),
            PATIENT,
            |_| false,
            || {
                n += 1;
                if n == 1 {
                    fake.publish(200, 0);
                }
                n
            },
            |_| true,
        );
        assert!(s.changed && s.quiet && got == 2, "{s:?} {got}");
    }

    #[test]
    fn a_wait_says_whether_it_told_since_the_screen_moved() {
        let mut fake = Fake::new("told");
        let mut ring = Ring::new(&fake.path);
        let mut times = 0;
        let (s, told) = ring.settle_with(
            None,
            Instant::now(),
            PATIENT,
            |_| false,
            |_| {
                times += 1;
                // it moves meanwhile, once
                if times == 1 {
                    fake.publish(200, 0);
                }
            },
        );
        assert!(s.quiet && s.changed && told && times == 2, "{s:?} {times}");
        // the movement is seen as the time is over: nobody was told since
        let cap = Settle {
            cap: PATIENT.react,
            ..PATIENT
        };
        let (s, told) = ring.settle_with(
            None,
            Instant::now(),
            cap,
            |_| false,
            |_| {
                std::thread::sleep(PATIENT.react);
                fake.publish(40, 0);
            },
        );
        assert!(!s.quiet && s.changed && !told, "{s:?}");
    }

    #[test]
    fn no_frames_is_not_a_still_screen() {
        let mut ring = Ring::new(&std::env::temp_dir().join("agent-sim-ring-none"));
        let before = ring.mark();
        let s = ring.settle(before.as_deref(), QUICK);
        assert!(!s.quiet && !s.seen);
    }

    #[test]
    fn an_endless_animation_stops_at_the_cap() {
        let mut fake = Fake::new("endless");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut i = 0u8;
            while !stop2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(40));
                i = i.wrapping_add(97); // every frame, and every few frames, far from the last
                fake.publish(i, 0);
            }
        });
        let endless = Settle {
            cap: QUICK.cap,
            ..PATIENT
        };
        let s = ring.settle(before.as_deref(), endless);
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert!(!s.quiet && s.changed, "{s:?}");
        assert!(s.waited >= endless.cap);
    }

    #[test]
    fn a_blinking_cursor_does_not_hold_it_up() {
        let mut fake = Fake::new("cursor");
        let mut ring = Ring::new(&fake.path);
        let before = ring.mark();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut on = false;
            while !stop2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(40));
                on = !on;
                // a 2x2 box in a 64x64 frame
                fake.publish(0, if on { 2 } else { 0 });
            }
        });
        let s = ring.settle(before.as_deref(), QUICK);
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert!(s.quiet && !s.changed, "{s:?}");
    }

    #[test]
    fn a_look_at_a_resting_screen_waits_for_the_next_frame() {
        let mut fake = Fake::new("rest");
        let file = OpenOptions::new().write(true).open(&fake.path).unwrap();
        let stale = |ns: u64| file.write_all_at(&ns.to_le_bytes(), STALE_NS as u64);
        let mut ring = Ring::new(&fake.path);
        let mut look = || {
            let start = Instant::now();
            (ring.latest().unwrap().bgra[0], start.elapsed())
        };
        assert_eq!(look().0, 0);
        stale(u64::MAX).unwrap(); // it rests
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                stale(now_ns()).unwrap(); // it goes on, and the first frame since comes
                std::thread::sleep(Duration::from_millis(50));
                fake.publish(9, 0);
            });
            assert_eq!(look().0, 9);
        });
        assert!(look().1 < CATCH_UP / 2, "this frame is new");
        // another rest, and nothing new to draw after it: not waited for long, nor twice
        stale(now_ns()).unwrap();
        let (colour, took) = look();
        assert!(colour == 9 && took > CATCH_UP / 2, "{took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(look().1 < CATCH_UP / 2);
    }

    #[test]
    fn a_test_run_keeps_the_phone_drawing() {
        let fake = Fake::new("draw");
        let field = |at: usize| {
            let b = std::fs::read(&fake.path).unwrap();
            u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
        };
        let file = OpenOptions::new().write(true).open(&fake.path).unwrap();
        file.write_all_at(&WANT_VERSION.to_le_bytes(), 4).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let drawing = KeepDrawing::at(&fake.path);
        std::thread::sleep(Duration::from_millis(1300));
        let until = field(DRAW_NS);
        assert!(until > (now + WANT_FOR).as_nanos() as u64, "stamped again");
        assert_eq!(field(WANT_NS), 0, "simfb need not copy the frames");
        drop(drawing);
        std::thread::sleep(Duration::from_millis(1300));
        assert!(field(DRAW_NS) - until < 1_000_000_000, "it ended");
    }
}
