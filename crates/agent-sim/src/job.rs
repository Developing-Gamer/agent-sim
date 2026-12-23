//! Requests to x86Sim's job inside the phone (`com.x86sim.openurl`), which does there what `simctl` does on a Mac:
//! list, start and stop apps, open URLs, read the clipboard, set permissions, the location and the appearance.
//!
//! x86Sim's command line sends the same requests, but starting it (a shell, then Python) takes longer than most of
//! them. A request is a line in a file that the job watches for in the phone's data directory; its answer is a line in
//! the job's log. The job runs as long as the phone does and takes one request at a time.

use crate::device::Device;
use crate::phone;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long a request may take, waiting for its turn included, before the phone counts as not answering.
const TIMEOUT: Duration = Duration::from_secs(60);
/// The same for an install, which the job itself gives up after two minutes.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(130);

/// Asks the job to do `cmd` with `args` (a JSON object) and returns its answer. An answer that says it could not is an
/// error, with the phone's own reason.
pub fn ask(dev: &Device, cmd: &str, args: Value) -> Result<Value> {
    ask_within(dev, cmd, args, TIMEOUT)
}

pub fn ask_within(dev: &Device, cmd: &str, mut args: Value, timeout: Duration) -> Result<Value> {
    args["cmd"] = json!(cmd);
    let id = request_id();
    let key = format!("result {id} ");
    let answer = exchange(dev, &format!("req {id} {args}"), cmd, timeout, |line| {
        let said = line.strip_prefix(&key)?;
        Some(serde_json::from_str::<Value>(said).with_context(|| format!("{cmd}: {said}")))
    })??;
    if answer["ok"].as_bool() != Some(true) {
        bail!(
            "{cmd}: {}",
            answer["error"].as_str().unwrap_or("the phone refused")
        );
    }
    Ok(answer)
}

/// Opens `url` as `simctl openurl` does, and returns the bundle id of the app that took it.
pub fn open_url(dev: &Device, url: &str) -> Result<String> {
    if !is_url(url) {
        bail!("{url:?} is not a URL (https://example.com, or an app's own myapp://...)");
    }
    match exchange(dev, url, "openurl", TIMEOUT, |line| opened(line, url))? {
        Opened::By(app) => Ok(app),
        Opened::Not(why) => bail!("cannot open {url}: {why}"),
    }
}

/// Has iOS install the app in the folder `path` of the phone's data directory, as `simctl install` does: its installer
/// copies the app to its place, makes its data container and registers it, so that its icon comes up.
pub fn install(dev: &Device, path: &str) -> Result<()> {
    exchange(
        dev,
        &format!("install {path}"),
        "install",
        INSTALL_TIMEOUT,
        |line| outcome(line.strip_prefix("install ")?.split_once(path)?.1),
    )?
    .map_err(|why| anyhow::anyhow!("the phone did not install the app: {why}"))
}

/// Removes an app and its data, as `simctl uninstall` does.
pub fn uninstall(dev: &Device, bundle: &str) -> Result<()> {
    exchange(
        dev,
        &format!("uninstall {bundle}"),
        "uninstall",
        TIMEOUT,
        |line| outcome(line.strip_prefix("uninstall ")?.strip_prefix(bundle)?),
    )?
    .map_err(|why| anyhow::anyhow!("the phone did not remove {bundle}: {why}"))
}

/// What the end of a line of the log says became of an app: `: ok`, or `: ` and why not. An install has the app's
/// bundle id before it: ` (com.example.app): ok`.
fn outcome(said: &str) -> Option<Result<(), String>> {
    let (id, how) = said.split_once(": ")?;
    if !id.is_empty() && !(id.starts_with(" (") && id.ends_with(')')) {
        return None;
    }
    let how = how.trim();
    Some(if how == "ok" || how.starts_with("ok ") {
        Ok(())
    } else {
        Err(how.to_string())
    })
}

/// Whether `url` starts with a scheme and is one line. The job takes a request per line, and takes some first words
/// (`install`, `app`) for commands of their own.
fn is_url(url: &str) -> bool {
    let scheme = url.split_once(':').map_or("", |(s, _)| s);
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        && !url.contains(['\n', '\r'])
        && url.trim() == url
}

