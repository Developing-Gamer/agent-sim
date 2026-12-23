//! What a CI job uploads when a test fails: the screen at the failure (a screenshot, the last seconds as a video, the
//! UI snapshot as text), the app's logs and crash report, the phone's state, and an index.html / summary.md report.
//!
//! During `agent-sim test --artifacts DIR` each phone keeps its last seconds of frames in memory (a few frames a
//! second, at half size), and a test's failure line in x86Sim's output writes them out with the rest. Only failed
//! tests are captured unless `--artifacts-for all` asks for every one.

use crate::cmd;
use crate::device::Device;
use crate::mp4::Mp4;
use crate::phone;
use crate::ring::Ring;
use crate::shard::{Case, Report, Status, Watcher, xml};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Frames a second the in-memory recording keeps at most, and for how long.
const RING_FPS: u32 = 3;
const RING: Duration = Duration::from_secs(12);

struct Shot {
    at: Instant,
    width: usize,
    height: usize,
    bgra: Vec<u8>,
}

/// A phone's last seconds of frames, kept in memory by a thread of its own: about 1.4 MB for each change of the screen
/// at half size, so 50 MB a phone at most.
pub struct FrameRing {
    frames: Arc<Mutex<VecDeque<Arc<Shot>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    orientation: String,
}

/// Every other pixel of every other row: a quarter of the memory, still readable for what was on screen.
fn half(width: usize, height: usize, bgra: &[u8]) -> (usize, usize, Vec<u8>) {
    if width < 500 {
        return (width, height, bgra.to_vec());
    }
    let (w, h) = (width / 2, height / 2);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = &bgra[(2 * y) * width * 4..];
        for x in 0..w {
            out.extend_from_slice(&row[2 * x * 4..2 * x * 4 + 4]);
        }
    }
    (w, h, out)
}

impl FrameRing {
    pub fn start(dev: &Device) -> Result<Self> {
        let mut ring = Ring::new(&dev.ring_path()?);
        let frames: Arc<Mutex<VecDeque<Arc<Shot>>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (f, s) = (frames.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let period = Duration::from_secs_f64(1.0 / RING_FPS as f64);
            let mut seen = 0;
            while !s.load(Ordering::Relaxed) {
                let t = Instant::now();
                let new = (ring.seq() != seen).then(|| ring.latest()).flatten();
                let mut q = f.lock().unwrap();
                if let Some(fr) = new {
                    seen = fr.seq;
                    let (width, height, bgra) = half(fr.width, fr.height, &fr.bgra);
                    q.push_back(Arc::new(Shot {
                        at: t,
                        width,
                        height,
                        bgra,
                    }));
                }
                // the frame that was on screen when the last seconds began stays
                while q.get(1).is_some_and(|x| t.duration_since(x.at) > RING) {
                    q.pop_front();
                }
                drop(q);
                std::thread::sleep(period.saturating_sub(t.elapsed()));
            }
        });
        Ok(Self {
            frames,
            stop,
            thread: Some(thread),
            orientation: cmd::current_orientation(dev),
        })
    }

    /// The last seconds as an MP4.
    pub fn save(&self, out: &Path) -> Result<()> {
        let end = Instant::now();
        let mut shots: Vec<Arc<Shot>> = self.frames.lock().unwrap().iter().cloned().collect();
        let Some(last) = shots.last().cloned() else {
            bail!("no frames recorded yet");
        };
        let (w, h) = (last.width, last.height);
        shots.retain(|s| (s.width, s.height) == (w, h));
        let oldest = shots[0].at;
        let start = end.checked_sub(RING).map_or(oldest, |t| t.max(oldest));
        let step = |t: Instant| {
            let secs = t.saturating_duration_since(start).as_secs_f64();
            (secs * RING_FPS as f64).round() as u64
        };
        let mut mp4 = Mp4::start(out, w, h, RING_FPS, &self.orientation)?;
        let mut next = 0;
        for s in &shots {
            let at = step(s.at).max(next);
            mp4.frame(at, &s.bgra);
            next = at + 1;
        }
        // the last one again, up to now
        mp4.frame(step(end).max(next), &last.bgra);
        mp4.finish()
    }
}

impl Drop for FrameRing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A file or directory name made of a test's name.
pub fn slug(s: &str) -> String {
    let mut o: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    o.truncate(120);
    o
}

