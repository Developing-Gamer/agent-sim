//! The answers of the library agent-sim loads into the phone's processes (hooks/ax.c): files it writes beside their
//! names in the phone's tmp/agent-sim and renames into place. It then rings a bell, so that whoever waits for one looks
//! at once instead of every few milliseconds: a counter in a file both sides map (`bell`), whose waiters it wakes.
//! (Not inotify: every process of a phone takes an instance, and Linux gives a user 128.)
//!
//! The same file counts what each process's main thread does. A process shows what it showed as long as its count is
//! what it was, and a wait for the screen to change can sleep until one moves.

use crate::device::Device;
use crate::phone;
use anyhow::{Context, Result};
use memmap2::Mmap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The bell's file: a page of 32-bit words (`Bell` in hooks/ax.c). The first counts the answers so far.
const BELL_BYTES: u64 = 4096;
/// Counts the passes of all main threads, while somebody watches.
const PASSES: usize = 4;
/// Until when somebody does (Unix ms, 64 bits).
const WATCHED: u64 = 8;
/// Counts the keys that the process in `KEYS_OF` is done with.
const KEYS: usize = 16;
const KEYS_OF: u64 = 20;
/// Until when no key is held (Unix ms, 64 bits).
const LET_GO: u64 = 24;
/// From here on, a pid and the count of its main thread: for each process one of the `TRIES` slots from its pid on.
const MAINS: usize = 64;
const SLOTS: usize = 504;
const TRIES: usize = 16;
/// How long one stamp in `WATCHED` lasts.
const WATCH_FOR: Duration = Duration::from_secs(3);
/// How often a wait looks by itself: where no bell was ever rung (the phone runs an older hook), and where it was.
const LOOK: Duration = Duration::from_millis(25);
const LOOK_WITH_BELL: Duration = Duration::from_millis(250);

/// A main thread that works on one and the same thing for longer than this holds up what comes in (a frame takes 17 ms),
/// and how often `free_for` looks at it.
const HOLDS_UP: Duration = Duration::from_millis(25);
const LOOK_AT_MAIN: Duration = Duration::from_millis(4);

/// The time `from_now` in the Unix ms the hook reads.
fn unix_ms(from_now: Duration) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    (now.unwrap_or_default() + from_now).as_millis() as u64
}

/// The directory the answers arrive in.
pub struct Answers {
    dir: PathBuf,
    bell: Option<(File, Mmap)>,
}

impl Answers {
    pub fn open(dev: &Device) -> Result<Self> {
        Self::at(phone::data_dir(dev).join("tmp/agent-sim"))
    }

    fn at(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            bell: map_bell(&dir.join("bell")),
            dir,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The 32-bit word at byte `at` of the bell's page.
    fn word(&self, at: usize) -> Option<&AtomicU32> {
        let page = &self.bell.as_ref()?.1;
        let word = page.get(at..at + 4)?.as_ptr() as *const AtomicU32;
        // SAFETY: the map starts at a page, `at` is a multiple of 4, and the four bytes lie inside it.
        #[allow(unsafe_code)]
        Some(unsafe { &*word })
    }

    fn rung(&self) -> Option<&AtomicU32> {
        self.word(0)
    }

    /// What the main thread of `pid` (Darling's) did: even while it sleeps, odd while it works, and never again the same
    /// after it did something. None when it does not say (an older hook, or a process still starting).
    pub fn count(&self, pid: u32) -> Option<u32> {
        (0..TRIES).find_map(|i| {
            let at = MAINS + (pid as usize + i) % SLOTS * 8;
            (self.word(at)?.load(Ordering::SeqCst) == pid)
                .then(|| self.word(at + 4).map(|n| n.load(Ordering::SeqCst)))?
        })
    }

    /// Sleeps until one of the processes in `seen` did something since its count was the one there (and is done with it),
    /// or `timeout` passes: whether one has.
    pub fn changed(&self, seen: &[(u32, u32)], timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            self.watch();
            let passes = self.word(PASSES).map(|w| w.load(Ordering::SeqCst));
            let did = |&(pid, n): &(u32, u32)| match self.count(pid) {
                Some(now) => now != n && now % 2 == 0,
                None => n != 0, // its place went to another process: it is gone
            };
            if seen.iter().any(did) {
                return true;
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return false;
            }
            match (self.word(PASSES), passes) {
                (Some(w), Some(n)) => crate::ring::futex_wait(w, n, left.min(WATCH_FOR / 2)),
                _ => std::thread::sleep(left.min(LOOK)),
            }
        }
    }