#[derive(Debug, PartialEq)]
enum Opened {
    By(String),
    Not(String),
}

/// What a line of the log says became of `url`; None when it is about something else (another URL that starts the same).
fn opened(line: &str, url: &str) -> Option<Opened> {
    let said = line.strip_prefix("openurl ")?.strip_prefix(url)?;
    if let Some((app, how)) = said.strip_prefix(" -> ").and_then(|s| s.split_once(": ")) {
        return Some(if how.starts_with("ok") {
            Opened::By(app.to_string())
        } else {
            Opened::Not(format!("{app}: {how}"))
        });
    }
    let why = said.strip_prefix(": ")?;
    matches!(why, "no app for the scheme" | "not a URL").then(|| Opened::Not(why.to_string()))
}

/// Sends a line to the job and waits for the line of its log that `pick` accepts.
fn exchange<T>(
    dev: &Device,
    line: &str,
    what: &str,
    timeout: Duration,
    pick: impl Fn(&str) -> Option<T>,
) -> Result<T> {
    let data = phone::data_dir(dev);
    let tmp = data.join("tmp");
    let mut log = Log::from_now_on(data.join("var/log/x86sim-openurl.log"));
    let mut patience = Patience::new(dev, what, timeout);
    put(&tmp, line, &mut patience)?;
    let start = Instant::now();
    loop {
        if let Some(v) = log.lines().iter().find_map(|l| pick(l)) {
            return Ok(v);
        }
        if let Err(e) = patience.left() {
            take_back(&tmp, line);
            return Err(e);
        }
        std::thread::sleep(phone::poll_pause(start.elapsed()));
    }
}

/// How long to go on waiting for the phone.
struct Patience<'a> {
    dev: &'a Device,
    what: &'a str,
    timeout: Duration,
    start: Instant,
    checked: Instant,
}

impl<'a> Patience<'a> {
    fn new(dev: &'a Device, what: &'a str, timeout: Duration) -> Self {
        let start = Instant::now();
        Self {
            dev,
            what,
            timeout,
            start,
            checked: start,
        }
    }

    /// An error once the time is up, or when the phone is off: it answers nothing then, so that is said within a
    /// second rather than at the timeout.
    fn left(&mut self) -> Result<()> {
        if self.start.elapsed() > self.timeout {
            let e = anyhow::anyhow!(
                "{}: no answer in {} s",
                self.what,
                self.timeout.as_secs_f64()
            );
            return Err(phone::hung_hint(self.dev, e));
        }
        if self.checked.elapsed() > Duration::from_secs(1) {
            self.checked = Instant::now();
            if !phone::is_running(self.dev) {
                return Err(phone::not_running(self.dev));
            }
        }
        Ok(())
    }
}