/// The phone's state in a few lines: whether it runs, its model and screen, orientation, and its running apps.
pub fn device_state(dev: &Device) -> String {
    let mut out = format!("phone: {}\n", dev.dir.display());
    let state = match phone::health(dev) {
        phone::Health::Running => match phone::springboard_answers(dev) {
            Some(false) if phone::starting(dev) => "starting",
            Some(false) => "hung (SpringBoard does not answer)",
            _ => "running",
        },
        phone::Health::Starting => "starting",
        phone::Health::Stopped => "stopped",
        phone::Health::Crashed => "crashed (Darling's server exited)",
    };
    out.push_str(&format!("state: {state}\n"));
    if let Ok(env) = phone::sim_env(dev) {
        for k in [
            "SIMULATOR_DEVICE_NAME",
            "SIMULATOR_MODEL_IDENTIFIER",
            "SIMULATOR_RUNTIME_VERSION",
            "SIMULATOR_MAINSCREEN_WIDTH",
            "SIMULATOR_MAINSCREEN_HEIGHT",
            "SIMULATOR_MAINSCREEN_SCALE",
        ] {
            if let Some(v) = env.get(k) {
                out.push_str(&format!(
                    "{}: {v}\n",
                    k.trim_start_matches("SIMULATOR_").to_lowercase()
                ));
            }
        }
    }
    out.push_str(&format!("orientation: {}\n", cmd::current_orientation(dev)));
    if state == "running" {
        match phone::x86sim_ok(dev, &["app-state"]) {
            Ok(s) => out.push_str(&format!(
                "\n== running apps (x86sim app-state)\n{}\n",
                s.trim_end()
            )),
            Err(e) => out.push_str(&format!("\napp-state: {e:#}\n")),
        }
    }
    out
}

/// What one capture wrote, relative to the artifacts directory.
#[derive(Clone, Debug, Default)]
pub struct Captured {
    pub dir: String,
    pub files: Vec<String>,
    pub phone: String,
    pub attempt: u32,
    pub failed: bool,
}

/// Writes the screen and the phone's state into `dir`: screenshot.png, snapshot.txt, device.txt, logs.txt (with a
/// bundle id) and video.mp4 (from `ring`). What cannot be had goes into errors.txt; the capture itself goes on.
pub fn capture(
    dev: &Device,
    dir: &Path,
    bundle: Option<&str>,
    ring: Option<&FrameRing>,
) -> Vec<String> {
    let _ = std::fs::create_dir_all(dir);
    let mut files = Vec::new();
    let mut errors = Vec::new();
    let mut put = |name: &str, r: Result<Vec<u8>>| match r {
        Ok(b) => match std::fs::write(dir.join(name), b) {
            Ok(()) => files.push(name.to_string()),
            Err(e) => errors.push(format!("{name}: {e}")),
        },
        Err(e) => errors.push(format!("{name}: {e:#}")),
    };
    // the screen first: it changes as the run goes on
    put("screenshot.png", cmd::screenshot_png(dev));
    if let Some(r) = ring {
        let p = dir.join("video.mp4");
        put("video.mp4", r.save(&p).and_then(|_| Ok(std::fs::read(&p)?)));
    }
    put(
        "snapshot.txt",
        cmd::snapshot(dev, false, false, false).map(String::into_bytes),
    );
    if let Some(b) = bundle {
        put(
            "logs.txt",
            cmd::logs(dev, b, 300, None).map(String::into_bytes),
        );
    }
    put("device.txt", Ok(device_state(dev).into_bytes()));
    if !errors.is_empty() {
        let _ = std::fs::write(dir.join("errors.txt"), errors.join("\n") + "\n");
        files.push("errors.txt".into());
    }
    files
}

/// Captures failures (or every test) as `agent-sim test --artifacts` runs.
pub struct Collector {
    pub root: PathBuf,
    all: bool,
    video: bool,
    bundle: Option<String>,
    rings: Mutex<HashMap<String, FrameRing>>,
    pub captured: Mutex<BTreeMap<String, Vec<Captured>>>,
}

