//! Touches, buttons and keys to x86Sim's simhid socket (one text command per line).

use crate::phone::poll_pause;
use anyhow::{Context, Result};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The Command key's HID usage.
pub const KEY_COMMAND: u8 = 227;
/// A touch shorter than this does not register as a tap in iOS; a click's press and release arrive together.
const MIN_TAP: Duration = Duration::from_millis(80);
/// Touches that begin this close to an edge are system gestures (home indicator, Control Center), as in
/// Apple's Simulator.
const EDGE: f64 = 0.04;
/// How long a touch waits for phone.sh's watchdog to bring backboardd back (it restarts the whole phone, about a
/// minute, when backboardd alone does not come back).
const HEAL_WAIT: Duration = Duration::from_secs(180);
/// How long the watchdog takes at most to notice that backboardd stopped serving the socket (three checks 5 s apart).
const NOTICE_WAIT: Duration = Duration::from_secs(25);
/// iOS repeats a key that is held for this long.
const REPEATS: Duration = Duration::from_millis(400);

/// The hardware buttons simhid presses.
pub const BUTTONS: &[&str] = &[
    "home",
    "lock",
    "power",
    "side",
    "volup",
    "voldown",
    "mute",
    "siri",
    "action",
    "wallet",
    "playpause",
    "menu",
    "select",
    "back",
    "tv",
];

pub struct Hid {
    path: PathBuf,
    /// phone.sh's watchdog for this phone: the file it keeps while it brings backboardd (which serves simhid)
    /// back, and whether it runs.
    watchdog: Option<(PathBuf, Box<dyn Fn() -> bool + Send>)>,
    /// Tells the phone's apps whether a key is held down.
    held: Box<dyn Fn(bool) + Send>,
    sock: Option<UnixStream>,
    last_down: Instant,
    /// When a key last went out on this connection. None when simhid may first wait before it takes the next one: after
    /// a touch, and on a new connection.
    last_key: Option<Instant>,
}

/// The HID usage (page 7) for a character, and whether it needs shift (US QWERTY layout).
pub fn key_usage(c: char) -> Option<(u8, bool)> {
    Some(match c {
        'a'..='z' => (4 + (c as u8 - b'a'), false),
        'A'..='Z' => (4 + (c as u8 - b'A'), true),
        '1'..='9' => (0x1e + (c as u8 - b'1'), false),
        '0' => (0x27, false),
        '\n' => (0x28, false),
        '\u{8}' => (0x2a, false),
        '\t' => (0x2b, false),
        ' ' => (0x2c, false),
        '-' => (0x2d, false),
        '_' => (0x2d, true),
        '=' => (0x2e, false),
        '+' => (0x2e, true),
        '[' => (0x2f, false),
        '{' => (0x2f, true),
        ']' => (0x30, false),
        '}' => (0x30, true),
        '\\' => (0x31, false),
        '|' => (0x31, true),
        ';' => (0x33, false),
        ':' => (0x33, true),
        '\'' => (0x34, false),
        '"' => (0x34, true),
        '`' => (0x35, false),
        '~' => (0x35, true),
        ',' => (0x36, false),
        '<' => (0x36, true),
        '.' => (0x37, false),
        '>' => (0x37, true),
        '/' => (0x38, false),
        '?' => (0x38, true),
        '!' => (0x1e, true),
        '@' => (0x1f, true),
        '#' => (0x20, true),
        '$' => (0x21, true),
        '%' => (0x22, true),
        '^' => (0x23, true),
        '&' => (0x24, true),
        '*' => (0x25, true),
        '(' => (0x26, true),
        ')' => (0x27, true),
        _ => return None,
    })
}

fn edge(x: f64, y: f64) -> &'static str {
    if y >= 1.0 - EDGE {
        "bottom"
    } else if y <= EDGE {
        "top"
    } else if x <= EDGE {
        "left"
    } else if x >= 1.0 - EDGE {
        "right"
    } else {
        "none"
    }
}

