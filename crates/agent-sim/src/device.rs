//! Where an x86Sim phone keeps its frame ring and input socket, and the lease that keeps it awake while it is used.

use anyhow::{Context, Result, bail};
use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// One x86Sim device, found by name under x86Sim's data directory.
#[derive(Debug, Clone)]
pub struct Device {
    pub dir: PathBuf,
    /// Keeps the phone awake; none for a device only looked at (`peek`).
    lease: Option<Arc<Lease>>,
}

/// x86Sim's data directory: `$X86SIM_DATA`, else `$XDG_DATA_HOME/x86sim`, else `~/.local/share/x86sim`.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("X86SIM_DATA") {
        return Ok(PathBuf::from(d));
    }
    if let Some(d) = std::env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(d).join("x86sim"));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".local/share/x86sim"))
}

/// x86Sim's cache directory (Darling prefixes, logs): `$X86SIM_CACHE`, else `$XDG_CACHE_HOME/x86sim`, else
/// `~/.cache/x86sim`, as x86Sim's AppRun picks it.
pub fn cache_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("X86SIM_CACHE") {
        return Ok(PathBuf::from(d));
    }
    if let Some(d) = std::env::var_os("XDG_CACHE_HOME") {
        return Ok(PathBuf::from(d).join("x86sim"));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".cache/x86sim"))
}

/// The phone's share of the CPU when others want it too (cgroup v2's cpu.weight, where a build has 100): while it is
/// used, and while nobody uses it but something in it is at work.
pub const USED: u32 = 100;
pub const UNUSED: u32 = 10;

/// This process's user: the owner of /proc/self (Linux only; elsewhere no phone runs under systemd).
fn uid() -> u32 {
    std::fs::metadata("/proc/self").map_or(u32::MAX, |m| std::os::unix::fs::MetadataExt::uid(&m))
}

impl Device {
    /// The device `name` for a command to work on: its phone is woken if it is paused, and stays awake for as long
    /// as the result lives. `name` is a device name (`a` for `var/device-a64-a`, empty for x86Sim's default
    /// `var/device-a64`) or a path to a device directory.
    pub fn find(name: &str) -> Result<Self> {
        let mut dev = Self::peek(name)?;
        dev.lease = Some(Arc::new(dev.hold()));
        Ok(dev)
    }

    /// The device `name` with its phone left as it is, paused or not.
    pub fn peek(name: &str) -> Result<Self> {
        let given = Path::new(name);
        let dir = if given.is_absolute() || name.contains('/') {
            given.to_path_buf()
        } else {
            let var = data_dir()?.join("var");
            if name.is_empty() {
                var.join("device-a64")
            } else {
                var.join(format!("device-a64-{name}"))
            }
        };
        if !dir.join("sim.env").is_file() {
            bail!(
                "no x86Sim device at {} (create one with `x86sim device create`)",
                dir.display()
            );
        }
        Ok(Self { dir, lease: None })
    }

    /// A device whose phone never ran, for tests.
    #[cfg(test)]
    pub fn unused(dir: PathBuf) -> Self {
        Self { dir, lease: None }
    }

    /// The device's short name (`p` for `device-a64-p`), as phone.sh and x86Sim's prefix name it.
    pub fn name(&self) -> String {
        let n = self.dir.file_name().unwrap_or_default().to_string_lossy();
        n.strip_prefix("device-a64-").unwrap_or(&n).to_string()
    }

    /// The cgroup of the phone's unit: its processes, what they use, and the freezer that pauses them.
    pub fn cgroup(&self) -> PathBuf {
        let (uid, name) = (uid(), self.name());
        PathBuf::from(format!(
            "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/agent-sim-phone-{name}.service"
        ))
    }

    /// Whether the phone is paused: its processes are stopped by the kernel and use no CPU.
    pub fn paused(&self) -> bool {
        std::fs::read_to_string(self.cgroup().join("cgroup.events"))
            .is_ok_and(|e| e.lines().any(|l| l == "frozen 1"))
    }

