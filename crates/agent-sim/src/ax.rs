//! `agent-sim snapshot`: the screen as accessibility elements, with references (`@e3`) that `tap` accepts.
//!
//! hooks/ax.c in each phone process writes its visible elements as JSON when it gets SIGUSR2: SpringBoard (the home
//! screen, system alerts, the status bar, and front.json: the app in front) and that app.

use crate::device::Device;
use crate::hook::Answers;
use crate::phone;
use crate::refs;
use crate::ring::Ring;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Element {
    #[serde(rename = "ref", default)]
    pub reference: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// x, y, width, height in screen points
    pub frame: [f64; 4],
    /// where a tap activates it, when that is not its middle (a row's switch, Apple's activation point)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f64; 2]>,
    /// the process the element belongs to (the app's executable, or SpringBoard)
    pub owner: String,
}

impl Element {
    pub fn center(&self) -> (f64, f64) {
        (
            self.frame[0] + self.frame[2] / 2.0,
            self.frame[1] + self.frame[3] / 2.0,
        )
    }

    /// Where to tap it: its activation point, else its middle.
    pub fn tap_point(&self) -> (f64, f64) {
        self.point.map_or_else(|| self.center(), |[x, y]| (x, y))
    }

    /// Whether it is a web page's, which WebKit draws in a process of its own.
    pub fn is_web(&self) -> bool {
        self.owner == WEB_CONTENT_OWNER
    }
}

/// Where a tap toggles a row that holds a switch: the one switch inside its frame (not the element itself), else
/// the activation point the app gave.
fn activation(frame: [f64; 4], point: Option<[f64; 2]>, switches: &[[f64; 4]]) -> Option<[f64; 2]> {
    let inside = |s: &[f64; 4]| {
        let (cx, cy) = (s[0] + s[2] / 2.0, s[1] + s[3] / 2.0);
        cx > frame[0] && cx < frame[0] + frame[2] && cy > frame[1] && cy < frame[1] + frame[3]
    };
    let same = |s: &[f64; 4]| (0..4).all(|i| (s[i] - frame[i]).abs() < 2.0);
    let mut hits = switches.iter().filter(|s| inside(s) && !same(s));
    match (hits.next(), hits.next()) {
        (Some(s), None) => Some([s[0] + s[2] / 2.0, s[1] + s[3] / 2.0]),
        _ => point,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    /// the app in front (bundle id), or None on the home screen / lock screen / notification center / app switcher
    pub app: Option<String>,
    /// the device is on the Lock Screen (Cover Sheet UI locked): no app is in front
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Notification Center (Cover Sheet pulled down while unlocked) covers the screen
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notification_center: bool,
    /// the iOS App Switcher is open over the home screen or foreground app
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub switcher: bool,
    /// hosted modal UI presented over the app (for example ExtensionKit PhotosPicker or Share Sheet), when active
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<String>,
    /// the hosted modal did not answer (still starting, or busy)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub modal_not_answering: bool,
    /// the app in front did not answer (still starting, or busy): only SpringBoard's elements are listed
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app_not_answering: bool,
    /// effective UI orientation of the elements in this snapshot (portrait, landscapeLeft, landscapeRight, portraitUpsideDown)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<String>,
    pub elements: Vec<Element>,
    /// whom it was read from (None when one of them does not count, or did not answer)
    #[serde(skip)]
    pub seen: Option<Seen>,
    /// when references began at e1 again (Unix ms): between two snapshots with the same one, each reference is the same
    /// element's
    #[serde(skip)]
    pub numbering: u64,
}

/// The state of a text field that has the cursor.
const FOCUSED: &str = "focused";

impl Snapshot {
    /// Whether the text field with this reference has the cursor, if any has. One that made way for another when it was
    /// tapped, as the search field of a list does, has it when any field does.
    pub fn has_focus(&self, field: &str) -> Option<bool> {
        let focused = |e: &&Element| e.states.iter().any(|s| s == FOCUSED);
        let with = self.elements.iter().find(focused)?;
        let there = self.elements.iter().any(|e| e.reference == field);
        Some(!there || with.reference == field)
    }

    /// Whether the apps it was read from have done nothing since.
    pub fn holds(&self, answers: &Answers) -> bool {
        self.seen.as_ref().is_some_and(|s| {
            let same = |&(pid, n): &(u32, u32)| answers.count(pid) == Some(n);
            s.screen().iter().all(same)
        })
    }
}

/// How a snapshot is taken.
#[derive(Clone, Copy, Default)]
pub struct Options {
    /// Lists elements that other views cover, too.
    pub no_occlusion: bool,
    /// Gives references from e1 on, whatever the elements were called before. Without it, those that were listed keep
    /// theirs (see refs.rs).
    pub renumber: bool,
}

/// The last snapshot, as the phone's state directory keeps it for the next command: `@eN` refers to it.
#[derive(Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    snapshot: Snapshot,
    #[serde(default)]
    numbering: u64,
    /// the reference a new element gets
    #[serde(default)]
    next: u32,
    #[serde(default)]
    seen: Option<Seen>,
    #[serde(default)]
    no_occlusion: bool,
}

impl Saved {
    fn read(dev: &Device, name: &str) -> Result<Self> {
        let text = std::fs::read(phone::state_dir(dev)?.join(name))?;
        let mut s: Self = serde_json::from_slice(&text)?;
        s.snapshot.numbering = s.numbering;
        s.snapshot.seen = s.seen.clone();
        Ok(s)
    }

    fn write(&self, dev: &Device, name: &str) -> Result<()> {
        // renamed into place: another command may be reading it
        let path = phone::state_dir(dev)?.join(name);
        let new = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&new, serde_json::to_vec(self)?)?;
        Ok(std::fs::rename(new, path)?)
    }
}

/// The processes a snapshot was read from, by their Darling pids, each with the count its answer holds up to (see
/// `Answers::count`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Seen {
    springboard: (u32, u32),
    /// the app in front, what it hosts and its web pages
    apps: Vec<(u32, u32)>,
}

impl Seen {
    /// Those whose elements are the screen's. SpringBoard always does something (a clock of its own): that counts only
    /// where there is nobody else.
    fn screen(&self) -> &[(u32, u32)] {
        if self.apps.is_empty() {
            std::slice::from_ref(&self.springboard)
        } else {
            &self.apps
        }
    }
}

#[derive(Deserialize, Clone)]
struct HostedScene {
    pid: u32,
    #[serde(default)]
    #[allow(dead_code)]
    bundle: String,
    frame: [f64; 4],
}

#[derive(Deserialize)]
struct RawDump {
    process: String,
    /// what `Answers::count` was for the process as it answered (0 from an older hook)
    #[serde(default)]
    count: u32,
    windows: Vec<RawWindow>,
    /// the app's web views on screen: x, y, width, height (screen points)
    #[serde(default)]
    webviews: Vec<[f64; 4]>,
    /// guest PIDs of the WebContent processes backing the app's visible WKWebViews
    #[serde(default)]
    webview_pids: Vec<u32>,
    /// where the pages of `webviews` lie, one for each (none from an older hook)
    #[serde(default)]
    pages: Vec<Page>,
    /// remote scenes hosted inside the app's visible UI (for example UIActivityViewController / SharingUIService)
    #[serde(default)]
    hosted_scenes: Vec<HostedScene>,
    /// interface orientation reported by the process's UIWindowScene
    #[serde(default)]
    orientation: Option<String>,
    /// the screen as the process sees it: width, height (points), scale, nativeScale
    #[serde(default)]
    screen: Option<[f64; 4]>,
}
/// A web page as its app draws it: the process that lays it out and what WebKit calls it (empty while it is being made),
/// where its first point lies on the screen, how large one of its points is drawn, and how large it is in them.
#[derive(Deserialize, PartialEq)]
struct Page {
    pid: u32,
    name: String,
    origin: [f64; 2],
    scale: [f64; 2],
    size: [f64; 2],
}
#[derive(Deserialize, Clone)]
struct RawWindow {
    class: String,
    level: f64,
    /// a web page read in its own points: which of the web views the request named it is in
    #[serde(default)]
    view: Option<usize>,
    elements: Vec<RawElement>,
    /// the switches drawn in the window (screen frames)
    #[serde(default)]
    switches: Vec<[f64; 4]>,
}
#[derive(Deserialize, Clone)]
struct RawElement {
    label: Option<String>,
    value: Option<String>,
    hint: Option<String>,
    id: Option<String>,
    traits: Vec<String>,
    frame: [f64; 4],
    #[serde(default)]
    point: Option<[f64; 2]>,
}
#[derive(Deserialize)]
struct Front {
    bundle: Option<String>,
    pid: u32,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    hosted_pid: u32,
    #[serde(default)]
    hosted_scene: Option<String>,
}

