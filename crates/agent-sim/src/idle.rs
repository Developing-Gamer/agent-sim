//! Whether anybody uses a phone, for `agent-sim watch` to pause it when nobody does, and what arrives for a phone that
//! is paused.
//!
//! A phone is in use while
//! - an agent-sim command works on it (`device::Lease`: a test run, a recording, a viewer of `serve`), or one of
//!   x86Sim's own does;
//! - it is touched, typed on, or asked for something through x86Sim (the times of the files it notes that in), or
//!   somebody reads its frames (the ring's `want_ns`);
//! - a program outside of it talks to a server in it (a test driver, a debugger);
//! - an app is at work: it uses CPU, its connections carry data, or it plays audio.
//!
//! What does not count, as it does not keep a real phone from locking itself either: something that moves on the
//! screen without the app using CPU for it (a spinner, a blinking cursor), and iOS's own daemons.
//!
//! While a phone is paused nothing in it runs, so all that is new at its sockets comes from outside: a connection,
//! data on one an app has open (Metro sends an edited module), or a server on this machine that ends one (Metro
//! restarts). The phone is woken for it, as the app would have acted on it. Not for a server elsewhere that ends a
//! connection the app has kept open (they do after a few idle minutes): the app learns that when it next uses it. And
//! not for what iOS's own daemons have open.

use crate::device::{Device, Lease};
use crate::job;
use crate::sockets::{self, Socket};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Apps that use this much of a core on average are at work; one that waits for a touch uses a tenth of it.
const APP_CORES: f64 = 0.2;
/// So are connections that carry this many bytes a second: a download, not a poll or a keep-alive.
const NET_BYTES: f64 = 4096.0;
/// What a connection hears at least every SILENCE and in no more bytes than PING at a time is a sign of life, which a
/// paused phone need not wake for: Metro's debugger asks every second in 22 bytes, a WebSocket's ping has 2, or
/// about 30 over TLS. Less of an edited module it is never.
const PING: u32 = 128;
const SILENCE: Duration = Duration::from_secs(60);
/// How long a phone woken by what came for it stays awake when nobody uses it: enough to take in an edited module, or to
/// answer.
const GLANCE: Duration = Duration::from_secs(10);

/// What was seen of a phone at one moment. `cpu` and `net` are sums that only grow.
#[derive(Debug, Clone, Copy, Default)]
struct Look {
    used: bool,
    cpu: Duration,
    net: u64,
}

/// The recent past of a phone.
#[derive(Debug)]
struct Past {
    /// how long nothing may have happened before the phone counts as idle
    quiet: Duration,
    looks: VecDeque<(Duration, Look)>,
}

impl Past {
    /// Takes in what was seen at `at`; whether the phone is idle now.
    fn add(&mut self, at: Duration, now: Look) -> bool {
        if now.used {
            self.looks.clear();
        }
        self.looks.push_back((at, now));
        // the newest look that is old enough stays, as the one to compare with
        while self
            .looks
            .get(1)
            .is_some_and(|(t, _)| at - *t >= self.quiet)
        {
            self.looks.pop_front();
        }
        let (since, then) = self.looks[0];
        let span = (at - since).as_secs_f64();
        at - since >= self.quiet
            && (now.cpu - then.cpu).as_secs_f64() < APP_CORES * span
            && ((now.net - then.net) as f64) < NET_BYTES * span
    }
}

/// One of the phone's TCP connections.
#[derive(Debug, Clone, Copy)]
struct Connection {
    sent: u64,
    received: u64,
    /// when it last received something
    heard: Instant,
}

/// What waits at one of a paused phone's sockets.
#[derive(Debug, Clone)]
struct Queue {
    socket: Socket,
    /// the program that has it
    owner: String,
    /// a program outside of the phone talks to a server in it here (`is_asked`)
    asked: bool,
    /// when it last received something (long ago for a listening socket)
    heard: Option<Instant>,
}