    /// Stops the phone's processes (cgroup v2's freezer; `paused` says when all have stopped) or lets them go on.
    pub fn freeze(&self, on: bool) -> std::io::Result<()> {
        std::fs::write(
            self.cgroup().join("cgroup.freeze"),
            if on { "1" } else { "0" },
        )
    }

    /// Gives the phone this share of the CPU (`USED`, `UNUSED`).
    pub fn weigh(&self, share: u32) {
        let file = self.cgroup().join("cpu.weight");
        if std::fs::read_to_string(&file).is_ok_and(|w| w.trim() != share.to_string()) {
            let _ = std::fs::write(file, share.to_string());
        }
    }

    /// Wakes the phone if it is paused, and keeps it awake until the result is dropped.
    pub fn hold(&self) -> Lease {
        // the lease first: once it is taken nobody pauses the phone, and a pause made just before is seen here
        let mut lease = Lease::take(&self.lease_file());
        self.weigh(USED);
        // every process is runnable when the write returns; what a command sends meanwhile waits in their queues
        if std::fs::read_to_string(self.cgroup().join("cgroup.freeze"))
            .is_ok_and(|v| v.trim() == "1")
        {
            let _ = self.freeze(false);
            lease.woke = Some(Instant::now());
        }
        lease
    }

    /// Waits until a phone that this command woke has caught up. Whatever ran out or arrived while it was paused is
    /// done, and drawn, in the first moments after: a screenshot taken before that shows the screen as it was when the
    /// phone was paused. (What asks the phone's programs gets its answer after what was due.)
    pub fn catch_up(&self) {
        let Some(woke) = self.lease.as_ref().and_then(|l| l.woke) else {
            return;
        };
        let busy = || -> Option<u64> {
            let read = |f| std::fs::read_to_string(self.cgroup().join(f)).ok();
            Some(busy_of(
                &read("cpu.stat")?,
                &read("cpu.pressure").unwrap_or_default(),
            ))
        };
        let mut last: VecDeque<(Instant, u64)> = VecDeque::new();
        while woke.elapsed() < CATCH_UP
            && let Some(now) = busy()
        {
            let at = Instant::now();
            while last.get(1).is_some_and(|(t, _)| at - *t >= STILL) {
                last.pop_front();
            }
            if let Some((t, then)) = last.front()
                && at - *t >= STILL
                && (now - then) as f64 / 1e6 < AT_REST * (at - *t).as_secs_f64()
            {
                return;
            }
            last.push_back((at, now));
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// The file `Lease` locks (scripts/phone.sh locks it too, while it waits for a boot).
    pub fn lease_file(&self) -> PathBuf {
        PathBuf::from(format!("/run/user/{}/agent-sim/{}.use", uid(), self.name()))
    }

    /// The frame ring simfb writes, as the host sees it (sim.env's SIMFB_RING without Darling's
    /// `/Volumes/SystemRoot` prefix).
    pub fn ring_path(&self) -> Result<PathBuf> {
        let env = std::fs::read_to_string(self.dir.join("sim.env"))
            .with_context(|| format!("reading {}/sim.env", self.dir.display()))?;
        let ring = env
            .lines()
            .find_map(|l| l.strip_prefix("SIMFB_RING="))
            .context("sim.env has no SIMFB_RING: boot the phone once first")?;
        Ok(PathBuf::from(
            ring.strip_prefix("/Volumes/SystemRoot").unwrap_or(ring),
        ))
    }

    /// simhid's input socket (a symlink when the device path is too long for a Unix socket).
    pub fn hid_socket(&self) -> PathBuf {
        let link = self.dir.join("data/simhid.sock");
        std::fs::canonicalize(&link).unwrap_or(link)
    }

    /// The file scripts/phone.sh's watchdog keeps while it brings the phone's backboardd back.
    pub fn healing_marker(&self) -> PathBuf {
        self.dir.join(".agent-sim-healing")
    }
}

/// A command at work on a phone. `agent-sim watch` pauses a phone nobody uses, and to do so it takes for itself the
/// lock that every command shares (`alone`); the file's time says when the last command began or ended.
#[derive(Debug)]
pub struct Lease {
    file: Option<File>,
    /// when it woke the phone, if that was paused
    woke: Option<Instant>,
}

/// A phone that woke has caught up once its threads ran, or waited to run, for less than AT_REST of STILL. A change
/// that was due was on the screen after 66 to 150 ms, and beside a build that kept every CPU busy after 261 to 804 ms;
/// this never said so before it was (28 wakes), and says so after about 60 ms when nothing was due.
const AT_REST: f64 = 0.5;
const STILL: Duration = Duration::from_millis(40);
/// It is not waited for longer than this: an app may be busy for good.
const CATCH_UP: Duration = Duration::from_secs(1);

/// The CPU time in a cgroup's cpu.stat, and the time in which any of its threads waited for a CPU (cpu.pressure, where
/// the kernel keeps it), in microseconds.
fn busy_of(stat: &str, pressure: &str) -> u64 {
    let after = |text: &str, key: &str| -> u64 {
        let rest = text.split_once(key).map_or("", |(_, r)| r);
        let n = rest.split(|c: char| !c.is_ascii_digit()).next();
        n.and_then(|n| n.parse().ok()).unwrap_or(0)
    };
    after(stat, "usage_usec ") + after(pressure, "total=")
}

impl Lease {
    /// Never fails: where there can be no such file (no /run/user), nothing pauses phones either.
    fn take(path: &Path) -> Self {
        let file = open(path);
        if let Some(f) = &file {
            // the other side has it for the moment it takes to pause a phone
            let start = Instant::now();
            while !lock(f, libc::LOCK_SH) && start.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = f.set_modified(SystemTime::now());
        }
        Self { file, woke: None }
    }

    /// The lock for the one who pauses the phone, until the file is dropped; None while a command has it.
    pub fn alone(path: &Path) -> Option<File> {
        open(path).filter(|f| lock(f, libc::LOCK_EX))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // (closing the file gives the lock back)
        if let Some(f) = &self.file {
            let _ = f.set_modified(SystemTime::now());
        }
    }
}

fn open(path: &Path) -> Option<File> {
    std::fs::create_dir_all(path.parent()?).ok()?;
    File::options().create(true).append(true).open(path).ok()
}

/// Takes the file's lock (LOCK_SH or LOCK_EX) if it is to be had now.
fn lock(f: &File, how: i32) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: flock(2) on a descriptor that is open for the length of the call; no memory is shared.
    #[allow(unsafe_code)]
    let r = unsafe { libc::flock(f.as_raw_fd(), how | libc::LOCK_NB) };
    r == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_how_busy_a_phone_is() {
        let stat = "usage_usec 1200\nuser_usec 800\nsystem_usec 400\n";
        let pressure = "some avg10=0.00 avg60=0.12 avg300=0.10 total=345\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=99\n";
        assert_eq!(busy_of(stat, pressure), 1545);
        // a kernel that keeps no pressure
        assert_eq!(busy_of(stat, ""), 1200);
    }

    #[test]
    fn a_phone_in_use_cannot_be_paused() {
        let dir = std::env::temp_dir().join(format!("agent-sim-lease-{}", std::process::id()));
        let path = dir.join("x/p.use");
        let time = || std::fs::metadata(&path).unwrap().modified().unwrap();
        let (a, b) = (Lease::take(&path), Lease::take(&path));
        assert!(Lease::alone(&path).is_none());
        drop(a);
        assert!(Lease::alone(&path).is_none());
        drop(b);
        let old = SystemTime::now() - Duration::from_secs(100);
        open(&path).unwrap().set_modified(old).unwrap();
        // pausing is no use: the time stays
        let alone = Lease::alone(&path);
        assert!(alone.is_some() && Lease::alone(&path).is_none());
        drop(alone);
        assert_eq!(time(), old);
        drop(Lease::take(&path));
        assert!(time() > old);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