    /// Has the process `pid` count the keys it is done with from now on (it is with a key when that was let go and what it
    /// does is done), and returns the count so far. None when the phone's processes do not count (an older hook).
    pub fn count_keys(&self, pid: u32) -> Option<u32> {
        let n = self.word(KEYS)?.load(Ordering::SeqCst);
        let page = &self.bell.as_ref()?.0;
        (n != 0 && page.write_all_at(&pid.to_le_bytes(), KEYS_OF).is_ok()).then_some(n)
    }

    /// Waits until it is done with `more` keys than when the count was `n`: whether it is. It gets `time` for that, which
    /// does not run while its main thread is in the middle of something else.
    pub fn keys_done(&self, pid: u32, n: u32, more: u32, time: Duration) -> bool {
        const LONGEST: Duration = Duration::from_secs(20);
        let start = Instant::now();
        let mut free = start;
        while let Some(word) = self.word(KEYS) {
            let (count, now) = (word.load(Ordering::SeqCst), Instant::now());
            if count.wrapping_sub(n) >= more {
                return true;
            }
            if self.busy(pid) {
                free = now;
            }
            if now - free >= time || now - start >= LONGEST {
                break;
            }
            crate::ring::futex_wait(word, count, time.min(LOOK_WITH_BELL));
        }
        false
    }

    /// Tells the apps whether a key is held down. A held key repeats, and an app that is busy hears late that it was let
    /// go. That none is held is good for half a minute: keys can come from elsewhere, too.
    pub fn key_held(&self, held: bool) {
        const GOOD_FOR: Duration = Duration::from_secs(30);
        let until = if held { 0 } else { unix_ms(GOOD_FOR) };
        if let Some((page, _)) = &self.bell {
            let _ = page.write_all_at(&until.to_le_bytes(), LET_GO);
        }
    }

    /// Whether the main thread of `pid` is in the middle of something.
    pub fn busy(&self, pid: u32) -> bool {
        self.count(pid).is_some_and(|n| n % 2 == 1)
    }

    /// Whether the main thread of `pid` (`linux` to Linux) works on one and the same thing all through `time`. One that
    /// waits for another process, hangs or was stopped does not work: it runs on no processor and waits for none.
    pub fn works(&self, pid: u32, linux: u32, time: Duration) -> bool {
        let Some(n) = self.count(pid).filter(|n| n % 2 == 1) else {
            return false;
        };
        let before = work_so_far(linux);
        !self.changed(&[(pid, n)], time)
            && self.count(pid) == Some(n)
            && matches!((before, work_so_far(linux)), (Some(a), Some(b)) if b.saturating_sub(a) > time / 4)
    }

    /// The counts of `pids`; None when one of them has none.
    pub fn counts(&self, pids: &[u32]) -> Option<Vec<(u32, u32)>> {
        pids.iter().map(|&p| Some((p, self.count(p)?))).collect()
    }

