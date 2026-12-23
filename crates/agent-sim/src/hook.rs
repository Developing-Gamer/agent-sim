//! The answers of the library agent-sim loads into the phone's processes (hooks/ax.c): files it writes beside their
//! names in the phone's tmp/agent-sim and renames into place. It then rings a bell, so that whoever waits for one looks
//! at once instead of every few milliseconds: a counter in a file both sides map (`bell`), whose waiters it wakes.
//! (Not inotify: every process of a phone takes an instance, and Linux gives a user 128.)

use crate::device::Device;
use crate::phone;
use anyhow::{Context, Result};
use memmap2::Mmap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The bell's file: a page, whose first word counts the answers so far.
const BELL_BYTES: u64 = 4096;
/// How often a wait looks by itself: where no bell was ever rung (the phone runs an older hook), and where it was.
const LOOK: Duration = Duration::from_millis(25);
const LOOK_WITH_BELL: Duration = Duration::from_millis(250);

/// The directory the answers arrive in.
pub struct Answers {
    dir: PathBuf,
    bell: Option<Mmap>,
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

    fn rung(&self) -> Option<&AtomicU32> {
        let page = self.bell.as_ref()?.as_ptr() as *const AtomicU32;
        // SAFETY: the start of a page-aligned map of a whole page is aligned, and inside it.
        #[allow(unsafe_code)]
        let word = unsafe { &*page };
        Some(word)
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

/// Maps the bell, making it when neither side has yet. None when it cannot be: waits then look every 25 ms.
fn map_bell(path: &Path) -> Option<Mmap> {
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
    // SAFETY: the file is only ever read through this map, as an atomic word; nothing makes it shorter.
    #[allow(unsafe_code)]
    unsafe {
        Mmap::map(&file).ok()
    }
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

    /// The bell as the hook rings it: from another map of the same file.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_bell_wakes_a_wait_at_once() {
        let a = answers("bell");
        let ring = |n: u32| {
            let other = map_bell(&a.dir().join("bell")).unwrap();
            std::os::unix::fs::FileExt::write_all_at(
                &OpenOptions::new()
                    .write(true)
                    .open(a.dir().join("bell"))
                    .unwrap(),
                &n.to_le_bytes(),
                0,
            )
            .unwrap();
            // SAFETY: FUTEX_WAKE takes the address of a word in a live map and wakes its waiters.
            #[allow(unsafe_code)]
            unsafe {
                libc::syscall(libc::SYS_futex, other.as_ptr(), libc::FUTEX_WAKE, i32::MAX);
            }
        };
        ring(1);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                std::fs::write(a.dir().join("z.json"), "there").unwrap();
                ring(2);
            });
            let start = Instant::now();
            assert_eq!(a.read("z.json", Duration::from_secs(5)).unwrap(), "there");
            // well before it would have looked by itself
            assert!(start.elapsed() < LOOK_WITH_BELL - Duration::from_millis(50));
        });
        let _ = std::fs::remove_dir_all(a.dir());
    }
}
