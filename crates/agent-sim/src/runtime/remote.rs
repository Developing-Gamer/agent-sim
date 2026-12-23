//! The plain archive of a runtime, read while it downloads.
//!
//! None of it goes to the disk, where writing its 8 GB and reading them back took longer than the download. Several
//! connections fetch and decrypt parts of it a little ahead of the readers, and a part goes once they are past it. One
//! that is read out of turn, like the tables at the end of a disk image, is fetched at once.
use super::aea::{Archive, PROLOGUE, Part};
use super::image::ReadAt;
use anyhow::{Context, Result, bail, ensure};
use memmap2::MmapMut;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// One connection to Apple's CDN gets anything from 60 to 400 MB/s, the same machine 300 to 1000 over eight
const CONNECTIONS: usize = 8;
/// How many parts are kept: 32 MB each, and those near the end that were read out of turn come on top
const KEPT: usize = 16;
/// How many of them are behind the reader that is furthest: the others are not quite there yet
const BEHIND: usize = 2;
/// How often a part is tried again when nothing of it arrives, some minutes in all
const TRIES: u32 = 8;

pub struct Remote {
    url: String,
    archive: Archive,
    state: Mutex<State>,
    changed: Condvar,
    over: AtomicBool,
    /// bytes downloaded, of how many, since when, and when it was said last
    got: AtomicU64,
    of: u64,
    since: Instant,
    said: Mutex<Instant>,
}

#[derive(Default)]
struct State {
    /// the parts whose place is known so far, in order
    parts: Vec<Part>,
    /// (mappings of their own, which the system has back at once when they go; an allocator would keep them)
    here: HashMap<usize, Arc<MmapMut>>,
    /// those on their way
    coming: HashSet<usize>,
    /// those that a reader waits for
    asked: Vec<usize>,
    /// the first part that is still kept
    from: usize,
    /// why nothing more comes
    over: Option<String>,
}

/// Bytes `from` to `from + len` of a file on a server
fn range(url: &str, from: u64, len: usize) -> Result<Vec<u8>> {
    let range = format!("{from}-{}", from + len as u64 - 1);
    super::curl(&["-r", &range, url]).context("downloading the runtime")
}

impl Remote {
    /// The archive at `url`, whose size is `of` as Apple encrypted it
    pub fn new(url: &str, key: &[u8], of: u64) -> Result<Self> {
        Ok(Remote {
            url: url.to_owned(),
            archive: Archive::new(&range(url, 0, PROLOGUE)?, key)?,
            state: Mutex::default(),
            changed: Condvar::new(),
            over: AtomicBool::new(false),
            got: AtomicU64::new(0),
            of,
            since: Instant::now(),
            said: Mutex::new(Instant::now()),
        })
    }

    pub fn size(&self) -> u64 {
        self.archive.size
    }