fn role(traits: &[String]) -> &'static str {
    let has = |t: &str| traits.iter().any(|x| x == t);
    if has("text-field") || has("search-field") {
        "textfield"
    } else if has("keyboard-key") {
        "key"
    } else if has("link") {
        "link"
    } else if has("button") {
        "button"
    } else if has("adjustable") {
        "adjustable"
    } else if has("header") {
        "heading"
    } else if has("image") {
        "image"
    } else if has("static-text") {
        "text"
    } else {
        "element"
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn env_no_occlusion() -> bool {
    std::env::var("AGENT_SIM_NO_OCCLUSION")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

const SPRINGBOARD: &str = "ax-springboard.json";
/// Files in the phone's state directory (`Saved`).
const SNAPSHOT: &str = "snapshot.json";
const SHOWN: &str = "shown.json";
const WEB_CONTENT: &str = "com.apple.WebKit.WebContent";
/// How long an answer is waited for at most from a process that is still at work on something else.
const AT_WORK: Duration = Duration::from_secs(10);

/// The phone's processes a snapshot asks for their elements, and their answers.
struct Readers<'a> {
    dev: &'a Device,
    answers: &'a Answers,
    no_occlusion: bool,
    /// (Linux pid, Darling pid) of the processes seen so far
    known: Vec<(u32, u32)>,
    asked: HashSet<u32>,
    /// the count each answer holds up to
    seen: Vec<(u32, u32)>,
}

impl Readers<'_> {
    fn linux_pid(&mut self, inner: u32) -> Result<Option<u32>> {
        if !self.known.iter().any(|p| p.1 == inner) {
            let found = phone::process_ids(self.dev, |i, _| i == inner)?;
            self.known.extend(found);
        }
        Ok(self.known.iter().find(|p| p.1 == inner).map(|p| p.0))
    }

    /// Asks a process (Darling pid) for its elements and does not wait: several can answer at the same time. `what`
    /// is what the request says beside its time. False when there is no such process any more.
    fn ask_for(&mut self, inner: u32, what: &str) -> Result<bool> {
        let Some(linux) = self.linux_pid(inner)? else {
            return Ok(false);
        };
        let dir = self.answers.dir();
        let _ = std::fs::remove_file(dir.join(format!("ax-{inner}.json")));
        let _ = std::fs::write(
            dir.join(format!("req-{inner}")),
            // the time lets the hook report how long the request waited
            format!("{}{what}", unix_ms()),
        );
        phone::ask_hook(dir, linux, inner)?;
        self.asked.insert(inner);
        Ok(true)
    }

    /// The same, unless it was asked already.
    fn ask(&mut self, inner: u32) -> Result<bool> {
        if self.asked.contains(&inner) {
            return Ok(true);
        }
        let what = if self.no_occlusion {
            " no-occlusion"
        } else {
            ""
        };
        self.ask_for(inner, what)
    }

    fn answer(&mut self, inner: u32, name: &str, mut timeout: Duration) -> Result<RawDump> {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let linux = self.known.iter().find(|p| p.1 == inner).map(|p| p.0);
        let text = loop {
            let left = timeout.saturating_sub(start.elapsed());
            match self.answers.read(name, left.min(second)) {
                Err(_) if left > second => {
                    // not read yet: the process is busy, or the signal did not reach it
                    let dir = self.answers.dir();
                    if let Some(linux) = linux
                        && dir.join(format!("req-{inner}")).exists()
                    {
                        let _ = phone::ask_hook(dir, linux, inner);
                    }
                }
                // it is at work on something long, and answers when that is done
                Err(_)
                    if start.elapsed() < AT_WORK
                        && linux.is_some_and(|l| self.answers.works(inner, l, second / 4)) =>
                {
                    timeout = start.elapsed() + second;
                }
                text => break text?,
            }
        };
        let d: RawDump = serde_json::from_str(&text).with_context(|| format!("reading {name}"))?;
        self.seen.retain(|p| p.0 != inner);
        self.seen.push((inner, d.count));
        Ok(d)
    }

    /// The elements of the process, asking it first unless it was asked already; None when it is gone.
    fn read(&mut self, inner: u32, timeout: Duration) -> Result<Option<RawDump>> {
        if !self.ask(inner)? {
            return Ok(None);
        }
        self.answer(inner, &format!("ax-{inner}.json"), timeout)
            .map(Some)
    }

    /// The same with the web pages it shows, which WebKit lays out in processes of their own, before its windows and in
    /// its points.
    fn read_with_pages(&mut self, inner: u32, timeout: Duration) -> Result<Option<RawDump>> {
        let Some(mut app) = self.read(inner, timeout)? else {
            return Ok(None);
        };
        let mut pages = Vec::new();
        for again in 0..3 {
            if app.webviews.is_empty() {
                break;
            }
            pages = web_windows(self, &app);
            if app.count == 0 || again == 2 || self.answers.count(inner) == Some(app.count) {
                break;
            }
            // It did something meanwhile. A page that loads, scrolls or zooms lies elsewhere by now, and is read again.
            self.asked.remove(&inner);
            let Ok(Some(now)) = self.read(inner, timeout) else {
                break;
            };
            let still = now.webviews == app.webviews && now.pages == app.pages;
            app = now;
            if still {
                break;
            }
        }
        pages.append(&mut app.windows);
        app.windows = pages;
        Ok(Some(app))
    }
}

/// What a WebContent process is asked for: of each of its pages in `app`'s web views, the size and the part that shows, in
/// the page's points, where the page lies on the screen, and its name, which tells it from the process's other pages (the
/// size does when it has none yet).
fn views_asked(app: &RawDump, pid: u32) -> (String, Vec<usize>) {
    let (mut what, mut views) = (String::new(), Vec::new());
    for (i, (p, v)) in app.pages.iter().zip(&app.webviews).enumerate() {
        if p.pid != pid || p.scale[0] <= 0.0 || p.scale[1] <= 0.0 {
            continue;
        }
        views.push(i);
        what.push_str(&format!(
            " view={:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{:.2},{:.2},{:.6},{:.6},{}",
            p.size[0],
            p.size[1],
            (v[0] - p.origin[0]) / p.scale[0],
            (v[1] - p.origin[1]) / p.scale[1],
            v[2] / p.scale[0],
            v[3] / p.scale[1],
            p.origin[0],
            p.origin[1],
            p.scale[0],
            p.scale[1],
            p.name,
        ));
    }
    (what, views)
}

/// From a page's points to the points of the app that draws it.
fn place_page(w: &mut RawWindow, page: &Page) {
    let ([ox, oy], [kx, ky]) = (page.origin, page.scale);
    for e in &mut w.elements {
        let [x, y, width, height] = e.frame;
        e.frame = [ox + x * kx, oy + y * ky, width * kx, height * ky];
        if let Some(p) = &mut e.point {
            *p = [ox + p[0] * kx, oy + p[1] * ky];
        }
    }
}

/// The class of a window that is a web page (as the hook in WebKit's process names it).
const WEB_PAGE: &str = "WebPage";