impl Collector {
    pub fn new(root: &Path, all: bool, video: bool, bundle: Option<String>) -> Result<Self> {
        std::fs::create_dir_all(root.join("tests"))
            .with_context(|| format!("creating {}", root.display()))?;
        Ok(Self {
            root: root.to_path_buf(),
            all,
            video,
            bundle,
            rings: Mutex::default(),
            captured: Mutex::default(),
        })
    }

    /// Adds what x86Sim attached to each failed or flaky test (a UI test's screen recording) and writes the
    /// reports: junit.xml, results.json, summary.md and index.html.
    pub fn finish(&self, report: &Report) -> Result<()> {
        for c in report
            .cases
            .iter()
            .filter(|c| matches!(c.status, Status::Failed | Status::Flaky))
        {
            let dir = format!("tests/{}/x86sim", slug(&c.key()));
            for (i, a) in c.attachments.iter().enumerate() {
                if !a.is_file() {
                    continue;
                }
                let name = format!(
                    "{i}-{}",
                    slug(&a.file_name().unwrap_or_default().to_string_lossy())
                );
                let _ = std::fs::create_dir_all(self.root.join(&dir));
                if std::fs::copy(a, self.root.join(&dir).join(&name)).is_ok() {
                    let mut cap = self.captured.lock().unwrap();
                    let list = cap.entry(c.key()).or_default();
                    match list.iter_mut().find(|x| x.dir == dir) {
                        Some(x) => x.files.push(name),
                        None => list.push(Captured {
                            dir: dir.clone(),
                            files: vec![name],
                            phone: c.phone.clone(),
                            attempt: c.attempts,
                            failed: true,
                        }),
                    }
                }
            }
        }
        std::fs::write(self.root.join("junit.xml"), report.junit())?;
        std::fs::write(
            self.root.join("results.json"),
            serde_json::to_string_pretty(report)?,
        )?;
        let cap = self.captured.lock().unwrap();
        std::fs::write(self.root.join("summary.md"), markdown(report, &cap))?;
        std::fs::write(self.root.join("index.html"), html(report, &cap))?;
        Ok(())
    }
}

impl Watcher for Collector {
    fn shard_started(&self, _shard: usize, phone: &str) {
        if !self.video {
            return;
        }
        match Device::find(phone).and_then(|d| FrameRing::start(&d)) {
            Ok(r) => {
                self.rings.lock().unwrap().insert(phone.to_string(), r);
            }
            Err(e) => eprintln!("agent-sim test: {phone}: no failure video: {e:#}"),
        }
    }

    fn test_finished(&self, phone: &str, key: &str, failed: bool, attempt: u32) {
        if !failed && !self.all {
            return;
        }
        let Ok(dev) = Device::find(phone) else {
            return;
        };
        // one folder per capture: a test can fail on two phones (one that died, then its replacement) and again
        // when run again
        let n = self.captured.lock().unwrap().get(key).map_or(0, Vec::len) + 1;
        let rel = format!("tests/{}/{n}-{}", slug(key), slug(phone));
        let rings = self.rings.lock().unwrap();
        let files = capture(
            &dev,
            &self.root.join(&rel),
            self.bundle.as_deref(),
            rings.get(phone),
        );
        drop(rings);
        self.captured
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .push(Captured {
                dir: rel,
                files,
                phone: phone.to_string(),
                attempt,
                failed,
            });
    }

    fn shard_finished(&self, _shard: usize, phone: &str) {
        self.rings.lock().unwrap().remove(phone);
    }
}

/// The captures that belong to a test. Swift Testing's lines name the function alone, so a capture keyed by the
/// bare name matches `Suite.name` too.
fn captures_of<'a>(cap: &'a BTreeMap<String, Vec<Captured>>, c: &Case) -> Vec<&'a Captured> {
    let key = c.key();
    cap.iter()
        .filter(|(k, _)| **k == key || key.ends_with(&format!(".{k}")))
        .flat_map(|(_, v)| v.iter())
        .collect()
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Passed => "passed",
        Status::Failed => "failed",
        Status::Skipped => "skipped",
        Status::ExpectedFailure => "expected failure",
        Status::Flaky => "flaky",
    }
}