/// An id no other request has.
pub fn request_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!(
        "{:x}.{ns:x}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The file the job takes requests from: it takes the file whole and removes it.
pub const PLACE: &str = "x86sim-openurl";

/// Puts a request where the job looks for one. Whoever asks (this, or x86Sim's own commands) writes a file of its own,
/// waits until the request before is gone and moves its file into place, holding a lock from the wait to the move: so
/// no request replaces another.
fn put(tmp: &Path, line: &str, patience: &mut Patience) -> Result<()> {
    let place = tmp.join(PLACE);
    let own = tmp.join(format!("{PLACE}.new.{}", request_id()));
    std::fs::write(&own, format!("{line}\n"))
        .with_context(|| format!("writing {}", own.display()))?;
    let lock = lock_file(tmp)?;
    let mut mine = false;
    loop {
        mine = mine || try_lock(&lock);
        if mine && !place.exists() {
            return std::fs::rename(&own, &place)
                .with_context(|| format!("writing {}", place.display()));
        }
        if let Err(e) = patience.left() {
            let _ = std::fs::remove_file(&own);
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Removes a request the job never took, which it would otherwise act on when the phone is booted next.
fn take_back(tmp: &Path, line: &str) {
    let place = tmp.join(PLACE);
    let Ok(lock) = lock_file(tmp) else { return };
    if try_lock(&lock) && std::fs::read_to_string(&place).is_ok_and(|l| l.trim_end() == line) {
        let _ = std::fs::remove_file(&place);
    }
}

/// The file whose lock says whose turn it is to put a request; the lock goes when the file is closed.
fn lock_file(tmp: &Path) -> Result<File> {
    let path = tmp.join(format!("{PLACE}.lock"));
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))
}

fn try_lock(f: &File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: flock(2) on a descriptor that stays open through the call; no memory is shared.
    #[allow(unsafe_code)]
    unsafe {
        libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0
    }
}

/// The lines added to a log file from one moment on.
struct Log {
    path: PathBuf,
    /// Up to where it has been read: the start of a line.
    at: u64,
}

impl Log {
    fn from_now_on(path: PathBuf) -> Self {
        let at = std::fs::metadata(&path).map_or(0, |m| m.len());
        Self { path, at }
    }

    /// The lines completed since the last call.
    fn lines(&mut self) -> Vec<String> {
        let len = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        if len < self.at {
            // started anew (the phone was booted again)
            self.at = 0;
        }
        if len == self.at {
            return Vec::new();
        }
        let mut new = Vec::new();
        let read = File::open(&self.path).and_then(|mut f| {
            f.seek(SeekFrom::Start(self.at))?;
            f.read_to_end(&mut new)
        });
        let Some(end) = new
            .iter()
            .rposition(|&b| b == b'\n')
            .filter(|_| read.is_ok())
        else {
            return Vec::new();
        };
        self.at += end as u64 + 1;
        String::from_utf8_lossy(&new[..end])
            .lines()
            .map(str::to_string)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone(name: &str) -> Device {
        let dir = std::env::temp_dir().join(format!("agent-sim-job-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data/tmp")).unwrap();
        std::fs::create_dir_all(dir.join("data/var/log")).unwrap();
        Device::unused(dir)
    }

    /// Plays the job for `n` requests: takes each, and writes what `answer` makes of it to the log in the pieces given.
    fn job(dev: &Device, n: usize, answer: impl Fn(&str) -> Vec<String>) -> Vec<String> {
        use std::io::Write;
        let data = phone::data_dir(dev);
        let mut log = OpenOptions::new()
            .append(true)
            .create(true)
            .open(data.join("var/log/x86sim-openurl.log"))
            .unwrap();
        let mut taken = Vec::new();
        while taken.len() < n {
            let place = data.join("tmp").join(PLACE);
            let Ok(line) = std::fs::read_to_string(&place) else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            std::fs::remove_file(&place).unwrap();
            for piece in answer(line.trim_end()) {
                log.write_all(piece.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
            taken.push(line);
        }
        taken
    }

    #[test]
    fn an_answer_is_read_whole_and_by_its_id() {
        let dev = phone("ask");
        std::thread::scope(|s| {
            let served = s.spawn(|| {
                job(&dev, 2, |line| {
                    let id = line.split(' ').nth(1).unwrap().to_string();
                    if line.contains("refuse") {
                        return vec![format!(
                            "result {id} {{\"ok\":false,\"error\":\"not running\"}}\n"
                        )];
                    }
                    vec![
                        "openurl: ready\nresult other {\"ok\":true,\"apps\":1}\n".into(),
                        // a long answer arrives in pieces
                        format!("result {id} {{\"ok\":true,"),
                        "\"apps\":2}\n".into(),
                    ]
                })
            });
            let v = ask(&dev, "listapps", json!({})).unwrap();
            assert_eq!(v["apps"], 2);
            let e = ask(&dev, "terminate", json!({"bundle": "refuse"})).unwrap_err();
            assert_eq!(format!("{e:#}"), "terminate: not running");
            let taken = served.join().unwrap();
            assert!(taken[0].starts_with("req ") && taken[0].contains(r#""cmd":"listapps""#));
        });
        let _ = std::fs::remove_dir_all(&dev.dir);
    }

    #[test]
    fn requests_at_once_all_get_their_own_answer() {
        let dev = phone("many");
        std::thread::scope(|s| {
            s.spawn(|| {
                job(&dev, 24, |line| {
                    let (head, args) = line.split_once(" {").unwrap();
                    let id = head.strip_prefix("req ").unwrap();
                    vec![format!("result {id} {{\"ok\":true,{args}\n")]
                })
            });
            let dev = &dev;
            for n in 0..24 {
                s.spawn(move || {
                    let v = ask(dev, "echo", json!({ "n": n })).unwrap();
                    assert_eq!(v["n"], n);
                });
            }
        });
        let _ = std::fs::remove_dir_all(&dev.dir);
    }

    #[test]
    fn a_request_nobody_took_does_not_wait_for_the_next_boot() {
        let dev = phone("off");
        let start = Instant::now();
        assert!(ask(&dev, "launch", json!({"bundle": "com.example.app"})).is_err());
        assert!(start.elapsed() < Duration::from_secs(10));
        let left: Vec<_> = std::fs::read_dir(dev.dir.join("data/tmp"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["x86sim-openurl.lock"]);
        let _ = std::fs::remove_dir_all(&dev.dir);
    }

    #[test]
    fn what_became_of_a_url() {
        let url = "https://example.com/a";
        let by = |app: &str| Some(Opened::By(app.into()));
        assert_eq!(
            opened(
                "openurl https://example.com/a -> com.apple.mobilesafari: ok <FBProcess: 0x1>",
                url
            ),
            by("com.apple.mobilesafari")
        );
        // another URL that starts the same
        assert_eq!(opened("openurl https://example.com/ab -> x: ok", url), None);
        assert_eq!(
            opened("openurl foo://bar: no app for the scheme", "foo://bar"),
            Some(Opened::Not("no app for the scheme".into()))
        );
        assert!(matches!(
            opened(
                "openurl https://example.com/a -> com.apple.mobilesafari: error Error Domain=FBSOpen",
                url
            ),
            Some(Opened::Not(_))
        ));
        assert_eq!(opened("result 1 {}", url), None);
    }

    #[test]
    fn only_urls_are_sent_as_urls() {
        for ok in [
            "https://example.com",
            "tel:123",
            "my-app+x://a b?c=d",
            "HTTP://X",
        ] {
            assert!(is_url(ok), "{ok}");
        }
        for no in [
            "",
            "example.com",
            "install /tmp/a:b",
            "app com.example",
            "https://a\ninstall /b",
            " https://a",
            "://x",
            "1a:b",
        ] {
            assert!(!is_url(no), "{no}");
        }
    }

    #[test]
    fn an_install_is_answered_by_the_line_about_its_folder() {
        let dev = phone("install");
        std::thread::scope(|s| {
            let served = s.spawn(|| {
                job(&dev, 4, |line| {
                    let (cmd, what) = line.split_once(' ').unwrap();
                    let said = match (cmd, what) {
                        ("install", "tmp/a/My App.app") => "ok IXPlaceholder",
                        ("install", _) => "failed Error Domain=MIInstallerErrorDomain Code=13",
                        (_, "com.a") => "ok ",
                        _ => "failed Error Domain=IXErrorDomain",
                    };
                    if cmd == "uninstall" {
                        return vec![format!("uninstall com.other: ok \n{line}: {said}\n")];
                    }
                    vec![
                        "install: options <MIInstallOptions>\n".into(),
                        "install /phone/data/tmp/other/My App.app (com.b): failed\n".into(),
                        format!("install /phone/data/{what} (com.a): {said}\n"),
                    ]
                })
            });
            install(&dev, "tmp/a/My App.app").unwrap();
            let e = install(&dev, "tmp/b/My App.app").unwrap_err();
            assert!(format!("{e:#}").ends_with("Code=13"), "{e:#}");
            uninstall(&dev, "com.a").unwrap();
            let e = uninstall(&dev, "com.gone").unwrap_err();
            assert!(
                format!("{e:#}").contains("did not remove com.gone"),
                "{e:#}"
            );
            assert_eq!(
                served.join().unwrap(),
                [
                    "install tmp/a/My App.app\n",
                    "install tmp/b/My App.app\n",
                    "uninstall com.a\n",
                    "uninstall com.gone\n"
                ]
            );
        });
    }
}