/// The web pages `app` shows, one window each, in its points.
fn web_windows(readers: &mut Readers, app: &RawDump) -> Vec<RawWindow> {
    let mut procs: Vec<u32> = app.webview_pids.clone();
    if procs.is_empty() {
        // an older hook, or a web view that has no process yet
        let web = |_: u32, exe: &str| exe == WEB_CONTENT;
        let found = phone::process_ids(readers.dev, web).unwrap_or_default();
        procs = found.iter().map(|p| p.1).collect();
        readers.known.extend(found);
    }
    let mut last = read_web(readers, app, &mut procs, Duration::from_secs(8));
    if app.count > 0 {
        return last;
    }
    // An older hook gives screen points, which move under the reading while a page loads or zooms, and does not say
    // whether they did: another reading, until two agree.
    for _ in 0..3 {
        if procs.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
        let next = read_web(readers, app, &mut procs, Duration::from_secs(3));
        let frames = |v: &[RawWindow]| -> Vec<[i64; 4]> {
            v.iter()
                .flat_map(|w| w.elements.iter())
                .map(|e| e.frame.map(|f| f.round() as i64))
                .collect()
        };
        let same = frames(&next) == frames(&last);
        if !next.is_empty() {
            last = next;
        }
        if same {
            break;
        }
    }
    last
}

/// One reading: asks each WebContent process and takes the answers that come within `budget`. Leaves in `procs` those
/// that have pages (worth asking again).
fn read_web(
    readers: &mut Readers,
    app: &RawDump,
    procs: &mut Vec<u32>,
    budget: Duration,
) -> Vec<RawWindow> {
    let start = Instant::now();
    let asked: Vec<(u32, Vec<usize>)> = procs
        .iter()
        .filter_map(|&pid| {
            let (what, views) = views_asked(app, pid);
            matches!(readers.ask_for(pid, &what), Ok(true)).then_some((pid, views))
        })
        .collect();
    procs.clear();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (pid, views) in asked {
        let left = budget.saturating_sub(start.elapsed());
        let Ok(d) = readers.answer(pid, &format!("ax-{pid}.json"), left) else {
            continue;
        };
        if d.windows.iter().any(|w| !w.elements.is_empty()) {
            procs.push(pid);
        }
        for mut w in d.windows {
            // the web view it is in; an older hook gives screen points and does not say
            let view = w.view.and_then(|v| views.get(v)).copied();
            if let Some(i) = view {
                place_page(&mut w, &app.pages[i]);
            }
            let shown = match view {
                Some(i) => &app.webviews[i..=i],
                None => &app.webviews[..],
            };
            w.elements.retain(|e| {
                let (cx, cy) = (e.frame[0] + e.frame[2] / 2.0, e.frame[1] + e.frame[3] / 2.0);
                let inside = shown
                    .iter()
                    .any(|v| cx >= v[0] && cx <= v[0] + v[2] && cy >= v[1] && cy <= v[1] + v[3]);
                inside
                    && seen.insert(format!(
                        "{:?}{:?}{:.0} {:.0}",
                        e.label, e.value, e.frame[0], e.frame[1]
                    ))
            });
            out.push(w);
        }
    }
    out
}

/// Whether the Linux process `pid` runs the executable `exe`.
fn runs(pid: u32, exe: &str) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| {
        let argv0 = c.split(|b| *b == 0).next().unwrap_or_default();
        argv0.rsplit(|b| *b == b'/').next() == Some(exe.as_bytes())
    })
}

/// The owner of a web page's elements.
const WEB_CONTENT_OWNER: &str = "WebContent";

/// The windows of an app and whose they are, in reading order: the web pages it shows, then its own, topmost first.
fn windows_of(app: &RawDump) -> Vec<(&str, &RawWindow)> {
    let page = |w: &RawWindow| w.class == WEB_PAGE;
    let owner = |w| {
        if page(w) {
            WEB_CONTENT_OWNER
        } else {
            app.process.as_str()
        }
    };
    let mut v: Vec<_> = app.windows.iter().map(|w| (owner(w), w)).collect();
    v.sort_by(|a, b| {
        page(b.1)
            .cmp(&page(a.1))
            .then(b.1.level.total_cmp(&a.1.level))
    });
    v
}

fn on_screen(frame: [f64; 4], bounds: (f64, f64)) -> bool {
    let (cx, cy) = (frame[0] + frame[2] / 2.0, frame[1] + frame[3] / 2.0);
    cx >= 0.0 && cy >= 0.0 && cx <= bounds.0 && cy <= bounds.1
}

/// Where the app `host` shows the remote scene of process `client` (a sheet such as Save to Files sits below the
/// top of the screen), from the app's `_UIScenePresentationView`s; None when the app does not answer or shows none.
fn host_scene_frame(readers: &mut Readers, host: u32, client: u32) -> Option<[f64; 4]> {
    if host == 0 {
        return None;
    }
    let d = readers.read(host, Duration::from_secs(3)).ok()??;
    d.hosted_scenes
        .iter()
        .find(|s| s.pid == client)
        .map(|s| s.frame)
}

/// Translates scene-local element frames (for example SharingUIService inside a popover) into screen points
/// using the host `_UIScenePresentationView`'s frame. Elements that already lie outside the scene's local
/// bounds are left untouched.
fn translate_scene_windows(windows: &mut [RawWindow], scene_frame: [f64; 4]) {
    let [sx, sy, sw, sh] = scene_frame;
    if sx.abs() <= 1.0 && sy.abs() <= 1.0 {
        return;
    }
    let already_screen_coords = windows.iter().flat_map(|w| w.elements.iter()).any(|e| {
        let (cx, cy) = (e.frame[0] + e.frame[2] / 2.0, e.frame[1] + e.frame[3] / 2.0);
        cx > sw + 2.0 || cy > sh + 2.0
    });
    if already_screen_coords {
        return;
    }
    for w in windows {
        for e in &mut w.elements {
            e.frame[0] += sx;
            e.frame[1] += sy;
            if let Some(p) = &mut e.point {
                p[0] += sx;
                p[1] += sy;
            }
        }
        for f in &mut w.switches {
            f[0] += sx;
            f[1] += sy;
        }
    }
}

/// From a process's points to the screen's: an app built for an older iOS sees an older phone's screen (393 x 852
/// points) that the phone zooms up to its own (402 x 874); None when it sees the phone's own.
fn zoom(seen: Option<[f64; 4]>, screen: phone::Screen) -> Option<(f64, f64)> {
    let [w, h, ..] = seen?;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    // the process reports its screen turned with its interface
    let (sw, sh) = if (w > h) == (screen.width > screen.height) {
        (screen.width, screen.height)
    } else {
        (screen.height, screen.width)
    };
    let (kx, ky) = (sw / w, sh / h);
    let near_one = |k: f64| (k - 1.0).abs() < 0.005;
    let sane = |k: f64| (0.5..=2.0).contains(&k);
    if (near_one(kx) && near_one(ky)) || !sane(kx) || !sane(ky) {
        return None;
    }
    Some((kx, ky))
}

/// How large the front app's own points, which its hook hit-tests in, are on the screen: an app built for an older iOS
/// lays out on an older phone's screen that the phone zooms up (see `zoom`). Read from the front app and its dump the
/// last snapshot left; as large as the screen's (as `snapshot` gives them) when there are none.
pub fn app_points(dev: &Device) -> (f64, f64) {
    let dir = phone::data_dir(dev).join("tmp/agent-sim");
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    let k = (|| {
        let front: Front = serde_json::from_str(&read("front.json")?).ok()?;
        let app: RawDump = serde_json::from_str(&read(&format!("ax-{}.json", front.pid))?).ok()?;
        zoom(app.screen, phone::Screen::of(dev).ok()?)
    })();
    k.unwrap_or((1.0, 1.0))
}

fn zoom_windows(windows: &mut [RawWindow], k: Option<(f64, f64)>) {
    let Some((kx, ky)) = k else { return };
    for w in windows {
        for e in &mut w.elements {
            e.frame = [
                e.frame[0] * kx,
                e.frame[1] * ky,
                e.frame[2] * kx,
                e.frame[3] * ky,
            ];
            if let Some(p) = &mut e.point {
                *p = [p[0] * kx, p[1] * ky];
            }
        }
        for f in &mut w.switches {
            *f = [f[0] * kx, f[1] * ky, f[2] * kx, f[3] * ky];
        }
    }
}

/// True when SpringBoard's App Switcher is showing app cards over the occluded Home Screen or foreground app.
fn is_app_switcher(springboard: &RawDump) -> bool {
    springboard.windows.iter().any(|w| {
        w.class == "SBMainSwitcherWindow"
            && w.elements
                .iter()
                .any(|e| e.id.as_deref().is_some_and(|i| i.starts_with("card:")))
    })
}