/// The run as Markdown (for $GITHUB_STEP_SUMMARY or a PR comment): totals, shards, failed and flaky tests with their
/// messages and artifacts.
pub fn markdown(r: &Report, cap: &BTreeMap<String, Vec<Captured>>) -> String {
    let c = r.counts();
    let mut o = format!(
        "## agent-sim test: {}\n\n{} tests: {} passed, {} failed, {} flaky, {} skipped, in {:.1} s on {} phone{}.\n\n",
        match r.exit_code() {
            0 => "passed",
            1 => "failed",
            _ => "nothing ran",
        },
        c.total,
        c.passed,
        c.failed,
        c.flaky,
        c.skipped,
        r.seconds,
        r.shards.len(),
        if r.shards.len() == 1 { "" } else { "s" }
    );
    o.push_str(
        "| Shard | Phone | Tests | Failed | Flaky | Time | Note |\n|---|---|---|---|---|---|---|\n",
    );
    for s in &r.shards {
        let sc = r.shard_counts(s.index);
        let note = s.note();
        o.push_str(&format!(
            "| {} | {} | {} | {} | {} | {:.1} s | {} |\n",
            s.index,
            s.phone,
            sc.total,
            sc.failed,
            sc.flaky,
            s.seconds,
            note.replace('|', "\\|")
        ));
    }
    for (title, want) in [("Failed", Status::Failed), ("Flaky", Status::Flaky)] {
        let list: Vec<&Case> = r.cases.iter().filter(|x| x.status == want).collect();
        if list.is_empty() {
            continue;
        }
        o.push_str(&format!("\n### {title}\n\n"));
        for x in list {
            o.push_str(&format!(
                "- **{}** `{}/{}` on {} ({} attempt{})\n",
                x.key(),
                x.target,
                x.class,
                x.phone,
                x.attempts,
                if x.attempts == 1 { "" } else { "s" }
            ));
            let fs = if want == Status::Flaky {
                &x.flaky_failures
            } else {
                &x.failures
            };
            for f in fs.iter().take(3) {
                o.push_str(&format!("  - `{}`\n", f.located().replace('`', "'")));
            }
            for k in captures_of(cap, x) {
                o.push_str(&format!(
                    "  - artifacts: {}\n",
                    k.files
                        .iter()
                        .map(|f| format!("{}/{f}", k.dir))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    o
}

/// The run as one HTML page next to its artifacts: open index.html from the uploaded folder.
pub fn html(r: &Report, cap: &BTreeMap<String, Vec<Captured>>) -> String {
    let c = r.counts();
    let mut o = String::from(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
         <title>agent-sim test</title><style>\
         body{font:14px/1.45 system-ui,sans-serif;margin:24px;max-width:1100px;color:#1a1a1a;background:#fff}\
         table{border-collapse:collapse}td,th{border-bottom:1px solid #ddd;padding:4px 10px;text-align:left}\
         .failed{color:#b3261e}.flaky{color:#8a5a00}.passed{color:#1e7b34}pre{background:#f4f4f4;padding:8px;\
         overflow:auto;white-space:pre-wrap}.shots{display:flex;gap:12px;flex-wrap:wrap;align-items:flex-start}\
         img,video{max-width:260px;border:1px solid #ccc}section{margin:18px 0;padding-top:8px;border-top:1px solid #eee}\
         </style>",
    );
    let verdict = match r.exit_code() {
        0 => "passed",
        1 => "failed",
        _ => "nothing ran",
    };
    o.push_str(&format!(
        "<h1>agent-sim test: <span class=\"{}\">{verdict}</span></h1><p>{} tests: {} passed, {} failed, {} flaky, {} skipped, in {:.1} s on {} phone{}. <a href=\"junit.xml\">junit.xml</a> · <a href=\"results.json\">results.json</a></p>",
        if verdict == "passed" { "passed" } else { "failed" },
        c.total,
        c.passed,
        c.failed,
        c.flaky,
        c.skipped,
        r.seconds,
        r.shards.len(),
        if r.shards.len() == 1 { "" } else { "s" }
    ));
    o.push_str("<table><tr><th>Shard</th><th>Phone</th><th>Tests</th><th>Failed</th><th>Flaky</th><th>Time</th><th></th></tr>");
    for s in &r.shards {
        let sc = r.shard_counts(s.index);
        let note = match &s.error {
            Some(_) => format!("<span class=failed>{}</span>", xml(&s.note())),
            None => xml(&s.note()),
        };
        o.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{:.1} s</td><td>{note}</td></tr>",
            s.index,
            xml(&s.phone),
            sc.total,
            sc.failed,
            sc.flaky,
            s.seconds
        ));
    }
    o.push_str("</table>");
    let mut order: Vec<&Case> = r.cases.iter().collect();
    order.sort_by_key(|x| match x.status {
        Status::Failed => 0,
        Status::Flaky => 1,
        _ => 2,
    });
    for x in order {
        let caps = captures_of(cap, x);
        if !matches!(x.status, Status::Failed | Status::Flaky) && caps.is_empty() {
            continue;
        }
        let cls = match x.status {
            Status::Failed => "failed",
            Status::Flaky => "flaky",
            _ => "passed",
        };
        o.push_str(&format!(
            "<section><h2 class={cls}>{} <small>({}, {}/{}, {}, {} attempt{})</small></h2>",
            xml(&x.key()),
            status_word(x.status),
            xml(&x.target),
            xml(&x.class),
            xml(&x.phone),
            x.attempts,
            if x.attempts == 1 { "" } else { "s" }
        ));
        let fs: Vec<String> = x
            .flaky_failures
            .iter()
            .chain(&x.failures)
            .map(|f| xml(&f.located()))
            .collect();
        if !fs.is_empty() {
            o.push_str(&format!("<pre>{}</pre>", fs.join("\n")));
        }
        for k in caps {
            o.push_str(&format!(
                "<p>{} on {}{}</p><div class=shots>",
                if k.failed {
                    "At the failure"
                } else {
                    "At the end"
                },
                xml(&k.phone),
                if k.attempt > 1 {
                    format!(", attempt {}", k.attempt)
                } else {
                    String::new()
                }
            ));
            for f in &k.files {
                let p = xml(&format!("{}/{f}", k.dir));
                if f.ends_with(".png") {
                    o.push_str(&format!(
                        "<a href=\"{p}\"><img src=\"{p}\" alt=\"{p}\"></a>"
                    ));
                } else if f.ends_with(".mp4") {
                    o.push_str(&format!("<video src=\"{p}\" controls muted></video>"));
                }
            }
            o.push_str("</div><p>");
            for f in &k.files {
                let p = xml(&format!("{}/{f}", k.dir));
                o.push_str(&format!("<a href=\"{p}\">{}</a> ", xml(f)));
            }
            o.push_str("</p>");
        }
        o.push_str("</section>");
    }
    o
}

/// `agent-sim artifacts collect DIR`: the phone's screen, UI snapshot, state and (with a bundle id) an app's logs
/// now, and with `video_secs` a recording of the next seconds, plus an index.html and summary.md listing them.
pub fn collect(dev: &Device, dir: &Path, bundle: Option<&str>, video_secs: f64) -> Result<String> {
    if !phone::is_running(dev) {
        return Err(phone::not_running(dev));
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut files = capture(dev, dir, bundle, None);
    if video_secs > 0.0 {
        match cmd::record(dev, &dir.join("video.mp4"), video_secs, 15) {
            Ok(_) => files.push("video.mp4".into()),
            Err(e) => {
                let _ = std::fs::write(dir.join("video-error.txt"), format!("{e:#}\n"));
                files.push("video-error.txt".into());
            }
        }
    }
    let name = dev.dir.file_name().unwrap_or_default().to_string_lossy();
    let mut md = format!("## agent-sim artifacts: {name}\n\n");
    let mut page = format!(
        "<!doctype html><meta charset=utf-8><title>agent-sim artifacts</title><style>body{{font:14px system-ui,sans-serif;margin:24px}}img,video{{max-width:300px;border:1px solid #ccc;margin-right:12px}}</style><h1>{}</h1><p>",
        xml(&name)
    );
    for f in &files {
        md.push_str(&format!("- [{f}]({f})\n"));
        if f.ends_with(".png") {
            page.push_str(&format!("<img src=\"{0}\" alt=\"{0}\">", xml(f)));
        } else if f.ends_with(".mp4") {
            page.push_str(&format!(
                "<video src=\"{}\" controls muted></video>",
                xml(f)
            ));
        }
    }
    page.push_str("</p><ul>");
    for f in &files {
        page.push_str(&format!("<li><a href=\"{0}\">{0}</a></li>", xml(f)));
    }
    page.push_str("</ul>");
    if let Ok(s) = std::fs::read_to_string(dir.join("device.txt")) {
        page.push_str(&format!("<pre>{}</pre>", xml(&s)));
    }
    std::fs::write(dir.join("summary.md"), md)?;
    std::fs::write(dir.join("index.html"), page)?;
    Ok(format!(
        "{}: {}, index.html, summary.md",
        dir.display(),
        files.join(", ")
    ))
}

/// The bundle id in an app's Info.plist (to read the logs of the app a UI test drives).
pub fn bundle_id_of(app: &Path) -> Option<String> {
    let v = plist::Value::from_file(app.join("Info.plist")).ok()?;
    v.as_dictionary()?
        .get("CFBundleIdentifier")?
        .as_string()
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shard::{Failure, ShardReport};

    fn case(name: &str, status: Status) -> Case {
        Case {
            target: "AppUITests".into(),
            class: "AppUITests.LoginTests".into(),
            name: name.into(),
            status,
            duration: 1.0,
            failures: if status == Status::Failed {
                vec![Failure {
                    file: Some("Login.swift".into()),
                    line: Some(serde_json::json!(12)),
                    message: "XCTAssertTrue failed <here>".into(),
                }]
            } else {
                vec![]
            },
            flaky_failures: vec![],
            attempts: 1,
            shard: 1,
            phone: "pool1".into(),
            attachments: vec![],
        }
    }

    fn report() -> Report {
        Report {
            shards: vec![ShardReport {
                index: 1,
                phone: "pool1".into(),
                replaced: Some("pool2".into()),
                selectors: vec!["AppUITests/LoginTests".into()],
                seconds: 3.0,
                error: None,
                exit: 1,
            }],
            cases: vec![
                case("testOK", Status::Passed),
                case("testSignIn", Status::Failed),
            ],
            seconds: 3.5,
        }
    }

    #[test]
    fn half_keeps_every_other_pixel() {
        let (w, h) = (600, 2);
        let px: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % 256) as u8, 0, 0, 255])
            .collect();
        let (hw, hh, out) = half(w, h, &px);
        assert_eq!((hw, hh), (300, 1));
        assert_eq!(out.len(), 300 * 4);
        assert_eq!(out[4], 2);
        // small screens are kept whole
        assert_eq!(half(402, 2, &vec![0; 402 * 2 * 4]).0, 402);
    }

    #[test]
    fn slugs_are_safe_names() {
        assert_eq!(
            slug("LoginTests.test sign/in()"),
            "LoginTests.test_sign_in__"
        );
    }

    #[test]
    fn reports_name_failures_and_link_artifacts() {
        let r = report();
        let mut cap = BTreeMap::new();
        cap.insert(
            "LoginTests.testSignIn".to_string(),
            vec![Captured {
                dir: "tests/LoginTests.testSignIn/1-pool1".into(),
                files: vec![
                    "screenshot.png".into(),
                    "video.mp4".into(),
                    "snapshot.txt".into(),
                ],
                phone: "pool1".into(),
                attempt: 1,
                failed: true,
            }],
        );
        let md = markdown(&r, &cap);
        assert!(md.contains("## agent-sim test: failed"));
        assert!(md.contains("| 1 | pool1 | 2 | 1 | 0 | 3.0 s | pool2 died; run again on pool1 |"));
        assert!(md.contains("- **LoginTests.testSignIn**"));
        assert!(md.contains("`Login.swift:12: XCTAssertTrue failed <here>`"));
        assert!(md.contains("tests/LoginTests.testSignIn/1-pool1/video.mp4"));
        let page = html(&r, &cap);
        assert!(page.contains("<img src=\"tests/LoginTests.testSignIn/1-pool1/screenshot.png\""));
        assert!(page.contains("<video src=\"tests/LoginTests.testSignIn/1-pool1/video.mp4\""));
        assert!(page.contains("XCTAssertTrue failed &lt;here&gt;"));
        // a passed test with nothing captured is left out
        assert!(!page.contains("LoginTests.testOK"));
    }

    #[test]
    fn swift_testing_captures_match_by_function_name() {
        let mut c = case("parsesDates()", Status::Failed);
        c.class = "Mod.ParserTests".into();
        let mut cap = BTreeMap::new();
        cap.insert("parsesDates".to_string(), vec![Captured::default()]);
        assert_eq!(captures_of(&cap, &c).len(), 1);
    }
}