/// What waits at a paused phone's sockets, by the sockets' cookies.
#[derive(Debug, Default)]
pub struct Door {
    /// the known ones have been looked at since the phone stopped, after which it can open no more
    known: bool,
    tcp: HashMap<u64, Queue>,
    /// those iOS's daemons opened
    others: HashSet<u64>,
    local: HashMap<u64, u32>,
    request: Option<SystemTime>,
}

/// Follows one running phone.
pub struct Idle {
    dev: Device,
    lease: PathBuf,
    /// files whose times tell of use, with the times last seen
    marks: Vec<(PathBuf, Option<SystemTime>)>,
    past: Past,
    after: Duration,
    start: Instant,
    /// not idle before this, whatever is seen (since `start`)
    not_before: Duration,
    /// when somebody was last seen to use it (since `start`)
    last_used: Duration,
    apps: HashMap<u32, Duration>,
    cpu: Duration,
    connections: HashMap<u64, Connection>,
    net: u64,
}

fn time_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether a process of the phone belongs to an app, by its program's path: built-in and installed apps, their
/// extensions, and WebKit's processes, which do a web page's work.
fn is_app(program: &str) -> bool {
    [
        "/Applications/",
        "/Bundle/Application/",
        "/com.apple.WebKit.",
    ]
    .iter()
    .any(|p| program.contains(p))
}

/// Whether what arrives for a program is for an app: its own connections, background downloads, push notifications.
fn is_for_apps(program: &str) -> bool {
    is_app(program)
        || ["/nsurlsessiond", "/apsd"]
            .iter()
            .any(|d| program.ends_with(d))
}

/// Whether a connection of the phone was opened by a program outside of it, to a server in it. `all`: the phone's sockets.
fn is_asked(s: &Socket, all: &[Socket]) -> bool {
    let own = |port, listening| {
        all.iter()
            .any(|o| o.port == port && o.listening == listening)
    };
    // (an app may have a server for itself: then the other end is one of the phone's sockets too)
    let inside = |peer: SocketAddr| s.from_here && own(peer.port(), false);
    !s.listening && own(s.port, true) && !s.peer.is_some_and(inside)
}

/// A process's CPU time so far, from its /proc/PID/stat line.
fn cpu_of(stat: &str) -> Option<Duration> {
    let f: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    let ticks = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
    // a tick is 10 ms in what Linux tells programs (USER_HZ), whatever the kernel's own
    Some(Duration::from_millis(ticks * 10))
}

fn program(pid: u32) -> Option<String> {
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let first = cmd.split(|&b| b == 0).next()?;
    Some(String::from_utf8_lossy(first).into_owned())
}

