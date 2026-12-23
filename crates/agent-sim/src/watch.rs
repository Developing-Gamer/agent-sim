//! `agent-sim watch`: looks after a phone, in a unit of its own (agent-sim-watch-DEVICE) that `scripts/phone.sh start`
//! starts and `stop` ends. It pauses the phone while nobody uses it, and brings it back when it stopped.
//!
//! Pausing (AGENT_SIM_PAUSE_AFTER=0: never): once nobody has used the phone for AGENT_SIM_PAUSE_AFTER (60) s
//! (`idle.rs` says what counts), its processes are stopped by the kernel, cgroup v2's freezer, and use no CPU. Any
//! agent-sim command wakes it first (`Device::find`), which takes a few milliseconds; for what reaches the phone
//! another way it is woken from here, within a second. The memory of one that has been paused for five minutes is put
//! away (AGENT_SIM_HOST_MEMORY=0: never): moved to compressed swap in RAM, where it takes a fifth of the room.
//!
//! An app at work keeps its phone awake. Once nobody has used such a phone for 15 s it gets a tenth of the CPU share a
//! build beside it has (cgroup v2's cpu.weight), and with the next command its full share again.
//!
//! The watchdog (AGENT_SIM_WATCH=0: none) has phone.sh bring the phone back when, after the boot, backboardd stops
//! serving the touch socket: a phone whose Darling server died (patches/x86sim/0004 fixes the cause measured with eight
//! phones), or whose backboardd died and was not started again, drew no new frame and took no touch until someone
//! restarted it. It checks every AGENT_SIM_WATCH_SECS (5) s; three failed checks in a row bring the phone back. It also
//! restarts a phone whose SpringBoard, seen since the boot, has been gone (or left a zombie) for
//! AGENT_SIM_WATCH_SPRINGBOARD_SECS (60) s: launchd_sim starts a new one within a second when it exits, unless it
//! missed the exit.
//!
//! A check reads a few files of the phone's cgroup and of two of its processes. It starts no process while the phone
//! is well, and never touches the phone: a probe connection would start and end a client thread in backboardd every
//! few seconds.

use crate::ax;
use crate::device::{Device, Lease, UNUSED, USED};
use crate::idle::{Door, Idle};
use crate::phone;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// Failed checks in a row that count as a phone that stopped.
const BAD: u32 = 3;
/// How often a paused phone's sockets are looked at.
const KNOCKS: Duration = Duration::from_secs(1);
/// A phone woken by what came for it sooner than this after it was paused stays awake for the whole wait again.
const OFTEN: Duration = Duration::from_secs(30);
/// How long a phone that has booted runs before it may be paused: x86Sim does work of its own for about that long (it
/// notes what the boot read, for the next one, and checks its translated image), which would otherwise be left for
/// the moment somebody uses the phone.
const SETTLE: Duration = Duration::from_secs(120);
/// How long a phone has been paused when its memory is put away.
const PUT_AWAY: Duration = Duration::from_secs(300);
/// How much of it in one go, once a second: the kernel compresses it on this process's time.
const PIECE: u64 = 64 << 20;

/// A phone nobody has used for this long, but which something in it keeps awake, gets only what is left of the CPU.
const YIELD: Duration = Duration::from_secs(15);

/// What one check saw.
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// its processes are stopped by the kernel, which is not a hang
    paused: bool,
    springboard: bool,
    /// a live backboardd listens on the touch socket
    touch: bool,
}

/// What phone.sh is to bring back (`phone.sh heal`).
#[derive(Debug, PartialEq, Eq)]
enum Heal {
    Touch,
    SpringBoard,
}

/// What the watchdog remembers between checks.
#[derive(Debug, Default)]
struct Watchdog {
    /// The touch socket has been served since the phone started: until then `phone.sh wait` looks after the boot.
    booted: bool,
    bad: u32,
    springboard_seen: bool,
    springboard_gone: Duration,
}