    /// Runs `f`, and downloads what it reads
    pub fn serve<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        /// Ends the downloads when `f` is done, however it ends
        struct End<'a>(&'a Remote);
        impl Drop for End<'_> {
            fn drop(&mut self) {
                self.0.end("the runtime is unpacked".into());
            }
        }
        std::thread::scope(|s| {
            let _end = End(self);
            s.spawn(|| self.find());
            for _ in 0..CONNECTIONS {
                s.spawn(|| self.download());
            }
            f()
        })
    }

    fn end(&self, why: String) {
        self.over.store(true, Ordering::Relaxed);
        self.state.lock().unwrap().over.get_or_insert(why);
        self.changed.notify_all();
    }

    /// Finds where the parts are: a table every 256 MB has that, and where the next table is
    fn find(&self) {
        let read = |from, len| range(&self.url, from, len);
        let r = self.archive.parts(&read, &mut |part| {
            let mut s = self.state.lock().unwrap();
            ensure!(s.over.is_none(), "stopped");
            s.parts.push(part);
            self.changed.notify_all();
            Ok(())
        });
        if let Err(e) = r {
            self.end(format!("{e:#}"));
        }
    }

    fn download(&self) {
        while let Some((id, part)) = self.next() {
            match self.fetch(part) {
                Ok(b) => {
                    let mut s = self.state.lock().unwrap();
                    s.coming.remove(&id);
                    s.here.insert(id, Arc::new(b));
                    self.changed.notify_all();
                }
                Err(e) => return self.end(format!("{e:#}")),
            }
        }
    }

    /// What to download next: a part that somebody waits for, or else the next one the readers will come to
    fn next(&self) -> Option<(usize, Part)> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.over.is_some() {
                return None;
            }
            let new = |id: &usize| {
                *id < s.parts.len() && !s.here.contains_key(id) && !s.coming.contains(id)
            };
            let asked = s.asked.iter().copied().find(new);
            if let Some(id) = asked.or_else(|| (s.from..s.from + KEPT).find(new)) {
                s.asked.retain(|a| *a != id);
                s.coming.insert(id);
                return Some((id, s.parts[id].clone()));
            }
            s = self.changed.wait(s).unwrap();
        }
    }

    /// Downloads and decrypts a part; goes on over a new connection when one breaks
    fn fetch(&self, mut part: Part) -> Result<MmapMut> {
        let mut out = MmapMut::map_anon(part.size()).context("memory for the download")?;
        let mut stuck = 0;
        while part.from < part.end() {
            let from = part.from;
            let mut curl = Command::new("curl")
                .args(["-sSfL", "--connect-timeout", "30"])
                .args(["--speed-limit", "1000", "--speed-time", "30"])
                .args(["-r", &format!("{from}-{}", part.end() - 1), &self.url])
                .stdout(Stdio::piped())
                .spawn()
                .context("running curl")?;
            let r = part.decrypt(&mut Counted(curl.stdout.take().unwrap(), self), &mut out);
            let _ = curl.kill();
            let _ = curl.wait();
            if let Err(e) = r {
                stuck = if part.from > from { 0 } else { stuck + 1 };
                if stuck == TRIES || self.over.load(Ordering::Relaxed) {
                    return Err(e);
                }
                println!("  a connection stopped ({e:#}); going on from there");
                std::thread::sleep(Duration::from_secs(1 << stuck.min(5)));
            }
        }
        Ok(out)
    }

    fn part(&self, id: usize) -> Result<Arc<MmapMut>> {
        let mut s = self.state.lock().unwrap();
        loop {
            if let Some(p) = s.here.get(&id) {
                return Ok(p.clone());
            }
            if let Some(why) = &s.over {
                bail!("{why}");
            }
            if !s.coming.contains(&id) && !s.asked.contains(&id) {
                s.asked.push(id);
                self.changed.notify_all();
            }
            s = self.changed.wait(s).unwrap();
        }
    }
}

impl ReadAt for Remote {
    fn fill(&self, mut at: u64, mut buf: &mut [u8]) -> Result<()> {
        ensure!(
            at + buf.len() as u64 <= self.size(),
            "a read past the end of the archive"
        );
        while !buf.is_empty() {
            let part = self.part((at / self.archive.part) as usize)?;
            let b = &part[(at % self.archive.part) as usize..];
            let n = buf.len().min(b.len());
            let (now, rest) = buf.split_at_mut(n);
            now.copy_from_slice(&b[..n]);
            at += n as u64;
            buf = rest;
        }
        Ok(())
    }

    fn reached(&self, at: u64) -> Result<()> {
        let from = ((at / self.archive.part) as usize).saturating_sub(BEHIND);
        let mut s = self.state.lock().unwrap();
        if from > s.from {
            s.from = from;
            s.here.retain(|id, _| *id >= from);
            self.changed.notify_all();
        }
        Ok(())
    }
}

/// Counts what arrives and says so now and then; stops when nobody needs it any more
struct Counted<'a, R>(R, &'a Remote);

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let r = self.1;
        if r.over.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("stopped"));
        }
        let n = self.0.read(buf)?;
        let got = r.got.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        let mut said = r.said.lock().unwrap();
        if said.elapsed().as_secs() >= 5 {
            *said = Instant::now();
            println!(
                "  {:.1} of {:.1} GB after {} s",
                got as f64 / 1e9,
                r.of as f64 / 1e9,
                r.since.elapsed().as_secs()
            );
        }
        Ok(n)
    }
}