/// How much of what was sent on a Unix socket the other end has not read yet.
#[cfg(target_os = "linux")]
fn unread(sock: &UnixStream) -> Option<usize> {
    use std::os::fd::AsRawFd;
    let mut n: libc::c_int = 0;
    // SAFETY: TIOCOUTQ writes one int through the pointer, to `n`, which outlives the call; the descriptor is open.
    #[allow(unsafe_code)]
    let r = unsafe { libc::ioctl(sock.as_raw_fd(), libc::TIOCOUTQ, &mut n) };
    (r == 0).then_some(n as usize)
}

#[cfg(not(target_os = "linux"))]
fn unread(_: &UnixStream) -> Option<usize> {
    None
}

impl Hid {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            watchdog: None,
            held: Box::new(|_| ()),
            sock: None,
            last_down: Instant::now(),
            last_key: None,
        }
    }

    /// phone.sh's watchdog for the phone: the file it keeps while it restarts the phone's backboardd, and whether
    /// it runs. A touch then waits for it instead of failing.
    pub fn with_watchdog(
        mut self,
        marker: PathBuf,
        running: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        self.watchdog = Some((marker, Box::new(running)));
        self
    }

    /// `held` tells the phone's apps whether a key is held down: one that is busy hears late that a key was let go, and
    /// repeats it until then.
    pub fn telling_apps(mut self, held: impl Fn(bool) + Send + 'static) -> Self {
        self.held = Box::new(held);
        self
    }

    /// Whether the watchdog is bringing the phone back now (its file is there).
    fn healing(&self) -> bool {
        self.watchdog
            .as_ref()
            .is_some_and(|(marker, _)| marker.exists())
    }

    /// Whether to keep waiting for a socket that refuses connections: while the watchdog brings backboardd back (up
    /// to HEAL_WAIT), and, when it runs, for the time it takes to notice that backboardd stopped (NOTICE_WAIT).
    fn worth_waiting(&self, waited: Duration) -> bool {
        let Some((_, running)) = &self.watchdog else {
            return false;
        };
        waited < HEAL_WAIT && (self.healing() || (waited < NOTICE_WAIT && running()))
    }

    /// Connects to simhid, retrying for a second: a phone that has just booted can lack the socket for a moment.
    /// While the watchdog brings the phone back it waits until that is done (the socket can answer before the phone
    /// has finished starting again).
    fn connect(&self) -> Result<UnixStream> {
        let start = Instant::now();
        let mut tries = 0;
        let mut said = false;
        let mut say = || {
            if !said {
                eprintln!(
                    "agent-sim: the phone's touch input stopped; waiting for its watchdog to bring it back"
                );
                said = true;
            }
        };
        loop {
            if self.healing() && start.elapsed() < HEAL_WAIT {
                say();
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            match UnixStream::connect(&self.path) {
                Ok(s) => return Ok(s),
                Err(_) if tries < 5 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(_) if self.worth_waiting(start.elapsed()) => {
                    say();
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!(
                            "connecting to {} (the phone's touch input, served by backboardd; \
                             `agent-sim status` says how the phone is)",
                            self.path.display()
                        )
                    });
                }
            }
        }
    }

    fn send(&mut self, line: &str) -> Result<()> {
        for attempt in 0..2 {
            if self.sock.is_none() {
                self.sock = Some(self.connect()?);
            }
            let sock = self.sock.as_mut().unwrap();
            if sock.write_all(format!("{line}\n").as_bytes()).is_ok() {
                return Ok(());
            }
            self.sock = None;
            self.last_key = None;
            if attempt == 1 {
                anyhow::bail!("simhid closed the connection");
            }
        }
        Ok(())
    }

    /// `phase` is down, move or up; x and y are 0..1 from the top left.
    pub fn touch(&mut self, phase: &str, x: f64, y: f64) -> Result<()> {
        let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        match phase {
            "down" => {
                self.last_down = Instant::now();
                self.send(&format!("touch down {x:.5} {y:.5} {}", edge(x, y)))
            }
            "move" => self.send(&format!("touch move {x:.5} {y:.5}")),
            "up" => {
                let held = self.last_down.elapsed();
                if held < MIN_TAP {
                    std::thread::sleep(MIN_TAP - held);
                }
                self.last_key = None;
                self.send(&format!("touch up {x:.5} {y:.5}"))
            }
            _ => Ok(()),
        }
    }

    /// A touch going down at x, y as `edge` says (none, bottom, top, left, right) rather than as its position says.
    pub fn touch_edge(&mut self, phase: &str, x: f64, y: f64, edge: &str) -> Result<()> {
        if phase != "down" {
            return self.touch(phase, x, y);
        }
        let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        self.last_down = Instant::now();
        self.send(&format!("touch down {x:.5} {y:.5} {edge}"))
    }

    /// Two-finger touch (`phase` is down, move or up); coordinates are 0..1 on the physical panel.
    pub fn touch2(&mut self, phase: &str, p1: (f64, f64), p2: (f64, f64)) -> Result<()> {
        let (x1, y1) = (p1.0.clamp(0.0, 1.0), p1.1.clamp(0.0, 1.0));
        let (x2, y2) = (p2.0.clamp(0.0, 1.0), p2.1.clamp(0.0, 1.0));
        match phase {
            "down" => {
                self.last_down = Instant::now();
                self.send(&format!("touch2 down {x1:.5} {y1:.5} {x2:.5} {y2:.5}"))
            }
            "move" => self.send(&format!("touch2 move {x1:.5} {y1:.5} {x2:.5} {y2:.5}")),
            "up" => {
                let held = self.last_down.elapsed();
                if held < MIN_TAP {
                    std::thread::sleep(MIN_TAP - held);
                }
                self.last_key = None;
                self.send(&format!("touch2 up {x1:.5} {y1:.5} {x2:.5} {y2:.5}"))
            }
            _ => Ok(()),
        }
    }

    /// `name` is one of BUTTONS (simhid only logs a name it does not know).
    pub fn button(&mut self, name: &str, down: bool) -> Result<()> {
        if !BUTTONS.contains(&name) {
            return Ok(());
        }
        self.send(&format!(
            "button {name} {}",
            if down { "down" } else { "up" }
        ))
    }

    /// One key (a HID usage on the keyboard page) going down or up.
    pub fn key(&mut self, usage: u8, down: bool) -> Result<()> {
        if down {
            self.warm_keys()?;
        }
        (self.held)(down);
        self.send(&format!("key {} {usage}", if down { "down" } else { "up" }))
    }

    /// One key, held for `time`.
    pub fn press(&mut self, usage: u8, time: Duration) -> Result<()> {
        self.warm_keys()?;
        (self.held)(time >= REPEATS);
        self.send(&format!("key down {usage}"))?;
        std::thread::sleep(time);
        self.key(usage, false)
    }

    /// simhid sleeps on the first key command of a session for up to SIMHID_KB_TOUCH_GUARD_MS (1000 ms) after a touch
    /// lift or SIMHID_KB_FIRST_SETTLE_MS (800 ms) on first attach. Lines sent while it sleeps queue in the socket and
    /// then drain back-to-back in <1 ms, scrambling Shift, dropping trailing keys and making a held key a zero-length
    /// press. A harmless release of F24, a key nothing holds, goes first (not of a modifier, which an earlier
    /// `key shift --down` may be holding), and once simhid has taken it, another: simhid takes a connection's lines one
    /// after the other, so it reads the second when it is done with the first, which is mostly at once.
    fn warm_keys(&mut self) -> Result<()> {
        // simhid also puts the keyboard away after 30 s without a key (SIMHID_KB_IDLE_S)
        const ATTACHED: Duration = Duration::from_secs(20);
        if self.last_key.is_none_or(|t| t.elapsed() > ATTACHED) {
            for _ in 0..2 {
                self.send("key up 115")?;
                self.wait_until_read();
            }
        }
        self.last_key = Some(Instant::now());
        Ok(())
    }

    /// Waits until simhid has read what was sent to it (for as long as it can take before it reads a first key: a phone
    /// that is too busy for that gets its keys then, as they are).
    fn wait_until_read(&self) {
        const LONGEST: Duration = Duration::from_millis(1850);
        let start = Instant::now();
        while start.elapsed() < LONGEST {
            match self.sock.as_ref().and_then(unread) {
                Some(0) => return,
                // what is left is not known: wait it out
                None => std::thread::sleep(LONGEST),
                Some(_) => std::thread::sleep(poll_pause(start.elapsed())),
            }
        }
    }

    /// Types `s` key by key. Keys pressed back to back were dropped (a web field kept one character of
    /// seventeen, a search field five of nine): each key is held and followed by a pause, as a fast typist's are.
    pub fn text(&mut self, s: &str) -> Result<()> {
        const HOLD: Duration = Duration::from_millis(25);
        const GAP: Duration = Duration::from_millis(40);
        let keys: Vec<(u8, bool)> = s.chars().filter_map(key_usage).collect();
        if keys.is_empty() {
            return Ok(());
        }
        // one plain key (a Return) goes at once; more, or a shifted one, wait out simhid's settle first
        if keys.len() > 1 || keys[0].1 {
            self.warm_keys()?;
        }
        for (usage, shift) in keys {
            (self.held)(false);
            if shift {
                self.send("key down 225")?;
                std::thread::sleep(HOLD);
            }
            self.send(&format!("key down {usage}"))?;
            std::thread::sleep(HOLD);
            self.send(&format!("key up {usage}"))?;
            if shift {
                std::thread::sleep(HOLD);
                self.send("key up 225")?;
                std::thread::sleep(HOLD);
            }
            std::thread::sleep(GAP);
        }
        self.last_key = Some(Instant::now());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agent-sim-input-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn waits_for_the_watchdog_only_while_it_can_help() {
        let d = scratch("wait");
        let marker = d.join(".agent-sim-healing");
        // no watchdog: a refused socket is an error at once
        assert!(!Hid::new(d.join("simhid.sock")).worth_waiting(Duration::ZERO));
        // a watchdog that runs: waited for as long as it takes to notice
        let watched = Hid::new(d.join("simhid.sock")).with_watchdog(marker.clone(), || true);
        assert!(watched.worth_waiting(Duration::from_secs(5)));
        assert!(!watched.worth_waiting(NOTICE_WAIT));
        // none running: nothing will bring the socket back
        let unwatched = Hid::new(d.join("simhid.sock")).with_watchdog(marker.clone(), || false);
        assert!(!unwatched.worth_waiting(Duration::ZERO));
        // while it heals the phone, up to HEAL_WAIT whether or not it is still seen running
        std::fs::write(&marker, "").unwrap();
        assert!(unwatched.healing());
        assert!(unwatched.worth_waiting(Duration::from_secs(100)));
        assert!(!unwatched.worth_waiting(HEAL_WAIT));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_refused_socket_without_a_watchdog_fails_fast() {
        let d = scratch("fast");
        let t = Instant::now();
        let e = Hid::new(d.join("simhid.sock"))
            .with_watchdog(d.join(".agent-sim-healing"), || false)
            .connect()
            .unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(3));
        assert!(format!("{e:#}").contains("agent-sim status"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_first_key_goes_out_once_simhid_is_done_with_the_release_before_it() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;
        let d = scratch("keys");
        let simhid = UnixListener::bind(d.join("simhid.sock")).unwrap();
        let took = std::thread::scope(|s| {
            let served = s.spawn(move || {
                let mut sock = simhid.accept().unwrap().0;
                let mut buf = [0u8; 256];
                let mut said = Vec::new();
                loop {
                    let n = sock.read(&mut buf).unwrap();
                    if n == 0 {
                        return said;
                    }
                    said.push((
                        Instant::now(),
                        String::from_utf8_lossy(&buf[..n]).into_owned(),
                    ));
                    if said.len() == 1 {
                        // the wait after a touch
                        std::thread::sleep(Duration::from_millis(300));
                    }
                }
            });
            let mut h = Hid::new(d.join("simhid.sock"));
            let start = Instant::now();
            h.key(40, true).unwrap();
            let took = start.elapsed();
            // warmed: the next one goes at once
            let start = Instant::now();
            h.key(40, false).unwrap();
            assert!(start.elapsed() < Duration::from_millis(50));
            drop(h);
            let said = served.join().unwrap();
            assert_eq!(said[0].1, "key up 115\n");
            // the key itself was not sent while simhid slept: it did not come along with the second release
            assert_eq!(said[1].1, "key up 115\n");
            assert!(said[2].1.starts_with("key down 40\n"));
            took
        });
        assert!(took >= Duration::from_millis(295), "{took:?}");
        assert!(took < Duration::from_millis(800), "{took:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_connection_that_sent_no_key_for_long_is_made_ready_again() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;
        let d = scratch("pause");
        let simhid = UnixListener::bind(d.join("simhid.sock")).unwrap();
        let served = std::thread::spawn(move || {
            let mut said = String::new();
            let mut sock = simhid.accept().unwrap().0;
            sock.read_to_string(&mut said).unwrap();
            said
        });
        let mut h = Hid::new(d.join("simhid.sock"));
        h.key(40, true).unwrap();
        h.key(40, false).unwrap();
        h.text("a").unwrap();
        h.key(41, true).unwrap();
        // the browser view keeps its connection while nobody types
        h.last_key = h.last_key.unwrap().checked_sub(Duration::from_secs(21));
        h.key(42, true).unwrap();
        drop(h);
        let ready = "key up 115\nkey up 115\n";
        let first = "key down 40\nkey up 40\nkey down 4\nkey up 4\nkey down 41\n";
        let said = served.join().unwrap();
        assert_eq!(said, format!("{ready}{first}{ready}key down 42\n"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_key_that_is_held_for_long_is_said_to_be_held() {
        use std::os::unix::net::UnixListener;
        let d = scratch("held");
        let simhid = UnixListener::bind(d.join("simhid.sock")).unwrap();
        let served = std::thread::spawn(move || {
            let mut sock = simhid.accept().unwrap().0;
            std::io::copy(&mut sock, &mut std::io::sink()).unwrap();
        });
        let (told, said) = std::sync::mpsc::channel();
        let mut h = Hid::new(d.join("simhid.sock")).telling_apps(move |held| {
            let _ = told.send(held);
        });
        let said = || said.try_iter().collect::<Vec<bool>>();
        h.press(42, Duration::from_millis(60)).unwrap();
        assert_eq!(said(), [false, false]);
        h.press(42, REPEATS).unwrap();
        assert_eq!(said(), [true, false]);
        h.text("a\n").unwrap();
        assert_eq!(said(), [false, false]);
        h.key(26, true).unwrap();
        assert_eq!(said(), [true]);
        h.key(26, false).unwrap();
        assert_eq!(said(), [false]);
        drop(h);
        served.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn keys_match_hid_usages() {
        assert_eq!(key_usage('a'), Some((4, false)));
        assert_eq!(key_usage('Z'), Some((29, true)));
        assert_eq!(key_usage('0'), Some((0x27, false)));
        assert_eq!(key_usage('\n'), Some((0x28, false)));
        assert_eq!(key_usage('é'), None);
    }

    #[test]
    fn key_usage_covers_all_printable_ascii() {
        for b in b' '..=b'~' {
            let c = b as char;
            assert!(key_usage(c).is_some(), "missing HID usage for {c:?}");
        }
        assert_eq!(key_usage('^'), Some((0x23, true)));
        assert_eq!(key_usage('['), Some((0x2f, false)));
        assert_eq!(key_usage('{'), Some((0x2f, true)));
        assert_eq!(key_usage(']'), Some((0x30, false)));
        assert_eq!(key_usage('}'), Some((0x30, true)));
        assert_eq!(key_usage('\\'), Some((0x31, false)));
        assert_eq!(key_usage('|'), Some((0x31, true)));
        assert_eq!(key_usage('`'), Some((0x35, false)));
        assert_eq!(key_usage('~'), Some((0x35, true)));
        assert_eq!(key_usage('<'), Some((0x36, true)));
        assert_eq!(key_usage('>'), Some((0x37, true)));
    }

    #[test]
    fn edges_follow_apples_simulator() {
        assert_eq!(edge(0.5, 0.99), "bottom");
        assert_eq!(edge(0.5, 0.01), "top");
        assert_eq!(edge(0.5, 0.5), "none");
    }
}