impl Watchdog {
    /// Takes in a check made `every` after the last one and says what to bring back, if anything. `server` tells
    /// whether Darling's server runs, asked only when SpringBoard is missing: a phone without its server is the touch
    /// socket's case.
    fn check(
        &mut self,
        seen: Seen,
        every: Duration,
        springboard_limit: Duration,
        server: impl Fn() -> bool,
    ) -> Option<Heal> {
        if seen.paused {
            self.bad = 0;
            self.springboard_gone = Duration::ZERO;
            return None;
        }
        if seen.springboard {
            self.springboard_seen = true;
            self.springboard_gone = Duration::ZERO;
        } else if self.springboard_seen && server() {
            self.springboard_gone += every;
            if self.springboard_gone >= springboard_limit {
                *self = Self {
                    booted: self.booted,
                    ..Self::default()
                };
                return Some(Heal::SpringBoard);
            }
        }
        if seen.touch {
            self.booted = true;
            self.bad = 0;
            return None;
        }
        if !self.booted {
            return None;
        }
        self.bad += 1;
        if self.bad < BAD {
            return None;
        }
        self.bad = 0;
        Some(Heal::Touch)
    }
}

/// One of the phone's processes: a pid is used again, its start time tells it apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Process {
    pid: u32,
    start: u64,
}

/// The state letter and the start time in a /proc/PID/stat line (the name in it can hold spaces and brackets).
fn state_of(stat: &str) -> Option<(char, u64)> {
    let mut f = stat[stat.rfind(')')? + 1..].split_whitespace();
    let state = f.next()?.chars().next()?;
    Some((state, f.nth(18)?.parse().ok()?))
}

/// Whether /proc/PID/net/unix lists `path` as a listening socket (flags 00010000).
fn listens(table: &str, path: &str) -> bool {
    table.lines().any(|l| {
        l.strip_suffix(path)
            .is_some_and(|l| l.ends_with(' ') && l.split_whitespace().nth(3) == Some("00010000"))
    })
}

/// The phone as the checks see it.
struct Phone {
    dev: Device,
    cgroup: PathBuf,
    springboard: Option<Process>,
    backboardd: Option<Process>,
}

impl Phone {
    /// A live process of the phone by name: the one found last time, else looked for among all of them. `states`
    /// are those that count as dead.
    fn process(&self, last: Option<Process>, name: &str, dead: &[char]) -> Option<Process> {
        let look = |pid: u32| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let (state, start) = state_of(&stat)?;
            (!dead.contains(&state)).then_some(Process { pid, start })
        };
        if let Some(p) = last
            && look(p.pid) == Some(p)
        {
            return last;
        }
        std::fs::read_to_string(self.cgroup.join("cgroup.procs"))
            .ok()?
            .lines()
            .filter_map(|l| l.parse().ok())
            .filter(|pid: &u32| {
                std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == name)
            })
            .find_map(look)
    }

    fn look(&mut self) -> Seen {
        if self.dev.paused() {
            return Seen {
                paused: true,
                springboard: true,
                touch: true,
            };
        }
        self.springboard = self.process(self.springboard, "SpringBoard", &['Z', 'X']);
        self.backboardd = self.process(self.backboardd, "backboardd", &['Z', 'X', 'T', 't']);
        // that process's own network namespace
        let touch = self.backboardd.is_some_and(|p| {
            std::fs::read_to_string(format!("/proc/{}/net/unix", p.pid))
                .is_ok_and(|t| listens(&t, &self.dev.hid_socket().to_string_lossy()))
        });
        Seen {
            paused: false,
            springboard: self.springboard.is_some(),
            touch,
        }
    }
}

fn secs(var: &str, default: u64) -> Duration {
    let v = std::env::var(var).ok().and_then(|v| v.parse().ok());
    Duration::from_secs(v.unwrap_or(default))
}

/// A paused phone.
struct Nap {
    since: Instant,
    /// what waited at its sockets when it was paused
    door: Door,
    /// some of its memory may still be put away, and some has been
    loose: bool,
    away: bool,
}

impl Nap {
    fn new(door: Door) -> Self {
        Self {
            since: Instant::now(),
            door,
            loose: std::env::var("AGENT_SIM_HOST_MEMORY").map_or(true, |v| v != "0"),
            away: false,
        }
    }
}