/// Effective interface orientation for bounds checks and input mapping.
/// Prefers the foreground window scene's reported interface orientation so portrait-locked apps
/// (and the iPhone Home Screen) keep portrait coordinates even when the physical device is turned
/// sideways. Falls back to element-extent detection when talking to an older prebuilt hook; only then is the
/// phone asked how it is turned.
fn resolve_orientation(
    reported: Option<&str>,
    device_orient: impl FnOnce() -> String,
    screen: phone::Screen,
    parts: &[(&str, &RawWindow)],
) -> String {
    if let Some(o) = reported
        && matches!(
            o,
            "portrait" | "portraitUpsideDown" | "landscapeLeft" | "landscapeRight"
        )
    {
        return o.to_string();
    }
    let device_orient = device_orient();
    if matches!(device_orient.as_str(), "landscapeLeft" | "landscapeRight") {
        let mut any_past_portrait_w = false;
        let mut any_past_landscape_h = false;
        for (_, w) in parts {
            if w.class.contains("StatusBar") {
                continue;
            }
            for e in &w.elements {
                let (cx, cy) = (e.frame[0] + e.frame[2] / 2.0, e.frame[1] + e.frame[3] / 2.0);
                if cx < 0.0 || cy < 0.0 {
                    continue;
                }
                if cx > screen.width + 1.0 && cx <= screen.height + 1.0 {
                    any_past_portrait_w = true;
                }
                if cy > screen.width + 1.0 && cy <= screen.height + 1.0 {
                    any_past_landscape_h = true;
                }
            }
        }
        if !any_past_portrait_w && any_past_landscape_h {
            return "portrait".to_string();
        }
    }
    match device_orient.as_str() {
        "unknown" | "" => "portrait".to_string(),
        _ => device_orient,
    }
}

pub fn snapshot(dev: &Device) -> Result<Snapshot> {
    snapshot_with_options(dev, Options::default())
}