    /// Waits until the main threads of `pids` have done nothing for `quiet`, but no longer than `timeout`. False when one
    /// does not say what it does.
    pub fn rests(&self, pids: &[u32], quiet: Duration, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            let Some(now) = self.counts(pids) else {
                return false;
            };
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            let idle = now.iter().all(|(_, n)| n % 2 == 0);
            let did = self.changed(&now, if idle { quiet.min(left) } else { left });
            if idle && !did && self.counts(pids).as_ref() == Some(&now) {
                return true;
            }
        }
    }

    /// Waits until the main thread of `pid` was free for `time`, but no longer than `most`. What it is sent while it is in
    /// the middle of something long it takes when it is done with that, all of it at once.
    pub fn free_for(&self, pid: u32, time: Duration, most: Duration) {
        let works = |count: Option<u32>| count.is_some_and(|n| n % 2 == 1);
        let start = Instant::now();
        // what it is at and since when, and since when it is free
        let (mut last, mut since, mut free) = (self.count(pid), start, start);
        // (nobody knows for how long it was at that before)
        let mut held_up = works(last);
        loop {
            let (now, count) = (Instant::now(), self.count(pid));
            if count != last {
                if held_up {
                    free = now;
                }
                (last, since, held_up) = (count, now, false);
            } else if works(count) && now - since > HOLDS_UP {
                held_up = true;
            }
            let left = most.saturating_sub(now - start);
            if (!held_up && now - free >= time) || left.is_zero() {
                return;
            }
            std::thread::sleep(LOOK_AT_MAIN.min(left));
        }
    }

    /// The app in front, or what draws over it for another process (a picker), as SpringBoard last told it.
    pub fn front(&self) -> Result<Option<u32>> {
        let (app, over) = self.front_and_over()?;
        Ok(over.or(app))
    }

    /// Both of them.
    pub fn front_and_over(&self) -> Result<(Option<u32>, Option<u32>)> {
        let front: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(self.dir.join("front.json"))?)?;
        if front["locked"].as_bool().unwrap_or(false) {
            return Ok((None, None));
        }
        let pid = |k: &str| front[k].as_u64().filter(|p| *p > 0).map(|p| p as u32);
        Ok((pid("pid"), pid("hosted_pid")))
    }

    /// Has the phone's processes wake those who wait for `PASSES`, for a while.
    fn watch(&self) {
        if let Some((file, _)) = &self.bell {
            let _ = file.write_all_at(&unix_ms(WATCH_FOR).to_le_bytes(), WATCHED);
        }
    }

    /// Looks with `look` each time an answer arrives, until it finds something or `timeout` passes.
    pub fn until<T>(&self, timeout: Duration, mut look: impl FnMut() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        loop {
            // counted before looking: an answer that arrives in between is not slept through
            let seen = self.rung().map(|b| b.load(Ordering::Acquire));
            if let Some(found) = look() {
                return Some(found);
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return None;
            }
            match (self.rung(), seen) {
                (Some(bell), Some(n)) if n > 0 => {
                    crate::ring::futex_wait(bell, n, left.min(LOOK_WITH_BELL));
                }
                (Some(bell), Some(n)) => crate::ring::futex_wait(bell, n, left.min(LOOK)),
                _ => std::thread::sleep(left.min(LOOK)),
            }
        }
    }

    /// The answer in the file `answer` to the request in the file `req`, which the hook removes as it takes it. None when
    /// that has not happened after `take`: the request is withdrawn. One that was taken is at work, however long that
    /// takes (up to `work`), and is not to be made again.
    pub fn reply(
        &self,
        req: &str,
        answer: &str,
        (take, work): (Duration, Duration),
        alive: impl Fn() -> bool,
    ) -> Result<Option<String>> {
        let (req, answer) = (self.dir.join(req), self.dir.join(answer));
        let read = || std::fs::read_to_string(&answer).ok();
        let text = self.until(take, read);
        if text.is_some() || std::fs::remove_file(req).is_ok() {
            return Ok(text);
        }
        // the app ended (Some(None)), or answered just before it did
        self.until(work, || {
            let ended = !alive();
            read().map(Some).or_else(|| ended.then_some(None))
        })
        .flatten()
        .map(Some)
        .context(
            "the app has taken what was sent to it but does not answer: it has ended, or it hangs",
        )
    }

    /// The content of `name`, as soon as it is there.
    pub fn read(&self, name: &str, timeout: Duration) -> Result<String> {
        let path = self.dir.join(name);
        self.until(timeout, || std::fs::read_to_string(&path).ok())
            .with_context(|| {
                format!(
                    "no answer from the phone ({} did not appear); are agent-sim's hooks loaded (scripts/phone.sh)?",
                    path.display()
                )
            })
    }
}

/// How long the main thread of this process of Linux has run, or was ready to and waited for a processor.
fn work_so_far(linux: u32) -> Option<Duration> {
    let stat = std::fs::read_to_string(format!("/proc/{linux}/task/{linux}/schedstat")).ok()?;
    let mut ns = stat.split_whitespace().map_while(|n| n.parse().ok());
    Some(Duration::from_nanos(ns.next()?) + Duration::from_nanos(ns.next()?))
}