/// Whether what the kernel swaps out now goes to compressed RAM (zram), with room for `bytes`: a disk would wear, and
/// make the phone slow to wake.
fn zram_takes(swaps: &str, bytes: u64) -> bool {
    // Filename Type Size Used Priority, in KB
    let line = |l: &str| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let n = |i: usize| f.get(i)?.parse::<i64>().ok();
        Some((n(4)?, n(2)? - n(3)?, f[0].starts_with("/dev/zram")))
    };
    let mut all: Vec<_> = swaps.lines().skip(1).filter_map(line).collect();
    all.sort_unstable_by_key(|s| std::cmp::Reverse(s.0));
    all.first()
        .is_some_and(|&(_, room, zram)| zram && room > (bytes >> 10) as i64)
}

/// Puts a piece of the paused phone's memory away; false when there is no more to gain.
fn put_away(dev: &Device) -> bool {
    let read = |f: PathBuf| std::fs::read_to_string(f).unwrap_or_default();
    let held = || read(dev.cgroup().join("memory.current")).trim().parse();
    let Ok::<u64, _>(before) = held() else {
        return false;
    };
    if !zram_takes(&read("/proc/swaps".into()), PIECE) {
        return false;
    }
    // Only what programs wrote (swappiness=max, Linux 6.16 and later; an older kernel refuses it). The pages of files
    // stay: the kernel drops them by itself as soon as anything needs the room. (It fails when it finds less than it was
    // asked for, whatever it found.)
    let _ = std::fs::write(
        dev.cgroup().join("memory.reclaim"),
        format!("{PIECE} swappiness=max"),
    );
    held().is_ok_and(|now| before.saturating_sub(now) >= PIECE / 8)
}

/// Brings back what the next command needs first, by doing the same once: it reads the screen. The phone is awake for
/// that moment and then paused again. None when somebody uses it by now.
fn rehearse(dev: &Device, idle: &Idle) -> Result<Option<Door>> {
    // a command that starts now waits for the lock and finds the phone paused again, or awake
    let Some(alone) = Lease::alone(&dev.lease_file()) else {
        return Ok(None);
    };
    dev.freeze(false)?;
    let _ = ax::snapshot(dev);
    drop(alone);
    pause(dev, idle)
}