pub fn snapshot_with_options(dev: &Device, mut how: Options) -> Result<Snapshot> {
    how.no_occlusion |= env_no_occlusion();
    // Somebody looks: the drawing does not rest (hooks/frames.c) for the ten seconds after this, so neither while an
    // agent waits for something on the screen, as `Watch` looks every five seconds at least.
    if let Ok(p) = dev.ring_path() {
        Ring::new(&p).keep_drawing();
    }
    // an app that ends while it is read: SpringBoard names what is in front by then
    for _ in 0..3 {
        if let Some(s) = take(dev, how, false)? {
            return Ok(s);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    take(dev, how, true)?.context("the app in front has ended")
}

/// One snapshot; None when the app in front was gone before it answered, unless this is the `last` try.
fn take(dev: &Device, how: Options, last: bool) -> Result<Option<Snapshot>> {
    let answers = Answers::open(dev)?;
    let dir = answers.dir();
    // The app that was in front at the last snapshot mostly still is: it is asked together with SpringBoard, and its
    // answer used when SpringBoard names it again.
    let before: Option<Front> = std::fs::read_to_string(dir.join("front.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let guess: Vec<u32> = before
        .iter()
        .flat_map(|f| [f.hosted_pid, f.pid])
        .filter(|&p| p > 0)
        .collect();
    let found = phone::process_ids(dev, |inner, exe| {
        exe == "SpringBoard" || exe == WEB_CONTENT || guess.contains(&inner)
    })?;
    let Some(&sb) = found.iter().find(|p| runs(p.0, "SpringBoard")) else {
        return Err(phone::not_running(dev));
    };
    let mut readers = Readers {
        dev,
        answers: &answers,
        no_occlusion: how.no_occlusion,
        known: found,
        asked: HashSet::new(),
        seen: Vec::new(),
    };
    for name in ["front.json", SPRINGBOARD] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let hung = |e: anyhow::Error| {
        // its hook is loaded (it answered before) but it is silent: the phone is hung, not missing a hook
        if dir.join(format!("hooked-{}", sb.1)).exists() {
            anyhow::anyhow!(
                "SpringBoard does not answer: the phone is hung (or still busy); {}",
                phone::HUNG_FIX
            )
        } else {
            e
        }
    };
    readers.ask(sb.1).map_err(hung)?;
    for &pid in &guess {
        let _ = readers.ask(pid);
    }
    // SpringBoard says first which app is in front, then reads its own windows; an older hook does it the other way
    // round
    let front: Front = serde_json::from_str(
        &answers
            .read("front.json", Duration::from_secs(5))
            .map_err(hung)?,
    )?;
    for pid in [front.hosted_pid, front.pid] {
        if pid > 0 && !front.locked {
            let _ = readers.ask(pid);
        }
    }
    let springboard = readers
        .answer(sb.1, SPRINGBOARD, Duration::from_secs(5))
        .map_err(hung)?;
    let mut app_not_answering = false;
    let mut modal_not_answering = false;
    // System overlay precedence (highest to lowest):
    // 1. Lock Screen (`locked`)
    // 2. Notification Center (`notification_center`)
    // 3. App Switcher (`switcher`)
    // 4. Hosted modal (`modal` / `scene_modals`) over the foreground app
    // 5. Foreground app (`app`)
    // 6. Home Screen
    let locked = front.locked;
    let notification_center = !locked
        && springboard
            .windows
            .iter()
            .any(|w| w.class.contains("CoverSheet") && !w.elements.is_empty());
    let cover_sheet = locked || notification_center;
    let switcher = !cover_sheet && is_app_switcher(&springboard);
    let modal = if front.hosted_pid > 0 && !cover_sheet && !switcher {
        // its frames are in its own scene's points: the app's view showing that scene says where it is
        let _ = readers.ask(front.pid);
        match readers.read_with_pages(front.hosted_pid, Duration::from_secs(3)) {
            Ok(Some(mut d)) => {
                if let Some(f) = host_scene_frame(&mut readers, front.pid, front.hosted_pid) {
                    translate_scene_windows(&mut d.windows, f);
                }
                Some(d)
            }
            Ok(None) => None,
            Err(_) => {
                modal_not_answering = true;
                None
            }
        }
    } else {
        None
    };

    let in_front = front.pid > 0 && front.bundle.is_some();
    let app = if cover_sheet || switcher || modal.is_some() || modal_not_answering || !in_front {
        None
    } else {
        match readers.read_with_pages(front.pid, Duration::from_secs(3)) {
            Ok(Some(d)) => Some(d),
            // (SpringBoard did not read the home screen, as it took the app to be over it)
            Ok(None) if !last => return Ok(None),
            _ => {
                app_not_answering = true;
                None
            }
        }
    };

    // Remote FBScenes hosted inside the app's visible view hierarchy (for example third-party UIActivityViewController
    // popovers hosted by SharingUIService, which do not appear in RunningBoard's UISceneHosting endowments).
    let mut scene_modals: Vec<RawDump> = Vec::new();
    if let Some(a) = &app {
        for scene in &a.hosted_scenes {
            let _ = readers.ask(scene.pid);
        }
        for scene in a.hosted_scenes.iter().rev() {
            if let Ok(Some(mut d)) = readers.read_with_pages(scene.pid, Duration::from_secs(3))
                && d.windows.iter().any(|w| !w.elements.is_empty())
            {
                translate_scene_windows(&mut d.windows, scene.frame);
                scene_modals.push(d);
            }
        }
    }

    // an app built for an older iOS lays out on an older phone's screen that the phone zooms up to its own: its
    // points (and those of the scenes and web pages it shows) become screen points
    let screen = phone::Screen::of(dev)?;
    let mut modal = modal;
    let mut app = app;
    if let Some(m) = &mut modal {
        zoom_windows(&mut m.windows, zoom(m.screen, screen));
    }
    for m in &mut scene_modals {
        zoom_windows(&mut m.windows, zoom(m.screen, screen));
    }
    if let Some(a) = &mut app {
        zoom_windows(&mut a.windows, zoom(a.screen, screen));
    }

    // reading order: system alerts (and the Cover Sheet when locked / Notification Center) over everything,
    // hosted modal (when active), embedded remote scenes (such as Share Sheet), web content, the app,
    // the app switcher or home screen when unlocked with no app in front, the status bar
    let mut parts: Vec<(&str, &RawWindow)> = Vec::new();
    let sb_windows = |pred: &dyn Fn(&RawWindow) -> bool| -> Vec<(&str, &RawWindow)> {
        let mut v: Vec<_> = springboard
            .windows
            .iter()
            .filter(|w| pred(w))
            .map(|w| ("SpringBoard", w))
            .collect();
        v.sort_by(|a, b| b.1.level.total_cmp(&a.1.level));
        v
    };
    parts.extend(sb_windows(&|w| {
        w.level > 1000.0 && !w.class.contains("StatusBar")
    }));
    if cover_sheet {
        // the Cover Sheet (Lock Screen or Notification Center) and status bar only: what is behind it cannot be reached
    } else if let Some(m) = &modal {
        parts.extend(windows_of(m));
    } else if !modal_not_answering {
        for m in &scene_modals {
            parts.extend(windows_of(m));
        }
        if let Some(a) = &app {
            parts.extend(windows_of(a));
        } else if !app_not_answering {
            parts.extend(sb_windows(&|w| {
                w.level <= 1000.0
                    && !w.class.contains("StatusBar")
                    && (!switcher || !(w.class.contains("HomeScreen") || w.class.contains("Dock")))
            }));
        }
    }
    parts.extend(sb_windows(&|w| w.class.contains("StatusBar")));

    let reported_orient = if cover_sheet || switcher {
        springboard.orientation.as_deref()
    } else {
        modal
            .as_ref()
            .and_then(|m| m.orientation.as_deref())
            .or_else(|| app.as_ref().and_then(|a| a.orientation.as_deref()))
            .or(springboard.orientation.as_deref())
    };
    let orient = resolve_orientation(
        reported_orient,
        || crate::cmd::current_orientation(dev),
        screen,
        &parts,
    );
    let bounds = crate::cmd::upright_bounds(screen, &orient);
    let mut elements = Vec::new();
    for (owner, w) in parts {
        let home =
            owner == "SpringBoard" && (w.class.contains("HomeScreen") || w.class.contains("Dock"));
        for e in &w.elements {
            // off screen (a page scrolled away, a view sliding out): not something to read or tap
            if !on_screen(e.frame, bounds) {
                continue;
            }
            let mut states = Vec::new();
            if e.traits.iter().any(|t| t == "selected") {
                states.push("selected".to_string());
            }
            if e.traits.iter().any(|t| t == "not-enabled") {
                states.push("disabled".to_string());
            }
            if e.traits.iter().any(|t| t == "editing") {
                states.push(FOCUSED.to_string());
            }
            elements.push(Element {
                reference: format!("e{}", elements.len() + 1),
                role: match role(&e.traits) {
                    "element" if home => "app",
                    r => r,
                }
                .to_string(),
                label: e.label.clone().filter(|s| !s.is_empty()),
                value: e.value.clone().filter(|s| !s.is_empty()),
                hint: e.hint.clone().filter(|s| !s.is_empty()),
                id: e.id.clone().filter(|s| !s.is_empty()),
                states,
                frame: e.frame,
                point: activation(e.frame, e.point, &w.switches),
                owner: owner.to_string(),
            });
        }
    }
    let modal_name = modal
        .as_ref()
        .or_else(|| scene_modals.first())
        .map(|m| m.process.clone())
        .or_else(|| {
            modal_not_answering
                .then(|| front.hosted_scene.clone())
                .flatten()
        });
    let all_told = !app_not_answering
        && !modal_not_answering
        && readers.seen.iter().all(|&(_, count)| count > 0);
    let seen = all_told.then(|| Seen {
        springboard: (sb.1, springboard.count),
        apps: readers.seen.into_iter().filter(|p| p.0 != sb.1).collect(),
    });
    let before = Saved::read(dev, SNAPSHOT)
        .ok()
        .filter(|b| b.numbering > 0 && !how.renumber);
    let (numbering, next) = match before {
        Some(b) => (
            b.numbering,
            refs::keep(&mut elements, &b.snapshot.elements, b.next),
        ),
        None => (unix_ms(), elements.len() as u32 + 1),
    };
    let snap = Snapshot {
        app: front.bundle.filter(|_| {
            app.is_some() || app_not_answering || modal.is_some() || modal_not_answering
        }),
        locked,
        notification_center,
        switcher,
        modal: modal_name,
        modal_not_answering,
        app_not_answering,
        orientation: Some(orient),
        elements,
        seen,
        numbering,
    };
    let saved = Saved {
        numbering,
        next,
        seen: snap.seen.clone(),
        no_occlusion: how.no_occlusion,
        snapshot: snap,
    };
    saved.write(dev, SNAPSHOT)?;
    Ok(Some(saved.snapshot))
}

/// Reads the screen again and again for somebody who waits for something on it, and leaves the phone alone in between
/// while nothing happens there.
pub struct Watch<'a> {
    dev: &'a Device,
    answers: Answers,
    ring: Ring,
    seen: Option<Seen>,
    /// what the last look listed, when it began, how long it took and what had been drawn by then
    listed: String,
    began: Instant,
    took: Duration,
    drawn: (u64, bool),
    /// how many looks in a row listed nothing new
    vain: u32,
}

impl<'a> Watch<'a> {
    pub fn new(dev: &'a Device) -> Result<Self> {
        Ok(Self {
            dev,
            answers: Answers::open(dev)?,
            ring: Ring::new(&dev.ring_path()?),
            seen: None,
            listed: String::new(),
            began: Instant::now(),
            took: Duration::ZERO,
            drawn: (0, true),
            vain: 0,
        })
    }

    pub fn look(&mut self) -> Result<Snapshot> {
        self.began = Instant::now();
        self.drawn = self.ring.drawn();
        self.seen = None;
        let s = snapshot(self.dev)?;
        self.took = self.began.elapsed();
        self.seen.clone_from(&s.seen);
        let now = format(&s);
        self.vain = if now == self.listed { self.vain + 1 } else { 0 };
        self.listed = now;
        Ok(s)
    }

    /// The processes whose elements the last look listed: the app's and, of a web page, the page's.
    pub fn who(&self) -> Vec<u32> {
        let seen = self.seen.iter().flat_map(Seen::screen);
        seen.map(|(pid, _)| *pid).collect()
    }

    /// Sleeps until the screen may list something else than at the last look, or until `timeout` passes.
    pub fn sleep(&mut self, timeout: Duration) {
        let end = Instant::now() + timeout;
        let Some(seen) = self.seen.clone() else {
            // an older hook, or an app that does not answer yet
            std::thread::sleep(timeout.min(Duration::from_millis(400)));
            return;
        };
        let mut who = seen.screen().to_vec();
        let mut did: Option<Instant> = None;
        loop {
            let drew = self.drew();
            let due = self.began + pause(self.took, self.vain, did.is_some(), drew);
            let left = due.min(end).saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            // what an app did is drawn a moment after it; what others draw is noticed a little later
            let soon = did.is_some_and(|t| t.elapsed() < Duration::from_millis(250));
            let nap = match (drew, soon) {
                (true, _) => left,
                (false, true) => Duration::from_millis(25),
                (false, false) => Duration::from_millis(250),
            };
            if self.answers.changed(&who, left.min(nap)) {
                did = Some(Instant::now());
                for (pid, n) in &mut who {
                    *n = self.answers.count(*pid).unwrap_or(0);
                }
            }
        }
    }

    /// Whether something was drawn since the last look began.
    fn drew(&mut self) -> bool {
        let now = self.ring.drawn();
        now.1 || now != self.drawn
    }
}

/// How long after the beginning of one look the next one is due, when the last `vain` ones listed nothing new: at once
/// when an app did something, but a look keeps that app from its work as long as it `took`, so not all the time. After
/// a look in vain it also has to have drawn something: most apps do something now and then that shows nowhere. What was
/// drawn while no app did anything (a spinner, or something of SpringBoard's) is looked at up to once a second, and a
/// phone where nothing happens every five: it could be hung, or an app may tell something new without showing it.
fn pause(took: Duration, vain: u32, did: bool, drew: bool) -> Duration {
    let ms = |first: u64, most: u64| Duration::from_millis((first << vain.min(10)).min(most));
    match (did, drew) {
        (true, _) if vain == 0 => (took * 3).min(ms(400, 400)),
        (true, true) => ms(50, 400).max(took.min(ms(400, 400))),
        (false, true) => ms(250, 1000),
        (_, false) => ms(500, 5000),
    }
}

/// The last snapshot `agent-sim snapshot` printed, which `--diff` tells the changes since.
pub fn last_shown(dev: &Device) -> Option<Snapshot> {
    Some(Saved::read(dev, SHOWN).ok()?.snapshot)
}

pub fn set_shown(dev: &Device, s: Snapshot) -> Result<()> {
    Saved {
        numbering: s.numbering,
        next: 0,
        seen: None,
        no_occlusion: false,
        snapshot: s,
    }
    .write(dev, SHOWN)
}

/// Text in double quotes, with only quotes, backslashes and line breaks escaped.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One line per element: `@e3 button "General"`, with its value, states and center point.
pub fn format(s: &Snapshot) -> String {
    let lines: String = s.elements.iter().map(|e| line(e) + "\n").collect();
    format!("{}\n{lines}", header(s))
}

/// What is on the screen, the highest overlay first:
/// 1. `lock screen` (`locked`)
/// 2. `notification center` (`notification_center`)
/// 3. `app switcher` (`switcher`)
/// 4. `app <bundle> (modal ...)` / `app <bundle>`
/// 5. `home screen`
pub fn header(s: &Snapshot) -> String {
    if s.locked {
        return "lock screen".to_string();
    }
    if s.notification_center {
        return "notification center".to_string();
    }
    if s.switcher {
        return "app switcher".to_string();
    }
    match &s.app {
        Some(a) if s.modal_not_answering => format!(
            "app {a} (modal {}not answering yet: starting or busy; snapshot again in a moment)",
            s.modal
                .as_deref()
                .map(|m| format!("{m} "))
                .unwrap_or_default()
        ),
        Some(a) => match &s.modal {
            Some(m) => format!("app {a} (modal {m})"),
            None if s.app_not_answering => {
                format!("app {a} (not answering yet: starting or busy; snapshot again in a moment)")
            }
            None => format!("app {a}"),
        },
        None => "home screen".to_string(),
    }
}

/// One element as `format` lists it.
pub fn line(e: &Element) -> String {
    let mut out = format!("@{} {}", e.reference, e.role);
    if let Some(l) = &e.label {
        out.push_str(&format!(" {}", quote(l)));
    }
    if let Some(v) = &e.value {
        out.push_str(&format!(" value={}", quote(v)));
    }
    if let Some(i) = &e.id {
        out.push_str(&format!(" id={}", quote(i)));
    }
    for st in &e.states {
        out.push_str(&format!(" {st}"));
    }
    let (x, y) = e.tap_point();
    out.push_str(&format!(" ({x:.0},{y:.0})"));
    out
}

/// What an action was for is not on the screen.
#[derive(Debug)]
pub struct NotThere(pub String);

impl std::fmt::Display for NotThere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotThere {}

/// Finds an element by its reference (`@e3` / `e3`) in the last snapshot, where it is by now, along with the UI
/// orientation. The screen is read again if an app on it did something since: a page that was still loading, or the
/// keyboard, moves what is there, and where the element was there may be another.
pub fn resolve_with_orientation(dev: &Device, r: &str) -> Result<(Element, Option<String>)> {
    let last =
        Saved::read(dev, SNAPSHOT).context("no snapshot yet: run `agent-sim snapshot` first")?;
    let how = Options {
        no_occlusion: last.no_occlusion,
        renumber: false,
    };
    // an older hook does not tell
    let same =
        last.snapshot.seen.is_none() || Answers::open(dev).is_ok_and(|a| last.snapshot.holds(&a));
    refs::follow(last.snapshot, r, || {
        (!same)
            .then(|| snapshot_with_options(dev, how).ok())
            .flatten()
    })
}

/// The reference of the text field the last snapshot has at this point.
pub fn field_at(dev: &Device, (x, y): (f64, f64)) -> Option<String> {
    let s = Saved::read(dev, SNAPSHOT).ok()?.snapshot;
    let there = |e: &&Element| {
        let [left, top, w, h] = e.frame;
        e.role == "textfield" && (left..=left + w).contains(&x) && (top..=top + h).contains(&y)
    };
    s.elements.iter().find(there).map(|e| e.reference.clone())
}

/// The text field `text` names (its label, value or id equals it, else contains it), if there is one.
pub fn find_field<'a>(s: &'a Snapshot, text: &str) -> Option<&'a Element> {
    let fold = |v: &str| v.nfc().collect::<String>().to_lowercase();
    let t = fold(text);
    let fields = s.elements.iter().filter(|e| e.role == "textfield");
    let names = |e: &&'a Element| -> Vec<String> {
        [&e.label, &e.value, &e.id]
            .into_iter()
            .flatten()
            .map(|v| fold(v))
            .collect()
    };
    fields.clone().find(|e| names(e).contains(&t)).or_else(|| {
        fields
            .clone()
            .find(|e| names(e).iter().any(|v| v.contains(&t)))
    })
}