/// The pids in a cgroup.
pub fn processes(cgroup: &Path) -> Vec<u32> {
    std::fs::read_to_string(cgroup.join("cgroup.procs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.parse().ok())
        .collect()
}

impl Idle {
    /// `after`: how long nobody may have used the phone before it is paused.
    pub fn new(dev: &Device, after: Duration) -> Self {
        let data = dev.dir.join("data");
        let marks = [
            dev.lease_file(),
            // simhid: every touch, key and button, whoever sent it
            data.join("tmp/x86sim-input"),
            // the answers to what x86Sim's own commands ask for
            data.join("var/log/x86sim-openurl.log"),
        ];
        Self {
            dev: dev.clone(),
            lease: dev.lease_file(),
            marks: marks.map(|p| (p.clone(), time_of(&p))).into(),
            past: Past {
                quiet: after,
                looks: VecDeque::new(),
            },
            after,
            start: Instant::now(),
            not_before: Duration::ZERO,
            last_used: Duration::ZERO,
            apps: HashMap::new(),
            cpu: Duration::ZERO,
            connections: HashMap::new(),
            net: 0,
        }
    }

    /// Starts to wait anew, this time for `quiet` if that is shorter.
    pub fn restart(&mut self, quiet: Duration) {
        self.past.looks.clear();
        self.past.quiet = quiet.min(self.after);
    }

    /// For how long nobody has used the phone, whatever its apps do.
    pub fn unused(&self) -> Duration {
        self.start.elapsed().saturating_sub(self.last_used)
    }

    /// The phone does not count as idle for the next `time`: it has just booted.
    pub fn hold_off(&mut self, time: Duration) {
        self.not_before = self.start.elapsed() + time;
    }

    /// Looks at the running phone (every few seconds); whether nobody uses it.
    pub fn check(&mut self) -> io::Result<bool> {
        let look = self.look()?;
        let now = self.start.elapsed();
        if look.used {
            self.past.quiet = self.after;
            self.last_used = now;
        }
        Ok(self.past.add(now, look) && now >= self.not_before)
    }

    fn look(&mut self) -> io::Result<Look> {
        let mut used = Lease::alone(&self.lease).is_none() || self.wants_frames();
        for (path, last) in &mut self.marks {
            let now = time_of(path);
            used |= now != std::mem::replace(last, now);
        }
        let mut apps = HashMap::new();
        for pid in processes(&self.dev.cgroup()) {
            if !program(pid).is_some_and(|p| is_app(&p)) {
                continue;
            }
            let Some(cpu) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| cpu_of(&s))
            else {
                continue;
            };
            // one not seen before used all of its time since the last look
            self.cpu += cpu.saturating_sub(self.apps.get(&pid).copied().unwrap_or_default());
            apps.insert(pid, cpu);
        }
        self.apps = apps;
        let mut connections = HashMap::new();
        let all = self.tcp()?;
        for s in all.iter().filter(|s| !s.listening) {
            let (sent, received) = (s.bytes_sent, s.bytes_received);
            let last = self.connections.get(&s.cookie);
            let old = last.map_or((0, 0), |c| (c.sent, c.received));
            self.net += sent.saturating_sub(old.0) + received.saturating_sub(old.1);
            used |= received > old.1 && is_asked(s, &all);
            let heard = match last {
                Some(c) if c.received == received => c.heard,
                _ => Instant::now(),
            };
            let now = Connection {
                sent,
                received,
                heard,
            };
            connections.insert(s.cookie, now);
        }
        self.connections = connections;
        Ok(Look {
            used: used || self.plays_audio(),
            cpu: self.cpu,
            net: self.net,
        })
    }

    /// Since when a request waits for x86Sim's job in the phone (`job.rs`), which does what its commands ask for.
    fn request(&self) -> Option<SystemTime> {
        time_of(&self.dev.dir.join("data/tmp").join(job::PLACE))
    }

    /// The phone's own TCP sockets: it shares the host's network.
    fn tcp(&self) -> io::Result<Vec<Socket>> {
        // the kernel notes on a socket which cgroup it was made in
        let phone = std::fs::metadata(self.dev.cgroup())?.ino();
        let mut all = sockets::tcp()?;
        if !all.is_empty() && all.iter().all(|s| s.cgroup.is_none()) {
            // nothing here tells a download, so no phone counts as idle
            return Err(io::Error::other(
                "this kernel does not say which sockets are the phone's (Linux 5.8 does)",
            ));
        }
        // (what was closed no longer matters; what is not accepted yet counts in its listening socket's queue)
        all.retain(|s| s.cgroup == Some(phone) && s.inode != 0);
        Ok(all)
    }

    /// Whether somebody reads the phone's frames now (ring.rs has the layout).
    fn wants_frames(&self) -> bool {
        let mut until = [0u8; 8];
        self.dev
            .ring_path()
            .ok()
            .and_then(|p| std::fs::File::open(p).ok())
            .and_then(|f| {
                f.read_exact_at(&mut until, crate::ring::WANT_NS as u64)
                    .ok()
            })
            .is_some_and(|()| {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                u128::from(u64::from_le_bytes(until)) > now.map_or(0, |n| n.as_nanos())
            })
    }

    /// Whether a process of the phone has an audio stream open: x86Sim's simaudio.py keeps a file named by its pid. (It
    /// may be silent: WebKit keeps its stream until the page that played something is closed.)
    fn plays_audio(&self) -> bool {
        let run = self
            .dev
            .dir
            .with_file_name(format!("run-a64-{}", self.dev.name()));
        std::fs::read_dir(run.join("simaudio-out"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| Path::new("/proc").join(e.file_name()).exists())
    }

    /// One of x86Sim's own commands at work on the phone (`x86sim test`, `x86sim log`): a program outside of the
    /// phone's unit, run by x86Sim for this device.
    pub fn host_command(&self) -> Option<u32> {
        let inside: HashSet<u32> = processes(&self.dev.cgroup()).into_iter().collect();
        let mut device = b"X86SIM_DEVICE=".to_vec();
        device.extend(self.dev.dir.as_os_str().as_encoded_bytes());
        std::fs::read_dir("/proc")
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .filter(|pid| !inside.contains(pid) && *pid != std::process::id())
            .find(|pid| {
                let read = |f| std::fs::read(format!("/proc/{pid}/{f}")).unwrap_or_default();
                let by_x86sim = |cmd: &[u8]| String::from_utf8_lossy(cmd).contains("x86sim");
                by_x86sim(&read("cmdline"))
                    && read("environ").split(|&b| b == 0).any(|v| v == device)
            })
    }

    /// Whether somebody used the phone since the last check.
    pub fn used_since(&self) -> bool {
        self.wants_frames() || self.marks.iter().any(|(path, last)| time_of(path) != *last)
    }

    /// What waits at the phone's sockets now, right before it is paused.
    pub fn door(&self) -> io::Result<Door> {
        let mut door = Door {
            request: self.request(),
            ..Door::default()
        };
        let owners = self.owners();
        let all = self.tcp()?;
        for s in &all {
            self.know(&mut door, s.clone(), &all, &owners);
        }
        for s in sockets::local()? {
            if owners.contains_key(&s.inode) {
                door.local.insert(s.cookie, s.queued);
            }
        }
        Ok(door)
    }

    /// The program that has each of the phone's sockets, by inode.
    fn owners(&self) -> HashMap<u32, String> {
        let of = |pid| {
            let program = program(pid).unwrap_or_default();
            sockets::of_process(pid).map(move |inode| (inode, program.clone()))
        };
        processes(&self.dev.cgroup())
            .into_iter()
            .flat_map(of)
            .collect()
    }

    /// Notes one of the phone's TCP sockets (`all`) as it is.
    fn know(&self, door: &mut Door, socket: Socket, all: &[Socket], owners: &HashMap<u32, String>) {
        let owner = owners.get(&socket.inode).map_or("", String::as_str);
        let asked = is_asked(&socket, all);
        if !(socket.listening || is_for_apps(owner) || asked) {
            door.others.insert(socket.cookie);
            return;
        }
        let queue = Queue {
            heard: self.connections.get(&socket.cookie).map(|c| c.heard),
            owner: owner.rsplit('/').next().unwrap_or_default().to_string(),
            asked,
            socket,
        };
        door.tcp.insert(queue.socket.cookie, queue);
    }

    /// What has come to the paused phone since the last time, if anything it is to be woken for, and how long it is to
    /// stay awake for it.
    pub fn knock(&self, door: &mut Door) -> io::Result<Option<(String, Duration)>> {
        let glance = |why: &str| Ok(Some((why.to_string(), GLANCE)));
        if self.wants_frames() {
            return glance("somebody reads its frames");
        }
        if self.request() != door.request {
            return glance("a request from x86sim");
        }
        let more = |s: &Socket| door.local.get(&s.cookie).is_some_and(|q| s.queued > *q);
        if sockets::local()?.iter().any(more) {
            return glance("a connection to one of its sockets");
        }
        let now = self.tcp_now(door)?;
        let served = |port| {
            let all = sockets::tcp().unwrap_or_default();
            all.iter().any(|s| s.listening && s.port == port)
        };
        Ok(news(door, &now, served))
    }

    /// The paused phone's TCP sockets: all there are the first time, then the known ones, each asked for by itself.
    fn tcp_now(&self, door: &mut Door) -> io::Result<Vec<Socket>> {
        if !std::mem::replace(&mut door.known, true) {
            // what a program opened in the moment before it was stopped is known from here on, without what waits at it
            let new =
                |s: &Socket| !door.tcp.contains_key(&s.cookie) && !door.others.contains(&s.cookie);
            let all = self.tcp()?;
            let opened: Vec<Socket> = all.iter().filter(|s| new(s)).cloned().collect();
            if !opened.is_empty() {
                let owners = self.owners();
                for s in opened {
                    self.know(
                        door,
                        Socket {
                            queued: 0,
                            ended: false,
                            ..s
                        },
                        &all,
                        &owners,
                    );
                }
            }
            return Ok(all);
        }
        let mut now = Vec::new();
        for q in door.tcp.values() {
            match sockets::again(&q.socket)? {
                Some(s) => now.push(s),
                // it cannot be gone: it shares its port with another (SO_REUSEPORT), which the kernel found
                None if q.socket.listening => return self.tcp(),
                None => {}
            }
        }
        Ok(now)
    }
}

/// What is new on the phone's TCP sockets, and how long to stay awake for it. `served`: whether anything on this
/// machine listens on a port.
fn news(
    door: &mut Door,
    now: &[Socket],
    served: impl Fn(u16) -> bool,
) -> Option<(String, Duration)> {
    // A server on this machine ended a connection, and the app may connect to it anew: at once when the server only
    // let go of a phone that did not answer (Metro's debugger does after a minute), but one that restarts takes a while
    let over = |q: &Queue| {
        let peer = q.socket.peer?;
        let why = format!("the server at {peer} ended a connection of {}", q.owner);
        let back = served(peer.port());
        Some((why, if back { GLANCE } else { Duration::MAX }))
    };
    for s in now {
        // (what is not known is a daemon's)
        let Some(q) = door.tcp.get_mut(&s.cookie) else {
            continue;
        };
        let more = s.queued.saturating_sub(q.socket.queued);
        let ended = s.ended && !q.socket.ended;
        // what may be a sign of life only; a server in the phone is asked for something, however short
        let ping = more <= PING && !q.asked && q.heard.is_some_and(|t| t.elapsed() < SILENCE);
        if ended && s.from_here && !q.asked {
            return over(q);
        }
        // (the end counts as a byte, and TLS says goodbye before it)
        if more > PING || (more > 0 && !ping && !ended) {
            let why = match s.peer {
                None => format!("a connection to port {} of {}", s.port, q.owner),
                Some(peer) => format!("{more} bytes from {peer} for {}", q.owner),
            };
            return Some((why, GLANCE));
        }
        if more > 0 {
            q.heard = Some(Instant::now());
        }
        (q.socket.queued, q.socket.ended) = (s.queued, s.ended);
    }
    let there: HashSet<u64> = now.iter().map(|s| s.cookie).collect();
    door.tcp
        .iter()
        .find(|(cookie, q)| q.socket.from_here && !q.asked && !there.contains(cookie))
        .and_then(|(_, q)| over(q))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn past() -> Past {
        Past {
            quiet: 60 * S,
            looks: VecDeque::new(),
        }
    }

    /// Looks every 5 s from `from` to `to`, `cpu` cores and `net` bytes a second; the seconds at which it was idle.
    fn run(p: &mut Past, from: u32, to: u32, cpu: f64, net: u64) -> Vec<u32> {
        let base = p.looks.back().map_or(Look::default(), |(_, l)| *l);
        (from..=to)
            .step_by(5)
            .filter(|t| {
                let n = u64::from(t - from);
                let look = Look {
                    used: false,
                    cpu: base.cpu + Duration::from_secs_f64(cpu * n as f64),
                    net: base.net + net * n,
                };
                p.add(*t * S, look)
            })
            .collect()
    }

    #[test]
    fn a_phone_nobody_uses_is_idle_after_the_wait() {
        let mut p = past();
        // an app that waits, with a poll now and then
        assert_eq!(run(&mut p, 0, 70, 0.02, 200), [60, 65, 70]);
        // a touch, and the wait starts again
        let used = Look {
            used: true,
            ..p.looks.back().unwrap().1
        };
        assert!(!p.add(75 * S, used));
        assert_eq!(run(&mut p, 80, 135, 0.02, 200), [135]);
    }

    #[test]
    fn an_app_at_work_is_not_idle() {
        // computing, then a download, then neither: idle once a whole wait has gone by without
        let mut p = past();
        assert!(run(&mut p, 0, 300, 0.9, 0).is_empty());
        assert!(run(&mut p, 305, 600, 0.02, 200_000).is_empty());
        assert_eq!(run(&mut p, 605, 680, 0.02, 200), [660, 665, 670, 675, 680]);
    }

    /// A connection of the phone to a server, on this machine or elsewhere.
    fn socket(cookie: u64, queued: u32, from_here: bool) -> Socket {
        let peer = if from_here {
            "127.0.0.1:8081"
        } else {
            "192.0.2.1:443"
        };
        Socket {
            cookie,
            queued,
            from_here,
            peer: Some(peer.parse().unwrap()),
            port: 50000,
            ..Socket::default()
        }
    }

    fn listener(cookie: u64, queued: u32) -> Socket {
        Socket {
            listening: true,
            peer: None,
            port: 9000,
            ..socket(cookie, queued, false)
        }
    }

    /// A paused phone with a silent connection to a server elsewhere, one to this machine that hears something every
    /// few seconds, and a listening socket.
    fn door() -> Door {
        let queue = |socket: Socket, heard| {
            let owner = "My App".to_string();
            (
                socket.cookie,
                Queue {
                    asked: false,
                    socket,
                    owner,
                    heard,
                },
            )
        };
        Door {
            tcp: [
                queue(socket(1, 0, false), None),
                queue(socket(2, 40, true), Some(Instant::now())),
                queue(listener(3, 0), None),
            ]
            .into(),
            ..Door::default()
        }
    }

    /// What is new when those have this much waiting.
    fn seen(d: &mut Door, silent: u32, pinged: u32, listening: u32) -> Option<String> {
        let now = [
            socket(1, silent, false),
            socket(2, pinged, true),
            listener(3, listening),
        ];
        news(d, &now, |_| true).map(|(why, _)| why)
    }

    #[test]
    fn what_arrives_wakes_a_paused_phone() {
        // signs of life pile up unread
        let mut d = door();
        for n in 0..1000 {
            assert_eq!(seen(&mut d, 0, 40 + 22 * n, 0), None);
        }
        // an edited module comes on the same connection
        let why = seen(&mut d, 0, 40 + 22 * 999 + 700, 0).unwrap();
        assert_eq!(why, "700 bytes from 127.0.0.1:8081 for My App");
        // a short message on the silent one
        let why = seen(&mut door(), 33, 40, 0).unwrap();
        assert_eq!(why, "33 bytes from 192.0.2.1:443 for My App");
        // the next request to a server in the phone, however short
        let mut d = door();
        d.tcp.get_mut(&2).unwrap().asked = true;
        assert_eq!(seen(&mut d, 0, 40, 0), None);
        let why = seen(&mut d, 0, 60, 0).unwrap();
        assert_eq!(why, "20 bytes from 127.0.0.1:8081 for My App");
        // somebody connects
        let why = seen(&mut door(), 0, 40, 1).unwrap();
        assert_eq!(why, "a connection to port 9000 of My App");
        // what arrives for a daemon does not matter
        let all = [
            socket(1, 0, false),
            socket(2, 40, true),
            listener(3, 0),
            socket(4, 5000, false),
        ];
        assert_eq!(news(&mut door(), &all, |_| true), None);
    }

    #[test]
    fn the_end_of_a_connection_wakes_it_only_from_this_machine() {
        let ended = |s| Socket { ended: true, ..s };
        // a server elsewhere closes an idle connection: TLS's goodbye and the end, or a reset
        let quiet = [
            ended(socket(1, 25, false)),
            socket(2, 40, true),
            listener(3, 0),
        ];
        assert_eq!(news(&mut door(), &quiet, |_| true), None);
        assert_eq!(news(&mut door(), &quiet[1..], |_| true), None);
        // the rest of an answer came with it
        let rest = [
            ended(socket(1, 2000, false)),
            socket(2, 40, true),
            listener(3, 0),
        ];
        assert!(news(&mut door(), &rest, |_| true).is_some());
        // Metro let go of it, or is gone and may come back
        let metro = [
            socket(1, 0, false),
            ended(socket(2, 41, true)),
            listener(3, 0),
        ];
        let (why, stay) = news(&mut door(), &metro, |port| port == 8081).unwrap();
        assert_eq!(
            why,
            "the server at 127.0.0.1:8081 ended a connection of My App"
        );
        assert_eq!(stay, GLANCE);
        let gone = [socket(1, 0, false), listener(3, 0)];
        assert_eq!(
            news(&mut door(), &gone, |_| false).unwrap().1,
            Duration::MAX
        );
        // it had ended before the pause and the app keeps it: nothing new
        let mut d = door();
        d.tcp.get_mut(&2).unwrap().socket = metro[1].clone();
        assert_eq!(news(&mut d, &metro, |_| true), None);
        // a test driver that is done with a server in the phone
        let mut d = door();
        d.tcp.get_mut(&2).unwrap().asked = true;
        assert_eq!(news(&mut d, &metro, |_| false), None);
        assert_eq!(news(&mut d, &gone, |_| false), None);
    }

    #[test]
    fn a_program_that_asks_a_server_in_the_phone_uses_it() {
        let at = |cookie, port, peer: &str| Socket {
            port,
            from_here: peer.starts_with("127."),
            peer: Some(peer.parse().unwrap()),
            ..socket(cookie, 0, false)
        };
        let all = [
            listener(1, 0),
            // a test driver on this machine, and one on another
            at(2, 9000, "127.0.0.1:41000"),
            at(3, 9000, "192.0.2.7:41000"),
            // an app's connection to its own server, both ends of it
            at(4, 9000, "127.0.0.1:52000"),
            at(5, 52000, "127.0.0.1:9000"),
            // an app's connection to Metro
            at(6, 53000, "127.0.0.1:8081"),
        ];
        let asked: Vec<u64> = all
            .iter()
            .filter(|s| is_asked(s, &all))
            .map(|s| s.cookie)
            .collect();
        assert_eq!(asked, [2, 3]);
    }

    #[test]
    fn tells_apps_from_daemons() {
        for app in [
            "/Volumes/SystemRoot/h/RuntimeRoot/Applications/MobileSafari.app/MobileSafari",
            "/Volumes/SystemRoot/h/data/Containers/Bundle/Application/0EA1/My App.app/My App",
            "/r/WebKit.framework/XPCServices/com.apple.WebKit.WebContent.xpc/com.apple.WebKit.WebContent",
        ] {
            assert!(is_app(app), "{app}");
        }
        for daemon in [
            "/r/RuntimeRoot/System/Library/CoreServices/SpringBoard.app/SpringBoard",
            "/usr/libexec/mediaremoted",
            "python3",
        ] {
            assert!(!is_app(daemon) && !is_for_apps(daemon), "{daemon}");
        }
        assert!(is_for_apps("/r/RuntimeRoot/usr/libexec/nsurlsessiond"));
        let stat = "42 (a b) S 1 1 1 0 -1 4194560 100 0 0 0 150 50 0 0 20 0 3 0 987654 1000 20";
        assert_eq!(cpu_of(stat), Some(2 * S));
    }
}