/// Pauses the phone. None when somebody turned out to use it.
fn pause(dev: &Device, idle: &Idle) -> Result<Option<Door>> {
    if idle.host_command().is_some() {
        return Ok(None);
    }
    let door = idle.door()?;
    // a command that starts from here on waits for the lock, then finds the phone paused and wakes it
    let Some(alone) = Lease::alone(&dev.lease_file()) else {
        return Ok(None);
    };
    if idle.used_since() {
        return Ok(None);
    }
    dev.freeze(true)?;
    drop(alone);
    // the kernel stops them in about 30 ms, unless one waits on a disk
    let start = Instant::now();
    while !dev.paused() {
        if start.elapsed() > Duration::from_secs(2) {
            dev.freeze(false)?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(Some(door))
}

/// Has phone.sh bring the phone back. Its words go to this unit's log; a phone it could not bring back is tried again
/// after three more checks.
fn heal(phone: &Phone, what: &Heal, gone: Duration) -> Result<()> {
    let (what, why) = match what {
        Heal::SpringBoard => (
            "springboard",
            format!(
                "SpringBoard exited {} s ago and was not started again",
                gone.as_secs()
            ),
        ),
        Heal::Touch => (
            "touch",
            if !phone::server_running(&phone.dev) {
                "the phone stopped"
            } else if phone.backboardd.is_none() {
                "backboardd exited and was not started again"
            } else {
                "backboardd no longer serves the touch socket"
            }
            .to_string(),
        ),
    };
    let script = phone::scripts()?.join("phone.sh");
    Command::new(&script)
        .args(["heal", &phone.dev.name(), what, &why])
        .status()
        .with_context(|| format!("running {}", script.display()))?;
    Ok(())
}

pub fn run(name: &str) -> Result<()> {
    let dev = Device::peek(name)?;
    let every = secs("AGENT_SIM_WATCH_SECS", 5).max(Duration::from_secs(1));
    let springboard_limit = secs("AGENT_SIM_WATCH_SPRINGBOARD_SECS", 60);
    let heals = std::env::var("AGENT_SIM_WATCH").map_or(true, |v| v != "0");
    let after = secs("AGENT_SIM_PAUSE_AFTER", 60);
    let mut idle = Idle::new(&dev, after);
    let mut rests = true;
    let mut phone = Phone {
        cgroup: dev.cgroup(),
        dev: dev.clone(),
        springboard: None,
        backboardd: None,
    };
    let mut watchdog = Watchdog::default();
    let mut nap = None;
    loop {
        std::thread::sleep(if nap.is_some() { KNOCKS } else { every });
        let seen = phone.look();
        // systemd is asked only when something is missing: a phone that was stopped needs nobody to look after it
        if !(seen.springboard && seen.touch) && !phone::unit_runs(&dev) {
            return Ok(());
        }
        let server = || phone::server_running(&dev);
        let booted = watchdog.booted;
        let ill = watchdog.check(seen, every, springboard_limit, server);
        if watchdog.booted && !booted && !seen.paused {
            idle.hold_off(SETTLE);
        }
        if let Some(what) = ill.filter(|_| heals) {
            heal(&phone, &what, springboard_limit)?;
            idle.hold_off(SETTLE);
            continue;
        }
        if !rests || !(watchdog.booted || seen.paused) {
            continue;
        }
        if let Err(e) = rest(&dev, seen.paused, !after.is_zero(), &mut idle, &mut nap) {
            // what cannot be told idle is not paused; a phone that was stopped is noticed by the next check
            if dev.cgroup().exists() {
                println!("{name}: no longer paused when idle: {e:#}");
                rests = false;
            }
            if nap.take().is_some() {
                let _ = dev.freeze(false);
            }
        }
    }
}

/// Pauses the running phone if nobody uses it (`pauses`: it may be), or wakes the paused one if something came for it.
fn rest(
    dev: &Device,
    paused: bool,
    pauses: bool,
    idle: &mut Idle,
    nap: &mut Option<Nap>,
) -> Result<()> {
    let name = dev.name();
    if paused && !pauses {
        // by hand (`phone.sh freeze`)
        return Ok(());
    }
    if paused {
        // (paused by the pool: no door yet)
        let n = match nap {
            Some(n) => n,
            None => nap.insert(Nap::new(idle.door()?)),
        };
        let slept = n.since.elapsed();
        if let Some((why, stay)) = idle.knock(&mut n.door)? {
            println!("{name}: woken after {} s: {why}", slept.as_secs());
            *nap = None;
            dev.freeze(false)?;
            // what comes again and again would have it wake up right after each pause
            idle.restart(if slept < OFTEN { Duration::MAX } else { stay });
            // (the wait begins now, not with the next check)
            idle.check()?;
        } else if n.loose && slept >= PUT_AWAY {
            n.loose = put_away(dev);
            n.away |= n.loose;
            if n.away && !n.loose {
                match rehearse(dev, idle)? {
                    Some(door) => n.door = door,
                    None => {
                        *nap = None;
                        idle.restart(Duration::MAX);
                    }
                }
            }
        }
        return Ok(());
    }
    if let Some(n) = nap.take() {
        let slept = n.since.elapsed().as_secs();
        println!("{name}: woken after {slept} s by a command");
        idle.restart(Duration::MAX);
    }
    let idles = idle.check()?;
    // (each time: a command may have asked for its share just before it was taken away here)
    let unused = idle.unused() >= YIELD;
    dev.weigh(if unused { UNUSED } else { USED });
    if idles && pauses {
        *nap = pause(dev, idle)?.map(Nap::new);
        match nap {
            Some(_) => println!("{name}: paused, nobody uses it"),
            None => idle.restart(Duration::MAX),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_secs(5);
    const WELL: Seen = Seen {
        paused: false,
        springboard: true,
        touch: true,
    };

    fn check(w: &mut Watchdog, seen: Seen) -> Option<Heal> {
        w.check(seen, EVERY, Duration::from_secs(60), || true)
    }

    #[test]
    fn three_failed_checks_bring_the_touch_socket_back() {
        let mut w = Watchdog::default();
        let gone = Seen {
            touch: false,
            ..WELL
        };
        // booting: the touch socket was never there
        for _ in 0..20 {
            assert_eq!(check(&mut w, gone), None);
        }
        assert_eq!(check(&mut w, WELL), None);
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), None);
        // back in time
        assert_eq!(check(&mut w, WELL), None);
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), Some(Heal::Touch));
        // it did not come back: tried again after three more
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), Some(Heal::Touch));
    }

    #[test]
    fn a_missing_springboard_restarts_the_phone_after_a_minute() {
        let mut w = Watchdog::default();
        let gone = Seen {
            springboard: false,
            ..WELL
        };
        // never seen: still booting
        for _ in 0..20 {
            assert_eq!(check(&mut w, gone), None);
        }
        check(&mut w, WELL);
        for _ in 0..11 {
            assert_eq!(check(&mut w, gone), None);
        }
        assert_eq!(check(&mut w, gone), Some(Heal::SpringBoard));
        // counted anew once it has been seen again
        assert_eq!(check(&mut w, gone), None);
        // without Darling's server it is the touch socket's case
        let mut w = Watchdog::default();
        check(&mut w, WELL);
        for _ in 0..40 {
            assert_eq!(
                w.check(gone, EVERY, Duration::from_secs(60), || false),
                None
            );
        }
    }

    #[test]
    fn a_paused_phone_is_not_a_hung_one() {
        let mut w = Watchdog::default();
        check(&mut w, WELL);
        let paused = Seen {
            paused: true,
            springboard: false,
            touch: false,
        };
        for _ in 0..100 {
            assert_eq!(check(&mut w, paused), None);
        }
        // and what was counted before the pause is forgotten
        let gone = Seen {
            touch: false,
            ..WELL
        };
        check(&mut w, gone);
        check(&mut w, gone);
        check(&mut w, paused);
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), None);
        assert_eq!(check(&mut w, gone), Some(Heal::Touch));
    }

    #[test]
    fn memory_goes_to_zram_only() {
        let head = "Filename Type Size Used Priority\n";
        let zram = "/dev/zram0 partition 8185644 1000000 100\n";
        let disk = "/swapfile file 2097148 0 -1\n";
        let takes = |s: &str| zram_takes(&format!("{head}{s}"), 64 << 20);
        assert!(takes(zram) && takes(&format!("{disk}{zram}")));
        // full: the disk would be next
        assert!(!takes("/dev/zram0 partition 8185644 8180000 100\n"));
        assert!(!takes(&format!(
            "{disk}/dev/zram0 partition 8185644 0 -2\n"
        )));
        assert!(!takes(disk) && !takes(""));
    }

    #[test]
    fn reads_a_process_line_and_a_socket_table() {
        let stat = "4242 (a (b) c) S 1 1 1 0 -1 4194560 100 0 0 0 5 6 0 0 20 0 3 0 987654 1000 20 18446744073709551615";
        assert_eq!(state_of(stat), Some(('S', 987654)));
        assert_eq!(state_of("4242 (x"), None);
        let table = "Num       RefCount Protocol Flags    Type St Inode Path\n\
            0000000000000000: 00000003 00000000 00000000 0001 03 91001 /d/simhid.sock\n\
            0000000000000000: 00000002 00000000 00010000 0001 01 91596 /home/a user/simhid.sock\n";
        assert!(listens(table, "/home/a user/simhid.sock"));
        // connected, not listening; and only the end of another path
        assert!(!listens(table, "/d/simhid.sock"));
        assert!(!listens(table, "user/simhid.sock/"));
        assert!(!listens(table, "a user/simhid.soc"));
    }
}