/// The element `text` names: one whose label, value or id equals it (ignoring case), else one that contains it.
/// Among equally good matches, something to act on (a button, link or field) wins over text and headings.
pub fn find<'a>(s: &'a Snapshot, text: &str) -> Option<&'a Element> {
    // Files and other Foundation-backed labels come decomposed (NFD); text typed on Linux is composed (NFC).
    let fold = |v: &str| v.nfc().collect::<String>().to_lowercase();
    let t = fold(text);
    let fields = |e: &'a Element| {
        [&e.label, &e.value, &e.id]
            .into_iter()
            .flatten()
            .map(|v| fold(v))
    };
    let actionable = |e: &&&'a Element| {
        matches!(
            e.role.as_str(),
            "button" | "link" | "textfield" | "key" | "adjustable" | "app"
        )
    };
    let exact: Vec<&Element> = s
        .elements
        .iter()
        .filter(|e| fields(e).any(|v| v == t))
        .collect();
    let partial: Vec<&Element> = s
        .elements
        .iter()
        .filter(|e| fields(e).any(|v| v.contains(&t)))
        .collect();
    exact
        .iter()
        .find(actionable)
        .or(exact.first())
        .or_else(|| partial.iter().find(actionable))
        .or(partial.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_looks_when_something_happened() {
        let took = Duration::from_millis(20);
        let ms = |vain, did, drew| pause(took, vain, did, drew).as_millis();
        // the app did something: at once, unless the last look has only just been
        assert_eq!(ms(0, true, false), 60);
        // it keeps drawing and lists nothing new: less and less often
        assert_eq!(
            [1, 2, 3, 9].map(|v| ms(v, true, true)),
            [100, 200, 400, 400]
        );
        // only something else draws (a spinner)
        assert_eq!(
            [0, 1, 2, 9].map(|v| ms(v, false, true)),
            [250, 500, 1000, 1000]
        );
        // nothing is drawn, whatever the app does
        for did in [false, true] {
            assert_eq!(
                [1, 2, 3, 4, 50].map(|v| ms(v, did, false)),
                [1000, 2000, 4000, 5000, 5000]
            );
        }
        // a slow phone is not asked all the time, and not left waiting either
        assert_eq!(pause(took * 100, 0, true, true).as_millis(), 400);
    }

    #[test]
    fn roles_follow_traits() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(role(&t(&["button", "static-text"])), "button");
        assert_eq!(role(&t(&["search-field", "text-field"])), "textfield");
        assert_eq!(role(&t(&["static-text"])), "text");
        assert_eq!(role(&t(&[])), "element");
    }

    #[test]
    fn a_row_with_a_switch_is_tapped_on_its_switch() {
        let row = [0.0, 100.0, 402.0, 52.0];
        let switch = [330.0, 110.0, 51.0, 31.0];
        assert_eq!(activation(row, None, &[switch]), Some([355.5, 125.5]));
        // the switch itself, as its own element, keeps its middle
        assert_eq!(activation(switch, None, &[switch]), None);
        // two switches in one frame (a whole table): no guess, the app's point
        let other = [330.0, 160.0, 51.0, 31.0];
        let table = [0.0, 0.0, 402.0, 400.0];
        assert_eq!(
            activation(table, Some([1.0, 2.0]), &[switch, other]),
            Some([1.0, 2.0])
        );
        // a switch elsewhere: the app's point, or the middle
        assert_eq!(activation([0.0, 300.0, 402.0, 52.0], None, &[switch]), None);
    }

    #[test]
    fn text_taps_prefer_controls() {
        let el = |r: &str, role: &str, label: &str| Element {
            reference: r.into(),
            role: role.into(),
            label: Some(label.into()),
            value: None,
            hint: None,
            id: None,
            states: vec![],
            frame: [0.0; 4],
            point: None,
            owner: "x".into(),
        };
        let s = Snapshot {
            app: None,
            locked: false,
            notification_center: false,
            switcher: false,
            modal: None,
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements: vec![
                el("e1", "heading", "Sign in"),
                el("e2", "button", "Sign in"),
                el("e3", "text", "Sign in to continue"),
            ],
        };
        assert_eq!(find(&s, "sign in").unwrap().reference, "e2");
        assert_eq!(find(&s, "continue").unwrap().reference, "e3");
    }

    #[test]
    fn fields_are_found_before_buttons_of_the_same_name() {
        let el = |r: &str, role: &str, label: &str| Element {
            reference: r.into(),
            role: role.into(),
            label: Some(label.into()),
            value: None,
            hint: None,
            id: None,
            states: vec![],
            frame: [0.0; 4],
            point: None,
            owner: "x".into(),
        };
        let s = Snapshot {
            app: None,
            locked: false,
            notification_center: false,
            switcher: false,
            modal: None,
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements: vec![
                el("e1", "button", "Search"),
                el("e2", "textfield", "Search settings"),
                el("e3", "textfield", "Name"),
            ],
        };
        assert_eq!(find(&s, "search").unwrap().reference, "e1");
        assert_eq!(find_field(&s, "search").unwrap().reference, "e2");
        assert_eq!(find_field(&s, "name").unwrap().reference, "e3");
        assert!(find_field(&s, "email").is_none());
    }

    #[test]
    fn a_tapped_field_has_the_focus_once_it_or_its_successor_has_the_cursor() {
        let el = |r: &str, focused: bool| Element {
            reference: r.into(),
            role: "textfield".into(),
            label: None,
            value: None,
            hint: None,
            id: None,
            states: Vec::from_iter(focused.then(|| FOCUSED.to_string())),
            frame: [0.0; 4],
            point: None,
            owner: "x".into(),
        };
        let screen = |elements: Vec<Element>| Snapshot {
            app: None,
            locked: false,
            notification_center: false,
            switcher: false,
            modal: None,
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements,
        };
        let has = |elements| screen(elements).has_focus("e2");
        // the field before still has the cursor
        assert_eq!(has(vec![el("e1", true), el("e2", false)]), Some(false));
        assert_eq!(has(vec![el("e1", false), el("e2", true)]), Some(true));
        assert_eq!(has(vec![el("e1", false), el("e2", false)]), None);
        // the one that was tapped is gone, and another came up in its place
        assert_eq!(has(vec![el("e3", false)]), None);
        assert_eq!(has(vec![el("e3", true)]), Some(true));
    }

    #[test]
    fn text_matches_whatever_the_unicode_normalization() {
        let decomposed: String = "Απολυτίκιο Αγίου Γεωργίου, PDF document".nfd().collect();
        let s = Snapshot {
            app: None,
            locked: false,
            notification_center: false,
            switcher: false,
            modal: None,
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements: vec![Element {
                reference: "e1".into(),
                role: "element".into(),
                label: Some(decomposed.clone()),
                value: None,
                hint: None,
                id: None,
                states: vec![],
                frame: [0.0; 4],
                point: None,
                owner: "x".into(),
            }],
        };
        let composed: String = "απολυτίκιο".nfc().collect();
        assert!(!decomposed.to_lowercase().contains(&composed));
        assert_eq!(find(&s, &composed).unwrap().reference, "e1");
        assert_eq!(find(&s, &decomposed).unwrap().reference, "e1");
    }

    #[test]
    fn format_includes_hosted_modal_state() {
        let active = Snapshot {
            app: Some("com.example.app".into()),
            locked: false,
            notification_center: false,
            switcher: false,
            modal: Some("PhotosPicker".into()),
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements: vec![],
        };
        assert_eq!(
            format(&active),
            "app com.example.app (modal PhotosPicker)\n"
        );
        let busy = Snapshot {
            app: Some("com.example.app".into()),
            locked: false,
            notification_center: false,
            switcher: false,
            modal: Some("PhotosPicker".into()),
            modal_not_answering: true,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements: vec![],
        };
        assert!(format(&busy).contains("modal PhotosPicker not answering yet"));
    }

    #[test]
    fn format_header_precedence() {
        // Explicit precedence: lock screen > notification center > app switcher > app (modal) > app > home screen
        let mut s = Snapshot {
            app: Some("com.example.app".into()),
            locked: true,
            notification_center: true,
            switcher: true,
            modal: Some("SharingUIService".into()),
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            seen: None,
            numbering: 0,
            elements: vec![],
        };
        assert_eq!(format(&s), "lock screen\n");
        s.locked = false;
        assert_eq!(format(&s), "notification center\n");
        s.notification_center = false;
        assert_eq!(format(&s), "app switcher\n");
        s.switcher = false;
        assert_eq!(format(&s), "app com.example.app (modal SharingUIService)\n");
        s.modal = None;
        assert_eq!(format(&s), "app com.example.app\n");
        s.app = None;
        assert_eq!(format(&s), "home screen\n");
    }

    #[test]
    fn a_web_page_is_asked_for_by_name_and_placed_on_the_screen() {
        // a page 980 points wide shown at 0.4 of its size, scrolled 200 points down, and another process's page
        let app: RawDump = serde_json::from_str(
            r#"{"process":"App","windows":[{"class":"UIWindow","level":0,"elements":[]}],
                "webviews":[[0,62,402,812],[10,10,100,100]],"webview_pids":[7,8],
                "pages":[{"pid":7,"name":"7FE57019","origin":[0,-138],"scale":[0.4,0.4],"size":[980,4000]},
                         {"pid":8,"name":"","origin":[10,10],"scale":[1,1],"size":[100,100]}]}"#,
        )
        .unwrap();
        let (what, views) = views_asked(&app, 7);
        assert_eq!(
            what,
            " view=980.0,4000.0,0.0,500.0,1005.0,2030.0,0.00,-138.00,0.400000,0.400000,7FE57019"
        );
        assert_eq!(views, [0]);
        assert_eq!(views_asked(&app, 8).1, [1]);
        let d: RawDump = serde_json::from_str(
            r#"{"process":"WebContent","windows":[{"class":"WebPage","level":0,"view":0,"elements":[
                {"label":"Go","value":null,"hint":null,"id":null,"traits":["link"],
                 "frame":[100,600,50,20],"point":[105,605]}]}]}"#,
        )
        .unwrap();
        let mut page = d.windows[0].clone();
        assert_eq!(page.view, Some(0));
        place_page(&mut page, &app.pages[0]);
        let close = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9);
        assert!(close(&page.elements[0].frame, &[40.0, 102.0, 20.0, 8.0]));
        assert!(close(&page.elements[0].point.unwrap(), &[42.0, 104.0]));
        // the page is read before the app's own windows, whatever their level
        let mut app = app;
        app.windows.insert(0, page);
        app.windows[1].level = 10.0;
        let owners: Vec<_> = windows_of(&app).iter().map(|(o, _)| *o).collect();
        assert_eq!(owners, ["WebContent", "App"]);
        // an older hook says neither where its pages are nor which one it answers for
        let old: RawDump = serde_json::from_str(
            r#"{"process":"App","windows":[{"class":"WebPage","level":0,"elements":[]}],"webviews":[[0,62,402,812]]}"#,
        )
        .unwrap();
        assert_eq!(views_asked(&old, 7), (String::new(), vec![]));
        assert_eq!(old.windows[0].view, None);
    }

    #[test]
    fn raw_dump_deserializes_optional_webview_pids() {
        let legacy: RawDump =
            serde_json::from_str(r#"{"process":"App","windows":[],"webviews":[]}"#).unwrap();
        assert!(legacy.webview_pids.is_empty());
        let scoped: RawDump = serde_json::from_str(
            r#"{"process":"SafariViewService","windows":[],"webviews":[[0,0,402,874]],"webview_pids":[24999]}"#,
        )
        .unwrap();
        assert_eq!(scoped.webview_pids, vec![24999]);
    }

    #[test]
    fn on_screen_uses_upright_bounds() {
        let scr = phone::Screen {
            width: 402.0,
            height: 874.0,
        };
        let landscape = crate::cmd::upright_bounds(scr, "landscapeLeft");
        // Right-half toolbar button in landscape (x=700, y=30) must not be dropped by portrait width 402
        assert!(on_screen([680.0, 10.0, 40.0, 40.0], landscape));
        assert!(!on_screen(
            [680.0, 10.0, 40.0, 40.0],
            (scr.width, scr.height)
        ));
        assert!(!on_screen([100.0, 450.0, 40.0, 40.0], landscape));
    }

    #[test]
    fn resolve_orientation_handles_portrait_locked_apps_in_landscape() {
        let scr = phone::Screen {
            width: 402.0,
            height: 874.0,
        };
        let portrait_win = RawWindow {
            class: "UIWindow".into(),
            level: 0.0,
            view: None,
            elements: vec![
                RawElement {
                    label: Some("Top".into()),
                    value: None,
                    hint: None,
                    id: None,
                    traits: vec!["button".into()],
                    frame: [150.0, 250.0, 100.0, 44.0],
                    point: None,
                },
                RawElement {
                    label: Some("Bottom".into()),
                    value: None,
                    hint: None,
                    id: None,
                    traits: vec!["button".into()],
                    frame: [150.0, 600.0, 100.0, 44.0],
                    point: None,
                },
            ],
            switches: Vec::new(),
        };
        let landscape_win = RawWindow {
            class: "UIWindow".into(),
            level: 0.0,
            view: None,
            elements: vec![RawElement {
                label: Some("Tabs".into()),
                value: None,
                hint: None,
                id: None,
                traits: vec!["button".into()],
                frame: [760.0, 10.0, 40.0, 44.0],
                point: None,
            }],
            switches: Vec::new(),
        };
        // Explicit interface orientation from hook wins over physical device orientation
        assert_eq!(
            resolve_orientation(
                Some("portrait"),
                || panic!("not needed"),
                scr,
                &[("App", &portrait_win)]
            ),
            "portrait"
        );
        assert_eq!(
            resolve_orientation(
                Some("landscapeLeft"),
                || panic!("not needed"),
                scr,
                &[("Safari", &landscape_win)]
            ),
            "landscapeLeft"
        );
        // Legacy hook fallback (reported=None): portrait-locked app keeps portrait bounds
        let turned = || "landscapeLeft".to_string();
        assert_eq!(
            resolve_orientation(None, turned, scr, &[("App", &portrait_win)]),
            "portrait"
        );
        // Legacy hook fallback: landscape app keeps landscapeLeft
        assert_eq!(
            resolve_orientation(None, turned, scr, &[("Safari", &landscape_win)]),
            "landscapeLeft"
        );
    }

    #[test]
    fn translate_scene_windows_offsets_popover_local_frames() {
        let mut wins = vec![RawWindow {
            class: "_UIHostedWindow".into(),
            level: 0.0,
            view: None,
            elements: vec![RawElement {
                label: Some("Copy".into()),
                value: None,
                hint: None,
                id: None,
                traits: vec!["button".into()],
                frame: [19.5, 229.5, 82.0, 134.5],
                point: Some([60.0, 300.0]),
            }],
            switches: vec![[300.0, 10.0, 51.0, 31.0]],
        }];
        translate_scene_windows(&mut wins, [9.0, 501.0, 384.0, 364.0]);
        assert_eq!(wins[0].elements[0].frame, [28.5, 730.5, 82.0, 134.5]);
        assert_eq!(wins[0].elements[0].point, Some([69.0, 801.0]));
        assert_eq!(wins[0].switches[0], [309.0, 511.0, 51.0, 31.0]);
        // Running again on already screen-space coordinates must not double-offset
        translate_scene_windows(&mut wins, [9.0, 501.0, 384.0, 364.0]);
        assert_eq!(wins[0].elements[0].frame, [28.5, 730.5, 82.0, 134.5]);
    }

    #[test]
    fn zoom_maps_an_older_phones_points_to_the_screen() {
        let screen = phone::Screen {
            width: 402.0,
            height: 874.0,
        };
        // built for a 393 x 852 phone, zoomed up to a 402 x 874 one
        let (kx, ky) = zoom(Some([393.0, 852.0, 2.0, 2.0]), screen).unwrap();
        assert!((kx - 402.0 / 393.0).abs() < 1e-9 && (ky - 874.0 / 852.0).abs() < 1e-9);
        // the same app turned to landscape reports its screen turned
        let (kx, ky) = zoom(Some([852.0, 393.0, 2.0, 2.0]), screen).unwrap();
        assert!((kx - 874.0 / 852.0).abs() < 1e-9 && (ky - 402.0 / 393.0).abs() < 1e-9);
        // an app built for this phone, and an older hook that does not say
        assert_eq!(zoom(Some([402.0, 874.0, 3.0, 3.0]), screen), None);
        assert_eq!(zoom(Some([874.0, 402.0, 3.0, 3.0]), screen), None);
        assert_eq!(zoom(None, screen), None);

        let mut wins = vec![RawWindow {
            class: "UIWindow".into(),
            level: 0.0,
            view: None,
            elements: vec![RawElement {
                label: Some("Cancel".into()),
                value: None,
                hint: None,
                id: None,
                traits: vec!["button".into()],
                frame: [196.5, 87.0, 43.0, 44.0],
                point: Some([218.0, 109.0]),
            }],
            switches: vec![[300.0, 10.0, 51.0, 31.0]],
        }];
        zoom_windows(&mut wins, Some((2.0, 0.5)));
        assert_eq!(wins[0].elements[0].frame, [393.0, 43.5, 86.0, 22.0]);
        assert_eq!(wins[0].elements[0].point, Some([436.0, 54.5]));
        assert_eq!(wins[0].switches[0], [600.0, 5.0, 102.0, 15.5]);
    }

    #[test]
    fn detects_app_switcher_from_main_switcher_cards() {
        let dump: RawDump = serde_json::from_str(
            r#"{
                "process": "SpringBoard",
                "windows": [
                    {
                        "class": "SBMainSwitcherWindow",
                        "level": 5,
                        "elements": [{"label": "Settings", "id": "card:com.apple.Preferences:scene", "traits": [], "frame": [60, 120, 280, 600]}]
                    },
                    {
                        "class": "SBHomeScreenWindow",
                        "level": -2,
                        "elements": [{"label": "Safari", "traits": [], "frame": [20, 700, 60, 60]}]
                    }
                ]
            }"#,
        )
        .unwrap();
        assert!(is_app_switcher(&dump));
        let home: RawDump = serde_json::from_str(
            r#"{
                "process": "SpringBoard",
                "windows": [
                    {"class": "SBMainSwitcherWindow", "level": 5, "elements": []},
                    {"class": "SBHomeScreenWindow", "level": -2, "elements": [{"label": "Safari", "traits": [], "frame": [20, 700, 60, 60]}]}
                ]
            }"#,
        )
        .unwrap();
        assert!(!is_app_switcher(&home));
    }

    #[test]
    fn raw_dump_deserializes_hosted_scenes() {
        let dump: RawDump = serde_json::from_str(
            r#"{
                "process": "DemoApp",
                "windows": [],
                "hosted_scenes": [{"pid": 22984, "bundle": "com.apple.SharingUIService", "frame": [9.0, 501.0, 384.0, 364.0]}]
            }"#,
        )
        .unwrap();
        assert_eq!(dump.hosted_scenes.len(), 1);
        assert_eq!(dump.hosted_scenes[0].pid, 22984);
        assert_eq!(dump.hosted_scenes[0].bundle, "com.apple.SharingUIService");
        assert_eq!(dump.hosted_scenes[0].frame, [9.0, 501.0, 384.0, 364.0]);
    }
}
