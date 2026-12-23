//! `agent-sim watch`: the watchdog beside a phone, in a unit of its own (agent-sim-watch-DEVICE) that
//! `scripts/phone.sh start` starts and `stop` ends (AGENT_SIM_WATCH=0: none).
//!
//! It has phone.sh bring the phone back when, after the boot, backboardd stops serving the touch socket: a phone whose
//! Darling server died (patches/x86sim/0004 fixes the cause measured with eight phones), or whose backboardd died and
//! was not started again, drew no new frame and took no touch until someone restarted it. It checks every
//! AGENT_SIM_WATCH_SECS (5) s; three failed checks in a row bring the phone back. It also restarts a phone whose
//! SpringBoard, seen since the boot, has been gone (or left a zombie) for AGENT_SIM_WATCH_SPRINGBOARD_SECS (60) s:
//! launchd_sim starts a new one within a second when it exits, unless it missed the exit.
//!
//! A check reads a few files of the phone's cgroup and of two of its processes. It starts no process while the phone
//! is well, and never touches the phone: a probe connection would start and end a client thread in backboardd every
//! few seconds.

use crate::device::Device;
use crate::phone;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

/// Failed checks in a row that count as a phone that stopped.
const BAD: u32 = 3;

/// What one check saw.
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// paused (`phone.sh freeze`): its processes are stopped by the kernel, which is not a hang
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
        let paused = std::fs::read_to_string(self.cgroup.join("cgroup.events"))
            .is_ok_and(|e| e.lines().any(|l| l == "frozen 1"));
        self.springboard = self.process(self.springboard, "SpringBoard", &['Z', 'X']);
        self.backboardd = self.process(self.backboardd, "backboardd", &['Z', 'X', 'T', 't']);
        // that process's own network namespace
        let touch = self.backboardd.is_some_and(|p| {
            std::fs::read_to_string(format!("/proc/{}/net/unix", p.pid))
                .is_ok_and(|t| listens(&t, &self.dev.hid_socket().to_string_lossy()))
        });
        Seen {
            paused,
            springboard: self.springboard.is_some(),
            touch,
        }
    }
}

fn secs(var: &str, default: u64) -> Duration {
    let v = std::env::var(var).ok().and_then(|v| v.parse().ok());
    Duration::from_secs(v.unwrap_or(default))
}

pub fn run(name: &str) -> Result<()> {
    let dev = Device::find(name)?;
    let every = secs("AGENT_SIM_WATCH_SECS", 5).max(Duration::from_secs(1));
    let springboard_limit = secs("AGENT_SIM_WATCH_SPRINGBOARD_SECS", 60);
    let script = phone::scripts()?.join("phone.sh");
    let mut phone = Phone {
        cgroup: dev.cgroup(),
        dev,
        springboard: None,
        backboardd: None,
    };
    let mut watchdog = Watchdog::default();
    loop {
        std::thread::sleep(every);
        let seen = phone.look();
        // systemd is asked only when something is missing: a phone that was stopped needs no watchdog
        if !(seen.springboard && seen.touch) && !phone::unit_runs(&phone.dev) {
            return Ok(());
        }
        let server = || phone::server_running(&phone.dev);
        let Some(heal) = watchdog.check(seen, every, springboard_limit, server) else {
            continue;
        };
        let (what, why) = match heal {
            Heal::SpringBoard => (
                "springboard",
                format!(
                    "SpringBoard exited {} s ago and was not started again",
                    springboard_limit.as_secs()
                ),
            ),
            Heal::Touch => (
                "touch",
                if !server() {
                    "the phone stopped"
                } else if phone.backboardd.is_none() {
                    "backboardd exited and was not started again"
                } else {
                    "backboardd no longer serves the touch socket"
                }
                .to_string(),
            ),
        };
        // its own words go to this unit's log; a phone it could not bring back is tried again after three checks
        Command::new(&script)
            .args(["heal", name, what, &why])
            .status()
            .with_context(|| format!("running {}", script.display()))?;
    }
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