/// Maps the bell, making it when neither side has yet. None when it cannot be: waits then look every 25 ms.
fn map_bell(path: &Path) -> Option<(File, Mmap)> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    if file.metadata().ok()?.len() < BELL_BYTES {
        file.set_len(BELL_BYTES).ok()?;
    }
    // SAFETY: the file is only ever read through this map, as atomic words; nothing makes it shorter.
    #[allow(unsafe_code)]
    let map = unsafe { Mmap::map(&file) }.ok()?;
    Some((file, map))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(name: &str) -> Answers {
        let dir =
            std::env::temp_dir().join(format!("agent-sim-hook-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Answers::at(dir).unwrap()
    }

    #[test]
    fn an_answer_is_read_as_it_arrives() {
        let a = answers("arrives");
        let dir = a.dir().to_path_buf();
        let start = Instant::now();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            std::fs::write(dir.join("x.json.tmp"), "half").unwrap();
            std::thread::sleep(Duration::from_millis(20));
            std::fs::write(dir.join("x.json.tmp"), "whole").unwrap();
            std::fs::rename(dir.join("x.json.tmp"), dir.join("x.json")).unwrap();
        });
        assert_eq!(a.read("x.json", Duration::from_secs(5)).unwrap(), "whole");
        assert!(start.elapsed() < Duration::from_secs(1));
        writer.join().unwrap();
        // one that is there already needs no wait
        assert_eq!(a.read("x.json", Duration::ZERO).unwrap(), "whole");
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[test]
    fn an_answer_that_never_comes_ends_at_the_timeout() {
        let a = answers("never");
        let start = Instant::now();
        let e = a.read("y.json", Duration::from_millis(60)).unwrap_err();
        assert!(e.to_string().contains("y.json did not appear"), "{e}");
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(60) && took < Duration::from_secs(2));
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[test]
    fn keys_are_waited_for_until_an_app_is_done_with_them() {
        let a = answers("keys");
        let count = |n: u32| {
            let page = OpenOptions::new().write(true).open(a.dir().join("bell"));
            page.unwrap()
                .write_all_at(&n.to_le_bytes(), KEYS as u64)
                .unwrap();
        };
        let ms = Duration::from_millis;
        assert_eq!(a.count_keys(123), None); // no hook that counts them
        count(7);
        assert_eq!(a.count_keys(123), Some(7));
        let of = a.word(KEYS_OF as usize).unwrap();
        assert_eq!(of.load(Ordering::SeqCst), 123);
        assert!(a.keys_done(123, 7, 0, Duration::ZERO));
        assert!(!a.keys_done(123, 7, 1, ms(30)));
        count(8);
        assert!(a.keys_done(123, 7, 1, Duration::ZERO));
        assert!(!a.keys_done(123, 7, 2, ms(30)));
        // past the largest number
        count(1);
        assert!(a.keys_done(123, u32::MAX, 2, Duration::ZERO));
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_key_is_waited_for_longer_while_the_app_is_at_something_else() {
        let a = answers("busy-key");
        let main = MAINS + 7 * 8;
        for (at, n) in [(KEYS, 1), (main, 7), (main + 4, 3)] {
            put(&a, at, n);
        }
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                put(&a, KEYS, 2);
            });
            assert!(a.keys_done(7, 1, 1, Duration::from_millis(30)));
        });
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[test]
    fn the_apps_are_told_whether_a_key_is_held() {
        let a = answers("held");
        let let_go = || {
            let mut until = [0; 8];
            let (page, _) = a.bell.as_ref().unwrap();
            page.read_exact_at(&mut until, LET_GO).unwrap();
            u64::from_le_bytes(until)
        };
        assert_eq!(let_go(), 0); // nobody said anything: a key repeats as iOS sees it
        a.key_held(false);
        assert!(let_go() > unix_ms(Duration::from_secs(25)));
        a.key_held(true);
        assert_eq!(let_go(), 0);
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[test]
    fn a_request_that_was_taken_is_waited_for() {
        let a = answers("reply");
        let ask = |taken: Option<u64>, answered: Option<u64>, alive: bool| {
            let (dir, ms) = (a.dir().to_path_buf(), Duration::from_millis);
            std::fs::write(dir.join("cmd"), "insert").unwrap();
            let _ = std::fs::remove_file(dir.join("said"));
            std::thread::scope(|s| {
                s.spawn(|| {
                    if let Some(t) = taken {
                        std::thread::sleep(ms(t));
                        std::fs::remove_file(dir.join("cmd")).unwrap();
                    }
                    if let Some(t) = answered {
                        std::thread::sleep(ms(t));
                        std::fs::write(dir.join("said.tmp"), "ok").unwrap();
                        std::fs::rename(dir.join("said.tmp"), dir.join("said")).unwrap();
                    }
                });
                a.reply("cmd", "said", (ms(60), ms(400)), || alive)
            })
        };
        assert_eq!(ask(Some(0), Some(5), true).unwrap().as_deref(), Some("ok"));
        // long after it was taken
        assert_eq!(
            ask(Some(5), Some(150), true).unwrap().as_deref(),
            Some("ok")
        );
        // never taken: nobody will act on it later
        assert_eq!(ask(None, None, true).unwrap(), None);
        assert!(!a.dir().join("cmd").exists());
        // taken, and then nothing
        assert!(ask(Some(5), None, false).is_err());
        assert!(ask(Some(5), None, true).is_err());
        let _ = std::fs::remove_dir_all(a.dir());
    }

    /// Writes a word of the bell's page and wakes those who wait for it, as the hook does: through another map of the
    /// same file.
    #[cfg(target_os = "linux")]
    fn put(a: &Answers, at: usize, n: u32) {
        let (file, map) = map_bell(&a.dir().join("bell")).unwrap();
        file.write_all_at(&n.to_le_bytes(), at as u64).unwrap();
        // SAFETY: FUTEX_WAKE takes the address of a word in a live map and wakes its waiters.
        #[allow(unsafe_code)]
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                map.as_ptr().add(at),
                libc::FUTEX_WAKE,
                i32::MAX,
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_bell_wakes_a_wait_at_once() {
        let a = answers("bell");
        put(&a, 0, 1);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                std::fs::write(a.dir().join("z.json"), "there").unwrap();
                put(&a, 0, 2);
            });
            let start = Instant::now();
            assert_eq!(a.read("z.json", Duration::from_secs(5)).unwrap(), "there");
            // well before it would have looked by itself
            assert!(start.elapsed() < LOOK_WITH_BELL - Duration::from_millis(50));
        });
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_did_something_ends_the_sleep() {
        let a = answers("counts");
        // pids 7 and 511 want the same place: the second one takes the next
        for (slot, pid, n) in [(7, 7, 20), (8, 511, 4)] {
            put(&a, MAINS + slot * 8, pid);
            put(&a, MAINS + slot * 8 + 4, n);
        }
        assert_eq!(
            (a.count(7), a.count(511), a.count(9)),
            (Some(20), Some(4), None)
        );
        let seen = [(7, 20), (511, 4)];
        let soon = Duration::from_millis(30);
        assert!(!a.changed(&seen, soon));
        // at work: not until it is done
        put(&a, MAINS + 8 * 8 + 4, 5);
        assert!(!a.changed(&seen, soon));
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(soon);
                put(&a, MAINS + 8 * 8 + 4, 6);
                put(&a, PASSES, 1);
            });
            let start = Instant::now();
            assert!(a.changed(&seen, Duration::from_secs(5)));
            assert!(start.elapsed() < Duration::from_secs(1));
        });
        // whoever watches says so to the hook
        let until = std::fs::read(a.dir().join("bell")).unwrap()[8..16].to_vec();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        assert!(u64::from_le_bytes(until.try_into().unwrap()) > now.as_millis() as u64);
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_is_free_unless_it_is_at_one_thing_for_long() {
        let a = answers("free");
        let count = MAINS + 7 * 8 + 4;
        // on a busy machine all of this can take much longer, but not less
        let (ms, long) = (Duration::from_millis, Duration::from_secs(20));
        // `free_for`, while the process's count becomes each of `counts` after that many ms more
        let took = |counts: &[(u32, u64)], time, most| {
            let start = Instant::now();
            std::thread::scope(|s| {
                s.spawn(|| {
                    for &(n, after) in counts {
                        std::thread::sleep(ms(after));
                        put(&a, count, n);
                    }
                });
                a.free_for(7, time, most);
                start.elapsed()
            })
        };
        let within = |t: Duration, least| assert!(t >= ms(least) && t < long / 2, "{t:?}");
        // an older hook, and a process at rest
        within(took(&[], ms(60), long), 60);
        put(&a, count - 4, 7);
        put(&a, count, 2);
        within(took(&[], ms(60), long), 60);
        // in the middle of something: until it is over, and for `time` after that
        put(&a, count, 3);
        within(took(&[(4, 100)], Duration::ZERO, long), 100);
        put(&a, count, 5);
        within(took(&[(6, 100)], ms(60), long), 160);
        // for long at something that begins meanwhile
        within(took(&[(7, 10), (8, 400)], ms(60), long), 470);
        // it hangs
        put(&a, count, 9);
        within(took(&[], ms(20), ms(150)), 150);
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_rests_once_it_is_done() {
        let a = answers("rests");
        let count = MAINS + 7 * 8 + 4;
        // on a busy machine the thread below can be late by more than a moment
        let (quiet, long) = (Duration::from_millis(400), Duration::from_secs(20));
        assert!(!a.rests(&[7], quiet, long)); // an older hook
        put(&a, count - 4, 7);
        put(&a, count, 2);
        let start = Instant::now();
        assert!(a.rests(&[7], quiet, long));
        assert!(start.elapsed() >= quiet && start.elapsed() < long / 2);
        // it is still at work, is done, and soon does something more
        put(&a, count, 3);
        let start = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                for (n, ms) in [(4, 100), (5, 30), (6, 30)] {
                    std::thread::sleep(Duration::from_millis(ms));
                    put(&a, count, n);
                    put(&a, PASSES, n);
                }
            });
            assert!(a.rests(&[7], quiet, long));
            assert_eq!(a.count(7), Some(6));
            assert!(start.elapsed() >= Duration::from_millis(160) + quiet);
        });
        // of two, both have to rest
        put(&a, count + 4, 8);
        put(&a, count + 8, 5);
        let start = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                put(&a, count + 8, 6);
                put(&a, PASSES, 9);
            });
            assert!(a.rests(&[7, 8], quiet, long));
            assert_eq!(a.counts(&[7, 8]), Some(vec![(7, 6), (8, 6)]));
            assert!(start.elapsed() >= Duration::from_millis(100) + quiet);
        });
        assert!(!a.rests(&[7, 9], quiet, long));
        // one that never rests is waited for until the time is over
        put(&a, count, 7);
        let start = Instant::now();
        assert!(a.rests(&[7], quiet, Duration::from_millis(100)));
        assert!(start.elapsed() >= Duration::from_millis(100));
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_works_while_it_is_at_one_thing_and_not_waiting() {
        let a = answers("works");
        let count = MAINS + 7 * 8 + 4;
        put(&a, count - 4, 7);
        let run = |what| {
            let mut sh = std::process::Command::new("sh");
            sh.args(["-c", what]).spawn().unwrap()
        };
        let mut busy = run("while :; do :; done");
        let mut waiting = run("exec sleep 60");
        let time = Duration::from_millis(80);
        for _ in 0..1000 {
            if work_so_far(busy.id()) > Some(time) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        put(&a, count, 2);
        let at_rest = a.works(7, busy.id(), time);
        put(&a, count, 3);
        let works = a.works(7, busy.id(), time);
        let waits = a.works(7, waiting.id(), time);
        // it goes on to something else meanwhile
        let goes_on = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(time / 4);
                put(&a, count, 5);
            });
            a.works(7, busy.id(), time * 5)
        });
        for child in [&mut busy, &mut waiting] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert_eq!(
            (at_rest, works, waits, goes_on),
            (false, true, false, false)
        );
        let _ = std::fs::remove_dir_all(a.dir());
    }

    #[test]
    fn the_app_in_front_is_read_from_springboards_answer() {
        let a = answers("front");
        assert!(a.front().is_err()); // not asked yet
        for (says, pid) in [
            (r#"{"pid": 12, "hosted_pid": 0, "locked": false}"#, Some(12)),
            (r#"{"pid": 12, "hosted_pid": 34}"#, Some(34)),
            (r#"{"pid": 12, "locked": true}"#, None),
            (r#"{"pid": 0}"#, None),
        ] {
            std::fs::write(a.dir().join("front.json"), says).unwrap();
            assert_eq!(a.front().unwrap(), pid, "{says}");
        }
        let picker = r#"{"pid": 12, "hosted_pid": 34}"#;
        std::fs::write(a.dir().join("front.json"), picker).unwrap();
        assert_eq!(a.front_and_over().unwrap(), (Some(12), Some(34)));
        let _ = std::fs::remove_dir_all(a.dir());
    }
}
