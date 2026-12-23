//! What a session does on its phone's screen: look at it, find an element on it, act, and wait.

use super::Fail;
use super::commands::{Call, Server, State, find_app};
use super::phones::{Act, Installed, Mark, Phones};
use super::screen::{self, Frame};
use super::select::{self, Selector};
use crate::ax::{Element, Snapshot};
use crate::ring::Settle;
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long an action looks for its element: the screen may still be changing, as `agent-sim tap` allows for.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 3000 });
/// How long `open` waits for the app to show something, and for one that is still starting: that took Settings 6 s on 8
/// CPUs, and more than 8 s with these busy.
const APP_READY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 8000 });
const APP_STARTING: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 20_000 });
/// How long a screen that may lack something is looked at again before it is believed. The service that hides an app
/// after a sign-in (`Turn::unsure`) did so for up to 4.3 s.
const UNSURE: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 10_000 });
/// How long the phone may take to lock once its button was pressed (it took 1.6 to 2.8 s).
const LOCKING: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 8000 });
/// Two presses of the home button open the app switcher when the second comes within this time (0.15 s after the first
/// did, 0.25 s did not).
const DOUBLE_PRESS: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 350 });
const POLL: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 300 });
const WAIT_MS: f64 = 10_000.0;
/// The share of the screen a scroll moves when it is not told how far, as agent-device has it on iOS, and the most one
/// moves there whatever it is told.
const SCROLL: f64 = 0.65;
const SCROLL_MOST: f64 = 0.8;
/// How many points a fling goes that is not told how far, as in agent-device.
const FLING: f64 = 180.0;
/// `agent-sim scroll` moves 35% of the screen for an amount of 1, and at most twice that in one go.
const SCROLL_UNIT: f64 = 0.35;
/// How often `scroll bottom` and `scroll --until` scroll at most.
const PASSES: usize = 12;

/// The options of every command that can wait for the screen after it acted.
const SETTLE: [&str; 3] = ["settle", "settleQuietMs", "timeoutMs"];

/// One command in a session, which waits until the one before it is through.
pub struct Turn<'a> {
    pub server: &'a Server,
    pub phones: &'a dyn Phones,
    pub phone: &'a str,
    pub call: &'a Call,
    pub gone: &'a AtomicBool,
    pub state: MutexGuard<'a, State>,
    /// The screen before the action, for what `--settle` says of the change.
    pub seen: Option<Vec<Element>>,
    /// The same as a picture, for how long `--settle` waits.
    pub mark: Mark,
}

/// What the phone has to show once a button was pressed, how long that may take, and what to say if it does not.
type Outcome = (fn(&Snapshot) -> bool, Duration, &'static str);

/// What an action is aimed at.
struct Aim {
    at: (f64, f64),
    element: Option<Element>,
    orientation: Option<String>,
    /// How the caller named it, as the reply repeats it.
    by: Value,
}

impl Aim {
    fn role(&self) -> String {
        self.element
            .as_ref()
            .map_or_else(String::new, |e| e.role.clone())
    }

    fn whole(&self) -> (i64, i64) {
        (self.at.0.round() as i64, self.at.1.round() as i64)
    }
}

fn point(words: &[&str]) -> Option<(f64, f64)> {
    let [x, y] = words else { return None };
    let on = |w: &str| w.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    Some((on(x)?, on(y)?))
}

/// `{"x": 1, "y": 2}` in a gesture's input.
fn xy(v: &Value) -> Option<(f64, f64)> {
    Some((v.get("x")?.as_f64()?, v.get("y")?.as_f64()?))
}

fn chars(text: &str) -> String {
    match text.chars().count() {
        1 => "1 char".into(),
        n => format!("{n} chars"),
    }
}

/// A short name for a screen, the same for the same screen.
fn digest(elements: &[Element]) -> String {
    let mut h = DefaultHasher::new();
    json!(screen::nodes(elements)).to_string().hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Whether the app in front, or what it shows over itself, did not answer.
fn silent(s: &Snapshot) -> bool {
    s.app_not_answering || s.modal_not_answering
}

fn no_answer() -> Fail {
    Fail::new(
        "COMMAND_FAILED",
        "The app did not answer: what it shows is not known",
    )
    .hint("It is starting or busy. Try again in a moment.")
}

fn no_match(what: &str) -> Fail {
    Fail::new("COMMAND_FAILED", format!("Selector did not match: {what}"))
        .with("reason", "selector_not_found")
        .with("selector", what)
        .hint(
            "A selector's text and label are compared whole (quote several words: text=\"Sign in\"). Run snapshot -i to \
             see what is there, or `find` for a part of a text.",
        )
}

impl Turn<'_> {
    pub fn run(&mut self) -> Result<Value, Fail> {
        match self.call.command.as_str() {
            "snapshot" => self.snapshot(),
            "screenshot" => self.screenshot(),
            "press" | "click" => self.press(),
            "longpress" => self.longpress(),
            "fill" => self.fill(),
            "type" => self.type_text(),
            "focus" => self.focus(),
            "scroll" => self.scroll(),
            "swipe" => self.swipe(),
            "gesture" => self.gesture(),
            "back" => self.back(),
            "wait" => self.wait(),
            "is" => self.is(),
            "get" => self.get(),
            "find" => self.find(),
            "appstate" => self.appstate(),
            "clipboard" => self.clipboard(),
            _ => self.button(),
        }
    }

    /// Sleeps, unless the caller hangs up.
    fn pause(&self, long: Duration) -> Result<(), Fail> {
        let end = Instant::now() + long;
        loop {
            if self.gone.load(Ordering::Acquire) {
                return Err(Fail::new("COMMAND_FAILED", "The client hung up"));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    /// Does something to the phone, and returns what agent-sim says it did. Refs from before it name nothing any more.
    pub fn act(&mut self, act: Act) -> Result<String, Fail> {
        if self.call.flag("settle").is_some() {
            self.mark = self.phones.mark(self.phone);
        }
        if let Some(f) = &mut self.state.frame {
            f.stale = true;
        }
        Ok(self.phones.act(self.phone, &act)?)
    }

    /// The screen as it is, for loops that look again by themselves.
    fn glance(&mut self) -> Result<Snapshot, Fail> {
        self.phones.rest(self.phone);
        let s = self.phones.look(self.phone)?;
        if !s.elements.is_empty() {
            self.state.shown.clone_from(&s.app);
        }
        Ok(s)
    }

    /// Whether a snapshot may lack what the screen shows, so that something missing from it proves nothing. An app that
    /// is starting or busy does not answer. One that has just come to the front with nothing on the screen may not be
    /// the app at all: after a password was typed into an app, iOS runs a service to save it that counts as the one in
    /// front for some seconds and shows nothing, while the screen still shows the app itself. `so_far` is how long it
    /// has been like that: after `UNSURE` a screen with nothing on it is believed.
    fn unsure(&self, s: &Snapshot, so_far: Duration) -> bool {
        let bare = s.elements.is_empty() && s.app.is_some() && s.app != self.state.shown;
        silent(s) || bare && so_far <= UNSURE
    }

    /// The screen. One that may lack something is given a moment.
    fn look(&mut self) -> Result<Snapshot, Fail> {
        let most = self.call.millis("timeoutMs", u64::MAX)?.min(UNSURE);
        let start = Instant::now();
        loop {
            let s = self.glance()?;
            let looked = start.elapsed();
            if !self.unsure(&s, looked) || looked > most {
                self.state.shown.clone_from(&s.app);
                return Ok(s);
            }
            self.pause(POLL)?;
        }
    }

    /// Makes a snapshot the one the session's refs name.
    fn keep(&mut self, s: &Snapshot) -> u64 {
        self.keep_these(s.elements.clone(), s.orientation.clone())
    }

    fn keep_these(&mut self, elements: Vec<Element>, orientation: Option<String>) -> u64 {
        self.state.generation += 1;
        let generation = self.state.generation;
        self.state.frame = Some(Frame {
            generation,
            elements,
            orientation,
            stale: false,
        });
        generation
    }

    fn apps(&mut self) -> Result<&[Installed], Fail> {
        if self.state.apps.is_empty() {
            self.state.apps = self.phones.apps(self.phone)?;
        }
        Ok(&self.state.apps)
    }

    /// The bundle id of the app `want` names.
    pub fn app(&mut self, want: &str) -> Result<String, Fail> {
        // (one installed since the list was read is not in it)
        self.state.apps.clear();
        Ok(find_app(self.apps()?, want)?.id)
    }

    pub fn name_of(&mut self, bundle: &str) -> String {
        let apps = self.apps().unwrap_or_default();
        let found = apps.iter().find(|a| a.id == bundle && !a.name.is_empty());
        found.map_or(bundle, |a| &a.name).to_string()
    }

    /// The app's first screen: once it is in front and answers. Without an app, where a link led: to another app, or to
    /// another screen of the one that was in front.
    pub fn first_screen(&mut self, app: Option<&str>) -> Result<Value, Fail> {
        let was = self.state.shown.clone();
        let moved = self.phones.rest(self.phone).is_some_and(|s| s.changed);
        let start = Instant::now();
        loop {
            let s = self.glance()?;
            let right = match app {
                Some(a) => s.app.as_deref() == Some(a),
                None => moved || s.app != was || start.elapsed() > PATIENCE,
            };
            let there = right && !s.app_not_answering && !s.elements.is_empty();
            // one that was just launched comes to the front by itself, and then does not answer at first
            let most = match right {
                true if !s.app_not_answering => APP_READY,
                _ => APP_STARTING,
            };
            if there || start.elapsed() > most {
                self.state.shown.clone_from(&s.app);
                let mut out = self.show(&s)?;
                if let Some(a) = app.filter(|a| s.app.as_deref() != Some(a)) {
                    let mut warnings = out["warnings"].as_array().cloned().unwrap_or_default();
                    warnings.push(json!(format!("{a} is not in front")));
                    out["warnings"] = json!(warnings);
                }
                return Ok(out);
            }
            self.pause(POLL)?;
        }
    }

    /// A snapshot as the client reads it.
    fn show(&mut self, s: &Snapshot) -> Result<Value, Fail> {
        let (width, height) = self.phones.size(self.phone, s.orientation.as_deref())?;
        let mut out = json!({
            "nodes": screen::nodes(&s.elements),
            "truncated": false,
            "viewport": { "width": width, "height": height },
            "refsGeneration": self.keep(s),
        });
        if let Some(app) = &s.app {
            out["appBundleId"] = json!(app);
            out["appName"] = json!(self.name_of(app));
        }
        // what is missing from the snapshot, as agent-sim's own says it in its first line
        let mut warnings = Vec::new();
        if s.locked {
            warnings.push("The phone is locked (`agent-device lock-screen unlock`)");
        }
        if silent(s) {
            warnings.push(
                "The app is starting or busy and did not answer: what it shows is not listed. Take another snapshot in a moment",
            );
        } else if s.elements.is_empty() && !s.locked {
            warnings.push(
                "Nothing on the screen says what it is. Take a screenshot to see it, and tap by coordinates",
            );
        }
        if !warnings.is_empty() {
            out["warnings"] = json!(warnings);
        }
        Ok(out)
    }

    fn snapshot(&mut self) -> Result<Value, Fail> {
        // agent-sim's list has no containers: it is flat, whole and interactive as it is
        self.call.only(&[
            "snapshotInteractiveOnly",
            "snapshotDepth",
            "snapshotRaw",
            "snapshotForceFull",
            "timeoutMs",
        ])?;
        let s = self.look()?;
        self.show(&s)
    }

    fn screenshot(&mut self) -> Result<Value, Fail> {
        self.call.only(&[
            "screenshotScale",
            "screenshotPixelDensity",
            "screenshotCropOn",
            // the whole screen is what there is, and nothing of it is touched up
            "screenshotFullscreen",
            "screenshotNoStabilize",
            "out",
        ])?;
        // an image as large as the points a tap takes, unless asked for more
        let density = self.call.number("screenshotPixelDensity")?.unwrap_or(1.0);
        let scale = self.call.number("screenshotScale")?.unwrap_or(1.0);
        if !(0.01..=1.0).contains(&scale) || density < 1.0 {
            return Err(Fail::args(
                "--scale is 0.01 to 1, --pixel-density 1 or more",
            ));
        }
        if density > 1.0 {
            let most = self.phones.density(self.phone)?;
            if density > most {
                return Err(Fail::args(format!(
                    "This phone draws at {most}x: --pixel-density is at most {most}"
                )));
            }
        }
        let region = match self.call.text("screenshotCropOn") {
            None => None,
            Some(on) => self.aim(&[on])?.element.map(|e| e.frame),
        };
        let image = self.phones.picture(self.phone, density * scale, region)?;
        let (width, height) = (image.width, image.height);
        let id = self.server.files.keep_artifact(image.bytes)?;
        // the client saves it where it wants to; its path means nothing here
        let path = self.call.words().first().copied();
        let path = path.or(self.call.text("out")).unwrap_or("screenshot.png");
        let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let mut out = json!({
            "path": path,
            "width": width,
            "height": height,
            "artifacts": [{ "field": "path", "artifactId": id, "fileName": file }],
            "message": format!("Saved screenshot: {path}"),
        });
        if scale == 1.0 {
            out["pixelDensity"] = json!(density);
            out["logicalWidth"] = json!((width as f64 / density).round() as u64);
            out["logicalHeight"] = json!((height as f64 / density).round() as u64);
        }
        Ok(out)
    }

    /// Refuses points outside the screen: the phone would be touched at the edge nearest to them instead.
    fn on_screen(&self, points: &[(f64, f64)]) -> Result<(), Fail> {
        let (w, h) = self.phones.size(self.phone, None)?;
        let off = |(x, y): &&(f64, f64)| !(0.0..=w).contains(x) || !(0.0..=h).contains(y);
        match points.iter().find(off) {
            None => Ok(()),
            Some((x, y)) => Err(Fail::args(format!(
                "Point ({x}, {y}) is outside the {w}x{h} screen"
            ))
            .with("reason", "GESTURE_TRAJECTORY_OUT_OF_BOUNDS")
            .hint("Points are what a snapshot has, not a screenshot's pixels.")),
        }
    }

    /// Finds what `words` name: `@e3`, `x y`, or a selector.
    fn aim(&mut self, words: &[&str]) -> Result<Aim, Fail> {
        if let Some(at) = point(words) {
            self.on_screen(&[at])?;
            return Ok(Aim {
                at,
                element: None,
                orientation: None,
                by: json!({ "targetKind": "point" }),
            });
        }
        match words {
            [] => Err(Fail::args(format!(
                "{} requires @ref, selector expression, or x y coordinates",
                self.call.command
            ))),
            // (what the element is called may follow its ref)
            [r, ..] if r.starts_with('@') => {
                let Some(frame) = &self.state.frame else {
                    return Err(Fail::args("No snapshot in session. Run snapshot first."));
                };
                let e = frame.element(r, false)?.clone();
                let orientation = frame.orientation.clone();
                self.seen = Some(frame.elements.clone());
                let by = json!({ "targetKind": "ref", "ref": e.reference, "refLabel": e.label });
                Ok(Aim {
                    at: e.tap_point(),
                    element: Some(e),
                    orientation,
                    by,
                })
            }
            _ => {
                let selector = Selector::parse(&words.join(" "))?;
                let start = Instant::now();
                loop {
                    let s = self.look()?;
                    let found = selector.one(&s.elements).map(|e| e.cloned());
                    // the candidates it names have refs, which are this screen's
                    let found = found.map_err(|f| f.with("refsGeneration", self.keep(&s)))?;
                    if let Some(e) = found {
                        self.seen = Some(s.elements);
                        let by = json!({
                            "targetKind": "selector",
                            "selector": selector.text,
                            "refLabel": e.label,
                        });
                        return Ok(Aim {
                            at: e.tap_point(),
                            element: Some(e),
                            orientation: s.orientation,
                            by,
                        });
                    }
                    if start.elapsed() > PATIENCE {
                        return Err(match silent(&s) {
                            true => no_answer(),
                            false => no_match(&selector.text),
                        });
                    }
                    self.pause(POLL)?;
                }
            }
        }
    }

    /// With `--settle` or `--verify`, looks at the screen before a command that needed no look at it.
    fn before(&mut self) -> Result<(), Fail> {
        let asked = ["settle", "verify"];
        if asked.iter().any(|f| self.call.flag(f).is_some()) && self.seen.is_none() {
            self.seen = Some(self.look()?.elements);
        }
        Ok(())
    }

    /// The reply to a command that did something, with what the caller asked to be told of the screen after it. That
    /// the screen cannot be read then does not make the command fail: it was done.
    fn done(&mut self, mut out: Value) -> Result<Value, Fail> {
        let before = self.seen.take().unwrap_or_default();
        let mut after = None;
        if self.call.flag("settle").is_some() {
            (out["settle"], after) = self.settle(&before)?;
        }
        if self.call.flag("verify").is_some() {
            if let Some(s) = after.or_else(|| self.look().ok()) {
                out["evidence"] = json!({
                    "foregroundApp": s.app,
                    "nodeCount": s.elements.len(),
                    "interactiveNodeCount": s.elements.len(),
                    "digest": digest(&s.elements),
                    "changedFromBefore": digest(&s.elements) != digest(&before),
                });
            }
        }
        Ok(out)
    }

    /// Waits for the screen to be still and says what changed on it, with refs that can be used.
    fn settle(&mut self, before: &[Element]) -> Result<(Value, Option<Snapshot>), Fail> {
        let quiet = self.call.millis("settleQuietMs", 500)?;
        let cap = self.call.millis("timeoutMs", WAIT_MS as u64)?;
        let how = Settle {
            quiet,
            cap,
            ..Settle::ACTION
        };
        let s = self.phones.settle(self.phone, &self.mark, how);
        let mut said = json!({
            "settled": s.quiet,
            "waitedMs": s.waited.as_millis() as u64,
            "captures": 1,
            "quietMs": quiet.as_millis() as u64,
            "timeoutMs": cap.as_millis() as u64,
        });
        let after = if s.quiet { self.look().ok() } else { None };
        match &after {
            None => {
                said["settled"] = json!(false);
                said["hint"] =
                    json!("The screen was still moving. Take a snapshot (snapshot -i) to see it.");
            }
            Some(s) => {
                let diff = screen::diff(before, &s.elements);
                if diff["summary"]["additions"] == 0 {
                    // nothing new to act on: name what is still there
                    let rest = s.elements.iter().filter(|e| {
                        !matches!(
                            e.role.as_str(),
                            "text" | "heading" | "image" | "element" | "key"
                        )
                    });
                    let tail: Vec<Value> = rest
                        .take(20)
                        .map(|e| json!({ "ref": e.reference, "role": screen::roles(e)[0], "label": screen::text(e) }))
                        .collect();
                    said["tail"] = json!(tail);
                }
                said["diff"] = diff;
                said["refsGeneration"] = json!(self.keep(s));
            }
        }
        Ok((said, after))
    }

    /// The reply to an action on `aim`.
    fn touched(&mut self, aim: &Aim, did: &str) -> Result<Value, Fail> {
        let (x, y) = aim.whole();
        let mut out = aim.by.clone();
        out["x"] = json!(x);
        out["y"] = json!(y);
        out["message"] = match aim.by.get("ref").and_then(Value::as_str) {
            Some(r) => json!(format!("{did} @{r} ({x}, {y})")),
            None => json!(format!("{did} ({x}, {y})")),
        };
        self.done(out)
    }

    fn tap(&mut self, aim: &Aim, hold_ms: u64) -> Result<(), Fail> {
        self.act(Act::Tap {
            at: aim.at,
            role: aim.role(),
            orientation: aim.orientation.clone(),
            hold_ms,
        })?;
        Ok(())
    }

    fn press(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call.only(&[
            settle,
            quiet,
            timeout,
            "count",
            "doubleTap",
            "holdMs",
            "intervalMs",
            "label",
            "verify",
        ])?;
        let double = self.call.flag("doubleTap").is_some();
        let times = self.call.number("count")?.unwrap_or(1.0) as usize;
        if !(1..=200).contains(&times) {
            return Err(Fail::args("count is 1 to 200"));
        }
        let hold = self.call.millis("holdMs", 0)?.as_millis() as u64;
        let gap = self.call.millis("intervalMs", 0)?;
        let aim = self.aim(&self.call.words())?;
        self.before()?;
        for i in 0..times {
            if i > 0 {
                self.pause(gap)?;
            }
            self.tap(&aim, hold)?;
            if double {
                // iOS takes two taps within about a third of a second as one double tap
                std::thread::sleep(Duration::from_millis(60));
                self.tap(&aim, hold)?;
            }
        }
        self.touched(&aim, "Tapped")
    }

    fn longpress(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call
            .only(&[settle, quiet, timeout, "durationMs", "label"])?;
        let mut words = self.call.words();
        // the time comes last among the words, and once more as an option
        let mut ms = None;
        if words.len() > 2 || point(&words).is_none() {
            ms = words.last().and_then(|w| w.parse::<f64>().ok());
            words.truncate(words.len() - usize::from(ms.is_some()));
        }
        let ms = self.call.number("durationMs")?.or(ms).unwrap_or(800.0);
        let aim = self.aim(&words)?;
        self.before()?;
        self.tap(&aim, (ms as u64).clamp(300, 30_000))?;
        self.touched(&aim, "Long pressed")
    }

    fn fill(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call
            .only(&[settle, quiet, timeout, "delayMs", "verify"])?;
        let words = self.call.words();
        let Some((text, target)) = words.split_last().filter(|(_, t)| !t.is_empty()) else {
            return Err(Fail::args(
                "fill takes a field (@ref, selector, or x y) and its text",
            ));
        };
        let aim = self.aim(target)?;
        self.before()?;
        self.fill_in(&aim, text)?;
        let mut out = self.touched(&aim, "Filled")?;
        out["text"] = json!(text);
        out["message"] = json!(format!("Filled {}", chars(text)));
        Ok(out)
    }

    fn fill_in(&mut self, aim: &Aim, text: &str) -> Result<(), Fail> {
        let slow = self.call.number("delayMs")?.is_some_and(|n| n > 0.0);
        self.act(Act::Fill {
            at: aim.at,
            what: aim
                .element
                .as_ref()
                .map_or_else(|| format!("{:?}", aim.whole()), screen::line),
            role: aim.role(),
            text: if slow { "" } else { text }.into(),
        })?;
        if slow {
            self.keys(text)?;
        }
        Ok(())
    }

    /// Types into the field that has the focus: at once, or with --delay-ms a character at a time. Returns whether the
    /// app named no such field, and the text went to whatever takes key presses.
    fn keys(&mut self, text: &str) -> Result<bool, Fail> {
        let loose = |said: String| said.ends_with("as key presses");
        let gap = self.call.millis("delayMs", 0)?;
        if gap.is_zero() {
            return Ok(loose(self.act(Act::Type(text.into()))?));
        }
        let mut any = false;
        for c in text.chars() {
            any |= loose(self.act(Act::Type(c.into()))?);
            self.pause(gap)?;
        }
        Ok(any)
    }

    fn type_text(&mut self) -> Result<Value, Fail> {
        self.call.only(&["delayMs"])?;
        let text = self.call.words.join(" ");
        if text.is_empty() {
            return Err(Fail::args("type takes the text to type"));
        }
        let mut message = format!("Typed {}", chars(&text));
        if self.keys(&text)? {
            message.push_str(
                " as key presses, since the app named no field that has the focus: take a snapshot to see where they went",
            );
        }
        Ok(json!({
            "text": text,
            "delayMs": self.call.millis("delayMs", 0)?.as_millis() as u64,
            "message": message,
        }))
    }

    fn focus(&mut self) -> Result<Value, Fail> {
        self.call.only(&[])?;
        let mut aim = self.aim(&self.call.words())?;
        // (a field gets the focus a moment after the tap; typing before that goes elsewhere)
        aim.element.get_or_insert_with(|| Element {
            role: "textfield".into(),
            ..blank()
        });
        self.tap(&aim, 0)?;
        self.touched(&aim, "Focused")
    }

    /// Moves the screen's content by `share` of its height (or width), in as many goes as that takes.
    fn move_by(&mut self, direction: &'static str, share: f64) -> Result<(), Fail> {
        let goes = (share / (2.0 * SCROLL_UNIT)).ceil().clamp(1.0, 20.0);
        for _ in 0..goes as usize {
            self.act(Act::Scroll {
                direction,
                amount: share / goes / SCROLL_UNIT,
            })?;
        }
        Ok(())
    }

    fn scroll(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call
            .only(&[settle, quiet, timeout, "pixels", "until", "maxPasses"])?;
        let words = self.call.words();
        let (direction, edge) = match words.first() {
            Some(&"up") => ("up", None),
            Some(&"down") => ("down", None),
            Some(&"left") => ("left", None),
            Some(&"right") => ("right", None),
            Some(&"top") => ("up", Some("top")),
            Some(&"bottom") => ("down", Some("bottom")),
            Some(&"refresh") => return self.refresh(),
            _ => {
                return Err(Fail::args(
                    "scroll takes up, down, left, right, top, bottom or refresh",
                ));
            }
        };
        let amount = match words.get(1) {
            None => None,
            Some(w) => Some(w.parse::<f64>().ok().filter(|n| *n > 0.0).ok_or_else(|| {
                Fail::args(format!(
                    "{w} is not an amount: a share of the screen, as 0.5"
                ))
            })?),
        };
        let share = match (amount, self.call.number("pixels")?) {
            (Some(_), Some(_)) => return Err(Fail::args("Give an amount or --pixels, not both")),
            (Some(a), None) => a,
            (None, Some(px)) => {
                let (w, h) = self.phones.size(self.phone, None)?;
                px / if matches!(direction, "up" | "down") {
                    h
                } else {
                    w
                }
            }
            (None, None) => SCROLL,
        }
        .min(SCROLL_MOST);
        let mut out = json!({ "direction": direction });
        self.before()?;
        match (self.call.text("until").map(str::to_string), edge) {
            (Some(until), None) => {
                let passes = self.scroll_until(direction, share, &until)?;
                out["until"] = json!(until);
                out["passes"] = json!(passes);
                out["message"] = json!(format!("Scrolled {direction} until {until} was visible"));
            }
            (Some(_), Some(_)) => {
                return Err(Fail::args(
                    "--until goes with a direction, not with top or bottom",
                ));
            }
            (None, Some(edge)) => {
                let passes = self.scroll_to(direction, edge)?;
                out["edge"] = json!(edge);
                out["passes"] = json!(passes);
                out["message"] = json!(format!("Scrolled to {edge}"));
            }
            (None, None) => {
                self.move_by(direction, share)?;
                out["amount"] = json!(share);
                out["message"] = json!(format!("Scrolled {direction}"));
            }
        }
        self.done(out)
    }

    /// Scrolls once and returns the screen after it, or None when nothing on it moved.
    fn pass(
        &mut self,
        direction: &'static str,
        share: f64,
        was: &Snapshot,
    ) -> Result<Option<Snapshot>, Fail> {
        self.move_by(direction, share)?;
        let now = self.look()?;
        let places = |s: &Snapshot| -> Vec<(String, [i64; 2])> {
            let at = |e: &Element| [e.frame[0].round() as i64, e.frame[1].round() as i64];
            s.elements
                .iter()
                .map(|e| (screen::describe(e), at(e)))
                .collect()
        };
        Ok((places(&now) != places(was)).then_some(now))
    }

    fn scroll_to(&mut self, direction: &'static str, edge: &str) -> Result<usize, Fail> {
        let mut was = self.look()?;
        for pass in 0..PASSES {
            match self.pass(direction, 2.0 * SCROLL_UNIT, &was)? {
                None => return Ok(pass + 1),
                Some(now) => was = now,
            }
        }
        Err(Fail::new(
            "COMMAND_FAILED",
            format!("scroll {edge} did not reach the end in {PASSES} passes"),
        )
        .with("reason", "scroll_edge_pass_limit")
        .with("passes", PASSES))
    }

    fn scroll_until(
        &mut self,
        direction: &'static str,
        share: f64,
        until: &str,
    ) -> Result<usize, Fail> {
        let selector = Selector::parse(until)?;
        let most = match self.call.number("maxPasses")?.unwrap_or(PASSES as f64) as usize {
            n @ 1..=50 => n,
            _ => return Err(Fail::args("maxPasses is 1 to 50")),
        };
        let no = |reason: &str, passes: usize, why: &str| {
            let why = format!("scroll {direction} {why} before {until} was visible");
            Err(Fail::new("COMMAND_FAILED", why)
                .with("reason", reason)
                .with("selector", until)
                .with("direction", direction)
                .with("passes", passes))
        };
        let mut was = self.look()?;
        for pass in 0..=most {
            if !selector.matches(&was.elements).is_empty() {
                return Ok(pass);
            }
            if pass == most {
                break;
            }
            match self.pass(direction, share, &was)? {
                Some(now) => was = now,
                None if pass == 0 => return no("scroll_until_no_progress", 1, "moved nothing"),
                None => return no("scroll_until_edge_reached", pass + 1, "reached the end"),
            }
        }
        no("scroll_until_pass_limit", most, "used all its passes")
    }

    /// Pulls the content down slowly, as a person does to refresh it.
    fn refresh(&mut self) -> Result<Value, Fail> {
        self.before()?;
        let (w, h) = self.phones.size(self.phone, None)?;
        self.act(Act::Swipe {
            from: (w / 2.0, h * 0.3),
            to: (w / 2.0, h * 0.7),
            ms: 1200,
        })?;
        self.done(json!({
            "direction": "refresh",
            "message": "Pulled to refresh",
        }))
    }

    fn swipe(&mut self) -> Result<Value, Fail> {
        // (the client gives the options twice, in `input` and as flags)
        let [settle, quiet, timeout] = SETTLE;
        self.call
            .only(&[settle, quiet, timeout, "count", "pauseMs", "pattern"])?;
        let input = &self.call.input;
        let (Some(from), Some(to)) = (xy(&input["from"]), xy(&input["to"])) else {
            return Err(Fail::args("swipe takes two points: x1 y1 x2 y2"));
        };
        let count = input["count"].as_u64().unwrap_or(1).clamp(1, 200);
        let gap = Duration::from_millis(input["pauseMs"].as_u64().unwrap_or(0).min(10_000));
        let turns = match input["pattern"].as_str() {
            None | Some("one-way") => false,
            Some("ping-pong") => true,
            Some(p) => return Err(Fail::missing(format!("agent-sim has no swipe pattern {p}"))),
        };
        self.on_screen(&[from, to])?;
        self.before()?;
        for i in 0..count {
            if i > 0 {
                self.pause(gap)?;
            }
            let (from, to) = if turns && i % 2 == 1 {
                (to, from)
            } else {
                (from, to)
            };
            self.act(Act::Swipe { from, to, ms: 250 })?;
        }
        self.done(json!({ "count": count, "message": "Swiped" }))
    }

    fn gesture(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call.only(&[settle, quiet, timeout, "durationMs"])?;
        let input = &self.call.input;
        let kind = input["kind"].as_str().unwrap_or_default();
        let known: &[&str] = match kind {
            "pan" => &["kind", "origin", "delta", "durationMs"],
            "fling" => &["kind", "origin", "direction", "distance"],
            "swipe" => &["kind", "preset"],
            "pinch" => &["kind", "origin", "element", "scale"],
            _ => {
                return Err(
                    Fail::missing(format!("agent-sim has no gesture \"{kind}\""))
                        .hint("It has pan, fling, swipe and pinch."),
                );
            }
        };
        let strange = input.as_object().into_iter().flatten();
        if let Some((k, _)) = strange
            .into_iter()
            .find(|(k, v)| !known.contains(&k.as_str()) && !v.is_null())
        {
            return Err(Fail::missing(format!(
                "agent-sim does not have the option {k} of gesture {kind}"
            )));
        }
        let (w, h) = self.phones.size(self.phone, None)?;
        let origin = match input["element"].as_str() {
            Some(e) => self.aim(&[e])?.at,
            None => xy(&input["origin"]).unwrap_or((w / 2.0, h / 2.0)),
        };
        self.before()?;
        let drag = |from: (f64, f64), to: (f64, f64), ms: u64| Act::Swipe { from, to, ms };
        let act = match kind {
            "pan" => {
                let Some((dx, dy)) = xy(&input["delta"]) else {
                    return Err(Fail::args(
                        "gesture pan takes a point and how far to go from it",
                    ));
                };
                let ms = input["durationMs"]
                    .as_u64()
                    .unwrap_or(500)
                    .clamp(50, 10_000);
                let to = (origin.0 + dx, origin.1 + dy);
                self.on_screen(&[origin, to])?;
                drag(origin, to, ms)
            }
            "fling" => {
                let far = input["distance"].as_f64().unwrap_or(FLING);
                let (dx, dy) = match input["direction"].as_str() {
                    Some("up") => (0.0, -far),
                    Some("down") => (0.0, far),
                    Some("left") => (-far, 0.0),
                    Some("right") => (far, 0.0),
                    _ => return Err(Fail::args("gesture fling takes up, down, left or right")),
                };
                let to = (origin.0 + dx, origin.1 + dy);
                self.on_screen(&[origin, to])?;
                drag(origin, to, 100)
            }
            "swipe" => {
                let y = h / 2.0;
                match input["preset"].as_str() {
                    Some("left") => drag((w * 0.85, y), (w * 0.15, y), 250),
                    Some("right") => drag((w * 0.15, y), (w * 0.85, y), 250),
                    // from the very edge, which iOS takes as a gesture of its own. The name says where to: the one to
                    // the right starts at the left edge, and goes back
                    Some("left-edge") => drag((w - 1.0, y), (w * 0.15, y), 250),
                    Some("right-edge") => drag((1.0, y), (w * 0.85, y), 250),
                    p => {
                        return Err(Fail::missing(format!(
                            "agent-sim has no swipe {}",
                            p.unwrap_or("without a name")
                        )));
                    }
                }
            }
            _ => {
                let Some(scale) = input["scale"].as_f64().filter(|s| *s > 0.0) else {
                    return Err(Fail::args("gesture pinch takes a scale above 0"));
                };
                // the fingers' distance changes by `scale`, as far as the screen's width lets them
                let wide = (origin.0.min(w - origin.0) - 1.0).min(w * 0.4);
                let (from, to) = if scale >= 1.0 {
                    (wide / scale, wide)
                } else {
                    (wide, wide * scale)
                };
                Act::Pinch {
                    at: origin,
                    from,
                    to,
                }
            }
        };
        self.act(act)?;
        self.done(json!({ "kind": kind, "message": format!("Did gesture {kind}") }))
    }

    /// Goes back as a person does: with the bar's back button, else with the swipe from the left edge.
    fn back(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call.only(&[settle, quiet, timeout, "backMode"])?;
        let mode = self.call.text("backMode").unwrap_or("in-app").to_string();
        let was = self.look()?;
        // UIKit gives a navigation bar's back button this id
        let mut buttons = was
            .elements
            .iter()
            .filter(|e| e.id.as_deref() == Some("BackButton"));
        let button = match (buttons.next(), buttons.next()) {
            (Some(b), None) if mode != "system" => Some(b.tap_point()),
            _ => None,
        };
        self.seen = Some(was.elements.clone());
        match button {
            Some(at) => {
                self.act(Act::Tap {
                    at,
                    role: "button".into(),
                    orientation: was.orientation.clone(),
                    hold_ms: 0,
                })?;
            }
            None => {
                let (w, h) = self.phones.size(self.phone, was.orientation.as_deref())?;
                self.act(Act::Swipe {
                    from: (1.0, h / 2.0),
                    to: (w * 0.85, h / 2.0),
                    ms: 250,
                })?;
                let now = self.look()?;
                if was.app == now.app
                    && screen::nodes(&was.elements) == screen::nodes(&now.elements)
                {
                    return Err(Fail::new("COMMAND_FAILED", "The back swipe changed nothing")
                        .with("reason", "back_swipe_no_change")
                        .hint("Press the screen's own back or close control: snapshot -i has its ref."));
                }
            }
        }
        self.done(json!({ "action": "back", "mode": mode, "message": "Back" }))
    }

    /// The commands that press something on the phone rather than on its screen.
    fn button(&mut self) -> Result<Value, Fail> {
        let command = self.call.command.as_str();
        let [settle, quiet, timeout] = SETTLE;
        self.call.only(&[settle, quiet, timeout])?;
        let words = self.call.words();
        let mut then: Option<Outcome> = None;
        let (act, out) = match (command, &words[..]) {
            ("home", []) => (
                Act::Press("home"),
                json!({ "action": "home", "message": "Home" }),
            ),
            ("app-switcher", []) => {
                // two presses of the home button, one right after the other
                self.before()?;
                self.act(Act::Press("home"))?;
                std::thread::sleep(Duration::from_millis(60));
                then = Some((|s| s.switcher, PATIENCE, "The app switcher did not open"));
                (
                    Act::Press("home"),
                    json!({ "action": "app-switcher", "message": "Opened app switcher" }),
                )
            }
            ("orientation", [to]) => {
                let turned = match *to {
                    "portrait" => "portrait",
                    "portrait-upside-down" => "portraitUpsideDown",
                    "landscape-left" => "landscapeLeft",
                    "landscape-right" => "landscapeRight",
                    _ => {
                        return Err(Fail::args(format!(
                            "{to}: use portrait, portrait-upside-down, landscape-left or landscape-right"
                        )));
                    }
                };
                (
                    Act::Rotate(turned),
                    json!({ "action": command, "orientation": to, "message": format!("Rotated to {to}") }),
                )
            }
            ("keyboard", ["enter" | "return"]) => (
                Act::Key("return".into()),
                json!({ "platform": "ios", "action": "enter", "message": "Keyboard enter pressed" }),
            ),
            ("keyboard", ["dismiss"]) => {
                // (as agent-device answers on an iPhone, whose keyboard has no key for it)
                return Err(Fail::missing("agent-sim cannot put the keyboard away")
                    .with("reason", "keyboard_dismiss_unavailable")
                    .hint(
                        "Press what ends editing in the app, `keyboard enter`, or drag the content down: gesture pan 200 200 0 300 400.",
                    ));
            }
            ("keyboard", ["press", key]) => {
                if crate::cmd::key_usage_named(key).is_none() {
                    return Err(Fail::missing(format!(
                        "agent-sim's keyboard has no key {key}"
                    )));
                }
                (
                    Act::Key(key.to_string()),
                    json!({ "platform": "ios", "action": "press", "key": key, "message": "Keyboard key pressed" }),
                )
            }
            ("hardware-button", [name]) => {
                let button = match *name {
                    "volume-up" => "volup",
                    "volume-down" => "voldown",
                    "power" => {
                        if !self.look()?.locked {
                            then = Some((|s| s.locked, LOCKING, "The phone did not lock"));
                        }
                        "lock"
                    }
                    _ => {
                        return Err(Fail::missing(format!(
                            "agent-sim's phone has no button {name}"
                        ))
                        .hint("It has volume-up, volume-down and power."));
                    }
                };
                (
                    Act::Press(button),
                    json!({ "action": command, "button": name, "message": format!("Pressed hardware button {name}") }),
                )
            }
            ("lock-screen", [to @ ("status" | "lock" | "unlock")]) => {
                let locked = self.look()?.locked;
                let (state, message) = match *to {
                    "status" if locked => ("locked", "The screen is locked"),
                    "status" => ("unlocked", "The screen is unlocked"),
                    "lock" => ("locked", "Locked the screen"),
                    _ => ("unlocked", "Unlocked the screen"),
                };
                let out = json!({ "action": command, "state": state, "message": message });
                match *to {
                    "lock" if !locked => {
                        then = Some((|s| s.locked, LOCKING, "The phone did not lock"));
                        (Act::Press("lock"), out)
                    }
                    "unlock" if locked => (Act::Press("unlock"), out),
                    _ => return Ok(out),
                }
            }
            _ => {
                return Err(Fail::missing(format!(
                    "agent-sim does not serve \"{command} {}\"",
                    words.join(" ")
                )));
            }
        };
        self.before()?;
        self.act(act)?;
        if command == "home" {
            std::thread::sleep(DOUBLE_PRESS);
        }
        if let Some((shown, most, why)) = then {
            // the lock screen comes a while after its button was pressed, and until then the phone says that it is not
            // locked: an `unlock` that came at once would do nothing, and leave it locked
            if !self.until(most.as_millis() as f64, true, shown)?.0 {
                return Err(Fail::new("COMMAND_FAILED", why));
            }
        }
        self.done(out)
    }

    fn clipboard(&mut self) -> Result<Value, Fail> {
        self.call.only(&[])?;
        match &self.call.words()[..] {
            ["read"] => Ok(json!({ "action": "read", "text": self.phones.clipboard(self.phone)? })),
            ["write", text @ ..] if !text.is_empty() => {
                let text = text.join(" ");
                let long = text.chars().count();
                // (the screen stays as it is, and so do its refs)
                self.phones.act(self.phone, &Act::Clipboard(text))?;
                Ok(json!({ "action": "write", "textLength": long, "message": "Clipboard updated" }))
            }
            _ => Err(Fail::args("clipboard takes read, or write and a text")),
        }
    }

    fn appstate(&mut self) -> Result<Value, Fail> {
        self.call.only(&[])?;
        let Some(app) = self.state.app.clone() else {
            return Err(Fail::args("The session has no app: open one first"));
        };
        let s = self.look()?;
        let front = s.app.as_ref() == Some(&app) && !s.locked;
        let name = self.name_of(&app);
        let mut out = json!({
            "platform": "ios",
            "appName": name,
            "appBundleId": app,
            "source": "session",
            "surface": "app",
        });
        if front {
            // whether one that is not in front still runs, the screen does not say
            out["source"] = json!("runner");
            out["state"] = json!("runningForeground");
        }
        Ok(out)
    }

    /// Looks at the screen until what `there` looks for is on it (with `want` false: no longer is), or the time is up.
    /// Returns whether it came to that, how long and how often it looked, and the last screen.
    fn until(
        &mut self,
        ms: f64,
        want: bool,
        there: impl Fn(&Snapshot) -> bool,
    ) -> Result<(bool, Value, Snapshot), Fail> {
        let limit = Duration::from_millis(ms as u64);
        let start = Instant::now();
        let mut captures = 0;
        // when it last saw a screen that lacks nothing
        let mut sure = start;
        loop {
            let s = self.glance()?;
            if !self.unsure(&s, Duration::ZERO) {
                sure = Instant::now();
            }
            captures += 1;
            let waited = start.elapsed();
            let said = json!({
                "waitedMs": waited.as_millis() as u64,
                "captures": captures,
                "nodeCount": s.elements.len(),
            });
            let done = there(&s) == want && (want || !self.unsure(&s, sure.elapsed()));
            if done || waited >= limit {
                return Ok((done, said, s));
            }
            self.pause(POLL.min(limit - waited))?;
        }
    }

    fn wait(&mut self) -> Result<Value, Fail> {
        // (what it waits for and how long is in the words; the client repeats the time as an option)
        self.call.only(&["timeoutMs", "durationMs"])?;
        let words = self.call.words();
        let ms = |w: &str| w.parse::<f64>().ok().filter(|n| *n >= 0.0);
        let budget = self.call.number("timeoutMs")?;
        // a number at the end is how long to wait at most
        let (what, last) = match words.split_last() {
            Some((w, rest)) if !rest.is_empty() && ms(w).is_some() => (rest, ms(w)),
            _ => (&words[..], None),
        };
        let most = last.or(budget).unwrap_or(WAIT_MS);
        let failed = |reason: &str, message: String, said: &Value| {
            let mut f = Fail::new("COMMAND_FAILED", message)
                .with("reason", reason)
                .with("timeoutMs", most);
            for k in ["waitedMs", "captures"] {
                f = f.with(k, said[k].clone());
            }
            f
        };
        match what {
            [] => Err(Fail::args(
                "wait takes a time, `text TEXT`, `stable`, `absent SELECTOR`, a ref or a selector",
            )),
            [t] if last.is_none() && ms(t).is_some() => {
                let long = Duration::from_millis(ms(t).unwrap_or_default() as u64);
                self.pause(long)?;
                Ok(json!({ "waitedMs": long.as_millis() as u64 }))
            }
            ["stable"] | ["stable", _] => {
                // `stable QUIET TIMEOUT`, or either alone
                let quiet = match what {
                    [_, q] => ms(q).ok_or_else(|| Fail::args(format!("{q} is not a time")))?,
                    _ if budget.is_none() => last.unwrap_or(500.0),
                    _ => 500.0,
                };
                let cap = match what {
                    [_, _] => most,
                    _ => budget.unwrap_or(WAIT_MS),
                };
                // what was done before this may not have begun to show yet
                let start = Instant::now();
                self.phones.rest(self.phone);
                let quiet = Duration::from_millis(quiet as u64);
                let how = Settle {
                    react: quiet,
                    quiet,
                    min: Duration::ZERO,
                    cap: Duration::from_millis(cap as u64),
                };
                let s = self.phones.settle(self.phone, &None, how);
                let said = json!({ "waitedMs": start.elapsed().as_millis() as u64, "captures": 1 });
                if s.quiet {
                    Ok(said)
                } else {
                    let message = "wait timed out waiting for a stable UI".to_string();
                    Err(failed("wait_stable_timeout", message, &said))
                }
            }
            ["absent", selector @ ..] if !selector.is_empty() => {
                let selector = Selector::parse(&selector.join(" "))?;
                let there = |s: &Snapshot| !selector.matches(&s.elements).is_empty();
                let (done, mut said, s) = self.until(most, false, there)?;
                if !done {
                    let why = match selector.matches(&s.elements).len() {
                        0 if silent(&s) => "the app does not answer".into(),
                        0 => "the app in front shows nothing yet".into(),
                        n => format!("{n} still there"),
                    };
                    let message = format!(
                        "wait absent timed out for selector {}: {why}",
                        selector.text
                    );
                    return Err(failed("wait_target_present", message, &said));
                }
                said["selector"] = json!(selector.text);
                Ok(said)
            }
            [r] if r.starts_with('@') => {
                let Some(frame) = &self.state.frame else {
                    return Err(Fail::args("No snapshot in session. Run snapshot first."));
                };
                let text = select::text(frame.element(r, true)?).to_string();
                if text.is_empty() {
                    return Err(Fail::args(format!("{r} has no text to wait for")));
                }
                self.wait_text(&text, most, &failed)
            }
            ["text", text @ ..] if !text.is_empty() => {
                self.wait_text(&text.join(" "), most, &failed)
            }
            other => {
                let joined = other.join(" ");
                let selector = match Selector::parse(&joined) {
                    Ok(s) => s,
                    // one that names a thing agent-sim cannot tell is still a selector
                    Err(f) if f.code != "INVALID_ARGS" => return Err(f),
                    Err(_) => return self.wait_text(&joined, most, &failed),
                };
                let there = |s: &Snapshot| !selector.matches(&s.elements).is_empty();
                let (done, mut said, _) = self.until(most, true, there)?;
                if !done {
                    let message = format!("wait timed out for selector: {}", selector.text);
                    return Err(failed("wait_target_absent", message, &said));
                }
                said["selector"] = json!(selector.text);
                Ok(said)
            }
        }
    }

    fn wait_text(
        &mut self,
        text: &str,
        ms: f64,
        failed: &dyn Fn(&str, String, &Value) -> Fail,
    ) -> Result<Value, Fail> {
        let (done, mut said, _) = self.until(ms, true, |s| select::shows(&s.elements, text))?;
        if !done {
            let message = format!("wait timed out for text: {text}");
            return Err(failed("wait_target_absent", message, &said));
        }
        said["text"] = json!(text);
        Ok(said)
    }

    fn is(&mut self) -> Result<Value, Fail> {
        self.call.only(&[])?;
        let words = self.call.words();
        let (Some(&predicate), true) = (words.first(), words.len() > 1) else {
            return Err(Fail::args("is takes a predicate and a selector"));
        };
        let (expression, expected) = match (predicate, &words[1..]) {
            ("text", [rest @ .., t]) if !rest.is_empty() => (rest.join(" "), Some(*t)),
            ("text", _) => return Err(Fail::args("is text takes a selector and the text")),
            (_, rest) => (rest.join(" "), None),
        };
        let selector = Selector::parse(&expression)?;
        let s = self.look()?;
        let any = !selector.matches(&s.elements).is_empty();
        if !any && silent(&s) {
            return Err(no_answer());
        }
        let mut text = None;
        // a snapshot lists what is on the screen and not covered, and nothing else
        let pass = match predicate {
            "exists" => any,
            "visible" => selector.one(&s.elements)?.is_some(),
            "absent" | "hidden" => !any,
            "text" | "selected" | "editable" | "enabled" => {
                let e = selector
                    .one(&s.elements)?
                    .ok_or_else(|| no_match(&selector.text))?;
                let has = |state: &str| e.states.iter().any(|s| s == state);
                match predicate {
                    "selected" => has("selected"),
                    "enabled" => !has("disabled"),
                    "editable" => select::editable(e),
                    _ => {
                        text = Some(select::text(e).to_string());
                        text.as_deref() == expected
                    }
                }
            }
            _ => {
                return Err(Fail::missing(format!(
                    "agent-sim's snapshot does not say whether an element is \"{predicate}\""
                )));
            }
        };
        if !pass {
            let mut why = format!("is {predicate} failed for selector {}", selector.text);
            if let (Some(is), Some(want)) = (&text, expected) {
                why.push_str(&format!(": expected \"{want}\", found \"{is}\""));
            }
            return Err(Fail::new("COMMAND_FAILED", why)
                .with("reason", "predicate_failed")
                .with("predicate", predicate)
                .with("selector", selector.text));
        }
        let mut out = json!({ "predicate": predicate, "pass": true, "selector": selector.text });
        if let Some(t) = text {
            out["text"] = json!(t);
        }
        Ok(out)
    }

    fn get(&mut self) -> Result<Value, Fail> {
        self.call.only(&[])?;
        let words = self.call.words();
        let (what, target) = match &words[..] {
            [w @ ("text" | "attrs"), target @ ..] if !target.is_empty() => (*w, target),
            _ => {
                return Err(Fail::args(
                    "get takes text or attrs, and a ref or a selector",
                ));
            }
        };
        if let [r] = target {
            if r.starts_with('@') {
                let Some(frame) = &self.state.frame else {
                    return Err(Fail::args("No snapshot in session. Run snapshot first."));
                };
                let e = frame.element(r, true)?;
                let mut out = json!({ "ref": e.reference, "node": screen::node(0, e) });
                if what == "text" {
                    out["text"] = json!(screen::text(e));
                }
                if frame.stale {
                    out["warnings"] = json!([format!(
                        "{r} is as the last snapshot had it; the screen may differ"
                    )]);
                }
                return Ok(out);
            }
        }
        let aim = match self.aim(target) {
            Err(f) if what == "text" && f.code == "AMBIGUOUS_MATCH" => {
                return self.smallest(target).unwrap_or(Err(f));
            }
            aim => aim?,
        };
        let Some(e) = aim.element else {
            return Err(Fail::args("get takes a ref or a selector, not a point"));
        };
        // the reply names the element's ref: it has to be one of the session's
        if let Some(seen) = self.seen.take() {
            self.keep_these(seen, aim.orientation);
        }
        let mut out = aim.by;
        out["node"] = screen::node(0, &e);
        if what == "text" {
            out["text"] = json!(screen::text(&e));
        }
        Ok(out)
    }

    /// The text of the smallest of several elements a selector fits, which is the one agent-device reads. None when two
    /// are as small.
    fn smallest(&self, target: &[&str]) -> Option<Result<Value, Fail>> {
        let selector = Selector::parse(&target.join(" ")).ok()?;
        // (the refusal kept the screen it is about)
        let mut found = selector.matches(&self.state.frame.as_ref()?.elements);
        let size = |e: &Element| e.frame[2] * e.frame[3];
        found.sort_by(|a, b| size(a).total_cmp(&size(b)));
        let [e, next, ..] = found[..] else {
            return None;
        };
        (size(e) < size(next)).then(|| {
            Ok(json!({
                "targetKind": "selector",
                "selector": selector.text,
                "refLabel": e.label,
                "node": screen::node(0, e),
                "text": screen::text(e),
            }))
        })
    }

    fn find(&mut self) -> Result<Value, Fail> {
        let [settle, quiet, timeout] = SETTLE;
        self.call
            .only(&[settle, quiet, timeout, "delayMs", "findFirst", "findLast"])?;
        let words = self.call.words();
        let (locator, rest) = match &words[..] {
            [
                l @ ("any" | "text" | "label" | "value" | "role" | "id"),
                rest @ ..,
            ] if !rest.is_empty() => (*l, rest),
            all => ("any", all),
        };
        let Some((query, rest)) = rest.split_first() else {
            return Err(Fail::args(
                "find takes a text, and what to do with what it finds",
            ));
        };
        let action = rest.first().copied().unwrap_or("click");
        let ms = rest.get(1).and_then(|w| w.parse::<f64>().ok());
        // a selector does as well as a text
        let selector = match locator == "any" && (query.contains('=') || query.contains("||")) {
            true => match Selector::parse(query) {
                Err(f) if f.code != "INVALID_ARGS" => return Err(f),
                parsed => parsed.ok(),
            },
            false => None,
        };
        let named = |s: &Snapshot| -> Vec<Element> {
            let found = match &selector {
                Some(selector) => selector.matches(&s.elements),
                None => select::find(&s.elements, locator, query),
            };
            found.into_iter().cloned().collect()
        };
        let there = |s: &Snapshot| !named(s).is_empty();
        let (done, said, s) = match action {
            "exists" | "list" => {
                let s = self.look()?;
                (there(&s), json!({ "waitedMs": 0 }), s)
            }
            "wait" => {
                let limit = ms.or(self.call.number("timeoutMs")?).unwrap_or(WAIT_MS);
                self.until(limit, true, there)?
            }
            _ => self.until(PATIENCE.as_millis() as f64, true, there)?,
        };
        if !done && silent(&s) {
            return Err(no_answer());
        }
        if !done && action != "list" {
            return Err(Fail::new(
                "COMMAND_FAILED",
                format!("find did not match {locator} \"{query}\""),
            )
            .with("reason", "selector_not_found")
            .with("waitedMs", said["waitedMs"].clone()));
        }
        let mut found = named(&s);
        // the reply names refs: they have to be the session's
        let generation = self.keep(&s);
        match action {
            "exists" | "wait" => {
                return Ok(json!({ "found": true, "waitedMs": said["waitedMs"] }));
            }
            "list" => {
                let all: Vec<Value> = found
                    .iter()
                    .map(|e| json!({ "ref": format!("@{}", e.reference), "node": screen::node(0, e) }))
                    .collect();
                return Ok(json!({ "matches": all, "refsGeneration": generation }));
            }
            _ => {}
        }
        if self.call.flag("findFirst").is_some() {
            found.truncate(1);
        } else if self.call.flag("findLast").is_some() {
            found.drain(..found.len() - 1);
        }
        let e = match &found[..] {
            [e] => e.clone(),
            many => {
                return Err(Fail::new(
                    "AMBIGUOUS_MATCH",
                    format!(
                        "find matched {} elements for {locator} \"{query}\". Use a more specific locator or selector.",
                        many.len()
                    ),
                )
                .hint("Use a ref of these, or --first or --last.")
                .with("refsGeneration", generation)
                .candidates(&many.iter().collect::<Vec<_>>()));
            }
        };
        self.seen = Some(s.elements);
        let aim = Aim {
            at: e.tap_point(),
            orientation: s.orientation,
            by: json!({ "ref": e.reference, "locator": locator, "query": query }),
            element: Some(e.clone()),
        };
        match (action, rest.get(1..).unwrap_or_default()) {
            ("click", []) => {
                self.tap(&aim, 0)?;
                let mut out = self.touched(&aim, "Tapped")?;
                out["ref"] = json!(format!("@{}", e.reference));
                Ok(out)
            }
            ("focus", []) => {
                self.tap(&aim, 0)?;
                self.touched(&aim, "Focused")
            }
            ("get", [what @ ("text" | "attrs")]) => {
                let mut out =
                    json!({ "ref": format!("@{}", e.reference), "node": screen::node(0, &e) });
                if *what == "text" {
                    out["text"] = json!(screen::text(&e));
                }
                Ok(out)
            }
            (how @ ("fill" | "type"), text) if !text.is_empty() => {
                let text = text.join(" ");
                if how == "fill" {
                    self.fill_in(&aim, &text)?;
                } else {
                    self.tap(&aim, 0)?;
                    self.keys(&text)?;
                }
                let mut out = self.touched(&aim, "Filled")?;
                out["text"] = json!(text);
                Ok(out)
            }
            _ => Err(Fail::args(format!(
                "find cannot do \"{}\": use click, focus, fill TEXT, type TEXT, get text, get attrs, exists, wait or list",
                rest.join(" ")
            ))),
        }
    }
}

fn blank() -> Element {
    Element {
        reference: String::new(),
        role: String::new(),
        label: None,
        value: None,
        hint: None,
        id: None,
        states: Vec::new(),
        frame: [0.0; 4],
        point: None,
        owner: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::commands::tests::{call, login, screen, send, server};
    use super::super::phones::tests::Paper;
    use super::*;
    use std::sync::Arc;

    /// A session with the login screen in front, and then `next` after each thing done.
    fn open(next: Vec<Snapshot>) -> (Server, Arc<Paper>) {
        let (s, p) = server();
        send(&s, &call("open", &["Demo"], json!({ "snapshot": false }))).unwrap();
        p.done.lock().unwrap().clear();
        p.screens.lock().unwrap().extend(next);
        (s, p)
    }

    fn did(p: &Paper) -> Vec<Act> {
        std::mem::take(&mut p.done.lock().unwrap())
    }

    fn tap(at: (f64, f64), role: &str, hold_ms: u64) -> Act {
        Act::Tap {
            at,
            role: role.into(),
            orientation: None,
            hold_ms,
        }
    }

    fn reason(f: Fail) -> Value {
        assert_eq!(f.code, "COMMAND_FAILED", "{}", f.message);
        f.details["reason"].clone()
    }

    const NONE: Value = Value::Null;

    fn run(s: &Server, command: &str, words: &[&str], flags: Value) -> Result<Value, Fail> {
        send(s, &call(command, words, flags))
    }

    #[test]
    fn a_ref_is_good_until_something_is_done() {
        let (s, p) = open(vec![]);
        let f = run(&s, "press", &["@e4"], NONE).unwrap_err();
        assert_eq!(
            (f.code, f.message.contains("snapshot")),
            ("INVALID_ARGS", true)
        );
        let got = run(
            &s,
            "snapshot",
            &[],
            json!({ "snapshotInteractiveOnly": true }),
        )
        .unwrap();
        assert_eq!(got["nodes"].as_array().unwrap().len(), 4);
        assert_eq!(got["viewport"], json!({ "width": 400.0, "height": 800.0 }));
        assert_eq!(
            (&got["appName"], &got["refsGeneration"]),
            (&json!("Demo"), &json!(1))
        );
        let got = run(&s, "press", &["@e4-s1"], NONE).unwrap();
        assert_eq!(did(&p), [tap((200.0, 425.0), "button", 0)]);
        assert_eq!(got["message"], "Tapped @e4 (200, 425)");
        assert_eq!(got["refLabel"], "Sign in");
        assert_eq!(
            reason(run(&s, "press", &["@e4"], NONE).unwrap_err()),
            "ref_frame_expired"
        );
        assert!(did(&p).is_empty());
        // it can still be read, with a warning
        let got = run(&s, "get", &["text", "@e4"], NONE).unwrap();
        assert_eq!(got["text"], "Sign in");
        assert!(got["warnings"].is_array());
    }

    #[test]
    fn a_target_is_a_ref_a_selector_or_a_point() {
        let (s, p) = open(vec![]);
        let got = run(&s, "press", &["id=submit"], NONE).unwrap();
        assert_eq!(got["selector"], "id=submit");
        run(&s, "click", &["10", "20.5"], json!({ "holdMs": 200 })).unwrap();
        run(
            &s,
            "press",
            &["role=button", "label=\"Sign in\""],
            json!({ "count": 2 }),
        )
        .unwrap();
        run(&s, "press", &["id=submit"], json!({ "doubleTap": true })).unwrap();
        run(&s, "snapshot", &[], NONE).unwrap();
        // what the element is called may follow its ref
        let named = json!({ "label": "Sign in" });
        let got = run(&s, "press", &["@e4", "Sign in"], named).unwrap();
        assert_eq!(got["ref"], "e4");
        let at = (200.0, 425.0);
        assert_eq!(
            did(&p)[..2],
            [tap(at, "button", 0), tap((10.0, 20.5), "", 200)]
        );
        for words in [
            &[][..],
            &["10"],
            &["10", "-5"],
            &["401", "20"],
            &["Sign in"],
        ] {
            let f = run(&s, "press", words, NONE).unwrap_err();
            assert_eq!(f.code, "INVALID_ARGS", "{words:?}");
        }
        let f = run(&s, "press", &["id=nope"], NONE).unwrap_err();
        assert_eq!(reason(f), "selector_not_found");
        // several fit: they are named by refs that can be used right away
        let f = run(&s, "press", &["role=text-field"], NONE).unwrap_err();
        assert_eq!(f.code, "AMBIGUOUS_MATCH");
        assert_eq!(f.details["candidates"][1], "@e3 [text-field] \"Password\"");
        let r = format!("@e3-s{}", f.details["refsGeneration"]);
        assert!(did(&p).is_empty());
        run(&s, "press", &[&r], NONE).unwrap();
    }

    #[test]
    fn a_long_press_has_its_time_last_or_as_an_option() {
        let (s, p) = open(vec![]);
        let held = |words: &[&str], flags: Value| {
            run(&s, "snapshot", &[], NONE).unwrap();
            run(&s, "longpress", words, flags).unwrap();
            match did(&p)[..] {
                [Act::Tap { at, hold_ms, .. }] => (at, hold_ms),
                ref other => panic!("{other:?}"),
            }
        };
        let (button, there) = ((200.0, 425.0), (30.0, 40.0));
        assert_eq!(held(&["@e4"], NONE), (button, 800));
        assert_eq!(
            held(&["@e4", "700"], json!({ "durationMs": 700 })),
            (button, 700)
        );
        assert_eq!(held(&["id=submit", "900"], NONE), (button, 900));
        assert_eq!(held(&["30", "40"], NONE), (there, 800));
        assert_eq!(
            held(&["30", "40", "1200"], json!({ "durationMs": 1200 })),
            (there, 1200)
        );
        assert_eq!(
            held(&["30", "40"], json!({ "durationMs": 500 })),
            (there, 500)
        );
    }

    #[test]
    fn text_goes_into_a_field_whole_or_slowly() {
        let (s, p) = open(vec![]);
        let got = run(&s, "fill", &["id=email", "me@example.com"], NONE).unwrap();
        assert_eq!(
            (&got["text"], &got["message"]),
            (&json!("me@example.com"), &json!("Filled 14 chars"))
        );
        let filled = |text: &str| Act::Fill {
            at: (200.0, 225.0),
            what: "@e2 [text-field] \"Email\"".into(),
            role: "textfield".into(),
            text: text.into(),
        };
        assert_eq!(did(&p), [filled("me@example.com")]);
        run(&s, "fill", &["id=email", ""], NONE).unwrap();
        assert_eq!(did(&p), [filled("")]);
        run(&s, "fill", &["id=email", "ab"], json!({ "delayMs": 1 })).unwrap();
        let typed = |t: &str| Act::Type(t.into());
        assert_eq!(did(&p), [filled(""), typed("a"), typed("b")]);
        assert_eq!(
            run(&s, "type", &["hé"], NONE).unwrap()["message"],
            "Typed 2 chars"
        );
        assert_eq!(did(&p), [typed("hé")]);
        // what no field took is not said to be typed into one
        *p.says.lock().unwrap() = "typed 1 character as key presses".into();
        let got = run(&s, "type", &["a"], NONE).unwrap();
        assert!(got["message"].as_str().unwrap().contains("no field"));
        did(&p);
        run(&s, "focus", &["10", "20"], NONE).unwrap();
        assert_eq!(did(&p), [tap((10.0, 20.0), "textfield", 0)]);
        for words in [&[][..], &["only text"]] {
            assert_eq!(
                run(&s, "fill", words, NONE).unwrap_err().code,
                "INVALID_ARGS"
            );
        }
    }

    #[test]
    fn a_scroll_goes_as_far_as_it_is_told() {
        let (s, p) = open(vec![]);
        let amounts = |words: &[&str], flags: Value| -> Vec<i64> {
            run(&s, "scroll", words, flags).unwrap();
            did(&p)
                .iter()
                .map(|a| match a {
                    Act::Scroll { amount, .. } => (amount * SCROLL_UNIT * 800.0).round() as i64,
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        assert_eq!(amounts(&["down"], NONE), [520]);
        assert_eq!(amounts(&["down", "0.5"], NONE), [400]);
        // (as far as one goes on a Mac, whatever it is told)
        assert_eq!(amounts(&["up", "1.4"], NONE), [320, 320]);
        assert_eq!(amounts(&["up"], json!({ "pixels": 100 })), [100]);
        for (words, flags) in [
            (&["sideways"][..], NONE),
            (&["down", "much"], NONE),
            (&["down", "0.5"], json!({ "pixels": 10 })),
            (&["bottom"], json!({ "until": "id=x" })),
        ] {
            assert_eq!(
                run(&s, "scroll", words, flags).unwrap_err().code,
                "INVALID_ARGS"
            );
        }
    }

    #[test]
    fn a_scroll_ends_where_it_was_meant_to() {
        let page = |n: usize| screen(&[("button", &format!("Row {n}"), "")]);
        let until = json!({ "until": "label=\"Row 2\"" });
        let (s, p) = open(vec![page(1), page(2), page(3)]);
        let got = run(&s, "scroll", &["down"], until.clone()).unwrap();
        assert_eq!((&got["passes"], did(&p).len()), (&json!(2), 2));
        // already there
        assert_eq!(
            run(&s, "scroll", &["down"], until.clone()).unwrap()["passes"],
            0
        );
        let (s, _p) = open(vec![page(1), page(1)]);
        let f = run(&s, "scroll", &["down"], until.clone()).unwrap_err();
        assert_eq!(reason(f), "scroll_until_edge_reached");
        let f = run(&s, "scroll", &["down"], until.clone()).unwrap_err();
        assert_eq!(reason(f), "scroll_until_no_progress");
        let (s, _p) = open((3..9).map(page).collect());
        let mut few = until;
        few["maxPasses"] = json!(3);
        let f = run(&s, "scroll", &["down"], few).unwrap_err();
        assert_eq!(f.details["passes"], 3);
        assert_eq!(reason(f), "scroll_until_pass_limit");
        let got = run(&s, "scroll", &["bottom"], NONE).unwrap();
        assert_eq!(
            (&got["edge"], &got["passes"]),
            (&json!("bottom"), &json!(4))
        );
    }

    #[test]
    fn drags_and_pinches() {
        let (s, p) = open(vec![]);
        // the client gives the options twice: in the input and as flags
        let act = |command: &str, input: Value| {
            let mut flags = input.clone();
            for place in [
                "from",
                "to",
                "origin",
                "delta",
                "direction",
                "distance",
                "scale",
                "preset",
                "element",
            ] {
                flags.as_object_mut().unwrap().remove(place);
            }
            let mut c = call(command, &[], flags);
            c["input"] = input;
            send(&s, &c).map(|_| did(&p))
        };
        let drag = |from, to, ms| Act::Swipe { from, to, ms };
        let there = json!({ "from": { "x": 1, "y": 2 }, "to": { "x": 3, "y": 4 } });
        let mut twice = there.clone();
        twice["count"] = json!(2);
        twice["pattern"] = json!("ping-pong");
        assert_eq!(
            act("swipe", there).unwrap(),
            [drag((1.0, 2.0), (3.0, 4.0), 250)]
        );
        assert_eq!(
            act("swipe", twice).unwrap()[1],
            drag((3.0, 4.0), (1.0, 2.0), 250)
        );
        assert!(act("swipe", json!({})).is_err());
        let origin = json!({ "x": 200, "y": 400 });
        assert_eq!(
            act("gesture", json!({ "kind": "pan", "origin": origin, "delta": { "x": 0, "y": -100 }, "durationMs": 700 }))
                .unwrap(),
            [drag((200.0, 400.0), (200.0, 300.0), 700)]
        );
        let fling = |way: &str| json!({ "kind": "fling", "direction": way, "origin": origin });
        assert_eq!(
            act("gesture", fling("up")).unwrap(),
            [drag((200.0, 400.0), (200.0, 220.0), 100)]
        );
        // the name says where the finger goes, not where it starts
        let edge = |to: &str| json!({ "kind": "swipe", "preset": format!("{to}-edge") });
        assert_eq!(
            act("gesture", edge("left")).unwrap(),
            [drag((399.0, 400.0), (60.0, 400.0), 250)]
        );
        assert_eq!(
            act("gesture", edge("right")).unwrap(),
            [drag((1.0, 400.0), (340.0, 400.0), 250)]
        );
        // the phone would be touched at its edge instead
        let mut far = fling("down");
        far["distance"] = json!(500);
        for (command, input) in [
            ("gesture", far),
            (
                "gesture",
                json!({ "kind": "pan", "origin": origin, "delta": { "x": 201, "y": 0 } }),
            ),
            (
                "swipe",
                json!({ "from": { "x": 1, "y": 2 }, "to": { "x": 3, "y": 801 } }),
            ),
        ] {
            let f = act(command, input).unwrap_err();
            assert!(f.message.contains("outside the 400x800"), "{}", f.message);
            assert!(did(&p).is_empty());
        }
        assert_eq!(
            act("gesture", json!({ "kind": "pinch", "scale": 2 })).unwrap(),
            [Act::Pinch {
                at: (200.0, 400.0),
                from: 80.0,
                to: 160.0
            }]
        );
        let on = json!({ "kind": "pinch", "scale": 2, "element": "id=email" });
        assert!(
            matches!(act("gesture", on).unwrap()[..], [Act::Pinch { at, .. }] if at == (200.0, 225.0))
        );
        for input in [
            json!({ "kind": "rotate", "degrees": 9 }),
            json!({ "kind": "swipe", "preset": "split-view-left" }),
            json!({ "kind": "pan", "origin": origin, "delta": origin, "holdMs": 9 }),
        ] {
            assert_eq!(
                act("gesture", input).unwrap_err().code,
                "UNSUPPORTED_OPERATION"
            );
        }
    }

    #[test]
    fn back_takes_the_button_or_the_edge() {
        let deep = || {
            let mut s = screen(&[("button", "Settings", "BackButton")]);
            s.elements[0].frame = [8.0, 50.0, 90.0, 44.0];
            s
        };
        let (s, p) = open(vec![deep(), login()]);
        // no such button: the swipe, which here leads to a screen that has one
        assert_eq!(run(&s, "back", &[], NONE).unwrap()["message"], "Back");
        run(&s, "back", &[], NONE).unwrap();
        let edge = Act::Swipe {
            from: (1.0, 400.0),
            to: (340.0, 400.0),
            ms: 250,
        };
        assert_eq!(did(&p), [edge, tap((53.0, 72.0), "button", 0)]);
        let f = run(&s, "back", &[], json!({ "backMode": "system" })).unwrap_err();
        assert_eq!(reason(f), "back_swipe_no_change");
    }

    #[test]
    fn wait_ends_with_what_it_waited_for_or_says_what_it_lacked() {
        let (s, p) = open(vec![]);
        let wait = |words: &[&str]| run(&s, "wait", words, NONE);
        // as the client sends it: the time in the words and as an option
        let time = run(&s, "wait", &["5"], json!({ "durationMs": 5 }));
        assert_eq!(time.unwrap()["waitedMs"], 5);
        assert_eq!(
            wait(&["text", "sign in", "to", "20"]).unwrap()["text"],
            "sign in to"
        );
        assert_eq!(wait(&["id=email"]).unwrap()["selector"], "id=email");
        assert_eq!(wait(&["Password"]).unwrap()["text"], "Password");
        assert_eq!(
            wait(&["absent", "id=spinner", "20"]).unwrap()["captures"],
            1
        );
        assert!(wait(&["stable"]).is_ok() && wait(&["stable", "10", "900"]).is_ok());
        assert_eq!(
            reason(wait(&["stable", "50", "20"]).unwrap_err()),
            "wait_stable_timeout"
        );
        let f = wait(&["text", "Welcome", "20"]).unwrap_err();
        assert_eq!(f.message, "wait timed out for text: Welcome");
        assert_eq!(f.details["timeoutMs"], 20.0);
        assert!(f.details["captures"].as_u64().unwrap() > 1);
        assert_eq!(reason(f), "wait_target_absent");
        assert_eq!(
            reason(wait(&["id=x", "20"]).unwrap_err()),
            "wait_target_absent"
        );
        assert_eq!(
            reason(wait(&["absent", "id=email", "20"]).unwrap_err()),
            "wait_target_present"
        );
        assert_eq!(
            wait(&["focused", "20"]).unwrap_err().code,
            "UNSUPPORTED_OPERATION"
        );
        assert_eq!(wait(&[]).unwrap_err().code, "INVALID_ARGS");
        run(&s, "snapshot", &[], NONE).unwrap();
        assert_eq!(wait(&["@e4", "20"]).unwrap()["text"], "Sign in");
        // for a field that is what it is called, not what is in it
        let mut filled = login();
        filled.elements[1].value = Some("me@example.com".into());
        p.first.lock().unwrap().push(filled);
        run(&s, "snapshot", &[], NONE).unwrap();
        assert_eq!(wait(&["@e2", "20"]).unwrap()["text"], "Email");
        assert!(run(&s, "wait", &["text", "Sign in"], json!({ "timeoutMs": 30 })).is_ok());
    }

    #[test]
    fn a_wait_ends_when_the_client_hangs_up() {
        let (s, _p) = open(vec![]);
        let c = Call::read(call("wait", &["60000"], NONE).as_object().unwrap()).unwrap();
        let start = Instant::now();
        let f = s.run(&c, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(f.message, "The client hung up");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn questions_about_the_screen_have_true_answers() {
        let mut shown = login();
        shown.elements[1].value = Some("me@example.com".into());
        shown.elements[2].states = vec!["disabled".into()];
        shown.elements[3].states = vec!["disabled".into()];
        let (s, _p) = open(vec![shown]);
        run(&s, "home", &[], NONE).unwrap();
        let is = |words: &[&str]| run(&s, "is", words, NONE);
        for words in [
            &["visible", "id=email"][..],
            &["absent", "id=spinner"],
            &["editable", "id=email"],
            &["exists", "role=text-field"],
            // (`get text` has what is in the field)
            &["text", "id=email", "Email"],
        ] {
            assert_eq!(is(words).unwrap()["pass"], true, "{words:?}");
        }
        for words in [
            &["visible", "id=spinner"][..],
            &["absent", "id=email"],
            &["enabled", "id=submit"],
            &["editable", "id=password"],
            &["editable", "id=submit"],
            &["text", "id=email", "me@example.com"],
        ] {
            assert_eq!(
                reason(is(words).unwrap_err()),
                "predicate_failed",
                "{words:?}"
            );
        }
        assert_eq!(
            is(&["checked", "id=email"]).unwrap_err().code,
            "UNSUPPORTED_OPERATION"
        );
        for predicate in ["selected", "visible"] {
            assert_eq!(
                is(&[predicate, "role=text-field"]).unwrap_err().code,
                "AMBIGUOUS_MATCH"
            );
        }
        let got = run(&s, "get", &["text", "id=email"], NONE).unwrap();
        assert_eq!(got["text"], "me@example.com");
        let got = run(&s, "get", &["attrs", "id=submit"], NONE).unwrap();
        assert_eq!(got["node"]["enabled"], false);
        assert!(got.get("text").is_none());
        assert_eq!(
            run(&s, "appstate", &[], NONE).unwrap()["state"],
            "runningForeground"
        );
    }

    #[test]
    fn get_reads_the_smallest_of_several() {
        let mut shown = login();
        shown.elements[2].frame[3] = 40.0;
        let (s, _p) = open(vec![shown]);
        let get = |what: &str| run(&s, "get", &[what, "role=text-field"], NONE);
        // none is smaller than the other
        assert_eq!(get("text").unwrap_err().code, "AMBIGUOUS_MATCH");
        run(&s, "home", &[], NONE).unwrap();
        assert_eq!(get("text").unwrap()["text"], "Password");
        assert_eq!(get("attrs").unwrap_err().code, "AMBIGUOUS_MATCH");
    }

    #[test]
    fn find_acts_on_what_a_text_names() {
        let (s, p) = open(vec![]);
        let find = |words: &[&str], flags: Value| run(&s, "find", words, flags);
        let got = find(&["Password", "fill", "hunter2"], NONE).unwrap();
        assert_eq!(
            (&got["ref"], &got["text"]),
            (&json!("e3"), &json!("hunter2"))
        );
        assert!(matches!(&did(&p)[..], [Act::Fill { text, .. }] if text == "hunter2"));
        find(&["Email"], NONE).unwrap();
        find(&["label", "Email", "focus"], NONE).unwrap();
        assert_eq!(did(&p).len(), 2);
        assert_eq!(find(&["sign", "exists"], NONE).unwrap()["found"], true);
        let got = find(&["role", "button", "get", "text"], NONE).unwrap();
        assert_eq!(
            (&got["ref"], &got["text"]),
            (&json!("@e4"), &json!("Sign in"))
        );
        let all = find(&["sign", "list"], NONE).unwrap();
        assert_eq!(all["matches"][1]["node"]["label"], "Sign in");
        assert_eq!(all["matches"][1]["ref"], "@e4");
        // a selector does as well
        let got = find(&["id=submit || id=email", "click"], NONE).unwrap();
        assert_eq!(got["ref"], "@e4");
        assert_eq!(did(&p), [tap((200.0, 425.0), "button", 0)]);
        assert_eq!(
            find(&["focused=true", "exists"], NONE).unwrap_err().code,
            "UNSUPPORTED_OPERATION"
        );
        assert_eq!(
            reason(find(&["1+1=2", "exists"], NONE).unwrap_err()),
            "selector_not_found"
        );
        assert_eq!(
            find(&["nothing", "list"], NONE).unwrap()["matches"],
            json!([])
        );
        assert_eq!(
            find(&["sign", "click"], NONE).unwrap_err().code,
            "AMBIGUOUS_MATCH"
        );
        find(&["sign", "click"], json!({ "findLast": true })).unwrap();
        assert_eq!(did(&p), [tap((200.0, 425.0), "button", 0)]);
        assert_eq!(
            reason(find(&["nothing", "exists"], NONE).unwrap_err()),
            "selector_not_found"
        );
        assert_eq!(
            find(&["Email", "paint"], NONE).unwrap_err().code,
            "INVALID_ARGS"
        );
    }

    #[test]
    fn a_service_with_nothing_on_the_screen_does_not_hide_the_app() {
        let hidden = || {
            let mut s = screen(&[]);
            s.app = Some("com.apple.SafariViewService".into());
            s
        };
        let (s, p) = open(vec![]);
        run(&s, "snapshot", &[], NONE).unwrap();
        p.first.lock().unwrap().push(hidden());
        let got = run(&s, "snapshot", &[], NONE).unwrap();
        assert_eq!(got["appBundleId"], "com.example.demo");
        assert!(got.get("warnings").is_none(), "{got}");
        // nor does it for what looks for an element
        p.first.lock().unwrap().push(hidden());
        run(&s, "is", &["visible", "id=email"], NONE).unwrap();
        // one that stays is what there is, and says so
        *p.screens.lock().unwrap() = vec![hidden()];
        let gone = |ms: &str| run(&s, "wait", &["absent", "id=email", ms], NONE);
        let f = gone("5").unwrap_err();
        assert!(f.message.ends_with("shows nothing yet"), "{}", f.message);
        assert!(gone("2000").unwrap()["waitedMs"].as_u64().unwrap() >= 200);
        let got = run(&s, "snapshot", &[], NONE).unwrap();
        assert_eq!(got["appBundleId"], "com.apple.SafariViewService");
        assert_eq!(got["warnings"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn an_app_that_does_not_answer_is_not_one_without_the_element() {
        let busy = || {
            let mut s = screen(&[("text", "9:41", "")]);
            s.app_not_answering = true;
            s
        };
        let (s, p) = open(vec![]);
        // it answers the second time
        p.first.lock().unwrap().push(busy());
        let f = run(&s, "is", &["absent", "id=email"], NONE).unwrap_err();
        assert_eq!(reason(f), "predicate_failed");
        p.first.lock().unwrap().push(busy());
        let f = run(&s, "wait", &["absent", "id=email", "20"], NONE).unwrap_err();
        assert!(f.message.ends_with("1 still there"), "{}", f.message);
        // never: nobody can say that it is gone, but what is there is there
        *p.screens.lock().unwrap() = vec![busy()];
        for (command, words) in [
            ("is", &["absent", "id=email"][..]),
            ("press", &["id=email"]),
            ("find", &["Email", "list"]),
        ] {
            let f = run(&s, command, words, NONE).unwrap_err();
            assert!(f.message.contains("did not answer"), "{}", f.message);
        }
        let f = run(&s, "wait", &["absent", "id=email", "20"], NONE).unwrap_err();
        assert!(f.message.contains("does not answer"), "{}", f.message);
        assert_eq!(
            run(&s, "wait", &["text", "9:41", "20"], NONE).unwrap()["captures"],
            1
        );
    }

    #[test]
    fn settle_says_what_an_action_changed() {
        let welcome = || screen(&[("heading", "Welcome", ""), ("button", "Sign out", "")]);
        let (s, p) = open(vec![welcome(), welcome()]);
        run(&s, "snapshot", &[], NONE).unwrap();
        let settle = json!({ "settle": true, "settleQuietMs": 25 });
        let got = run(&s, "press", &["@e4"], settle.clone()).unwrap();
        let said = &got["settle"];
        assert_eq!(
            (&said["settled"], &said["quietMs"]),
            (&json!(true), &json!(25))
        );
        assert_eq!(
            said["diff"]["summary"],
            json!({ "additions": 2, "removals": 4, "unchanged": 0 })
        );
        // the refs it gives can be used
        let r = format!("@e2-s{}", said["refsGeneration"]);
        let got = run(&s, "press", &[&r], settle).unwrap();
        assert_eq!(got["refLabel"], "Sign out");
        assert_eq!(got["settle"]["tail"][0]["ref"], "e2");
        // whether anything changed at all, for less
        let verify = json!({ "verify": true });
        let same = run(&s, "press", &["1", "2"], verify.clone()).unwrap();
        assert_eq!(same["evidence"]["changedFromBefore"], false);
        assert!(same.get("settle").is_none());
        p.screens.lock().unwrap().push(login());
        let new = run(&s, "press", &["1", "2"], verify).unwrap();
        assert_eq!(new["evidence"]["changedFromBefore"], true);
        assert_eq!(new["evidence"]["nodeCount"], 4);
        // never still: no refs, and what was done is no failure
        let never = json!({ "settle": true, "settleQuietMs": 25, "timeoutMs": 20 });
        let got = run(&s, "home", &[], never).unwrap();
        assert_eq!(got["settle"]["settled"], false);
        assert!(got["settle"].get("diff").is_none());
    }

    #[test]
    fn a_screenshot_is_fetched_by_its_id() {
        let (s, _p) = open(vec![]);
        let got = run(&s, "screenshot", &["/tmp/me/a b.png"], NONE).unwrap();
        let one = &got["artifacts"][0];
        assert_eq!(
            (&got["path"], &one["fileName"]),
            (&json!("/tmp/me/a b.png"), &json!("a b.png"))
        );
        let bytes = |got: &Value| {
            let id = got["artifacts"][0]["artifactId"].as_str().unwrap();
            String::from_utf8(s.files.artifact(id).unwrap().to_vec()).unwrap()
        };
        assert_eq!(bytes(&got), "1 None");
        let size = |got: &Value| {
            let keys = ["width", "height", "logicalWidth", "pixelDensity"];
            keys.map(|k| got[k].as_f64())
        };
        assert_eq!(
            size(&got),
            [Some(400.0), Some(800.0), Some(400.0), Some(1.0)]
        );
        let sharp = json!({ "screenshotPixelDensity": 2 });
        let got = run(&s, "screenshot", &["x.png"], sharp).unwrap();
        assert_eq!(
            size(&got),
            [Some(800.0), Some(1600.0), Some(400.0), Some(2.0)]
        );
        // (made smaller, it has no density to speak of)
        let flags = json!({ "screenshotPixelDensity": 2, "screenshotScale": 0.5, "screenshotCropOn": "id=email" });
        let got = run(&s, "screenshot", &["x.png"], flags).unwrap();
        assert_eq!(bytes(&got), "1 Some([20.0, 200.0, 360.0, 50.0])");
        assert_eq!(size(&got), [Some(360.0), Some(50.0), None, None]);
        for flags in [
            json!({ "screenshotPixelDensity": 3 }),
            json!({ "screenshotPixelDensity": 0 }),
            json!({ "screenshotScale": 0 }),
        ] {
            assert_eq!(
                run(&s, "screenshot", &["x.png"], flags).unwrap_err().code,
                "INVALID_ARGS"
            );
        }
        let got = run(&s, "screenshot", &[], json!({ "out": "/tmp/y.png" })).unwrap();
        assert_eq!(got["path"], "/tmp/y.png");
        let marks = json!({ "overlayRefs": true });
        assert_eq!(
            run(&s, "screenshot", &["x.png"], marks).unwrap_err().code,
            "UNSUPPORTED_OPERATION"
        );
    }

    #[test]
    fn buttons_of_the_phone() {
        let (s, p) = open(vec![]);
        for (command, words, act) in [
            ("home", &[][..], Act::Press("home")),
            ("keyboard", &["enter"], Act::Key("return".into())),
            ("keyboard", &["press", "tab"], Act::Key("tab".into())),
            ("hardware-button", &["volume-up"], Act::Press("volup")),
            (
                "orientation",
                &["landscape-left"],
                Act::Rotate("landscapeLeft"),
            ),
        ] {
            run(&s, command, words, NONE).unwrap();
            assert_eq!(did(&p), [act]);
        }
        assert_eq!(
            run(&s, "clipboard", &["read"], NONE).unwrap()["text"],
            "copied"
        );
        run(&s, "clipboard", &["write", "a", "b"], NONE).unwrap();
        assert_eq!(did(&p), [Act::Clipboard("a b".into())]);
        for (command, words) in [
            ("hardware-button", &["mute"][..]),
            ("keyboard", &["dismiss"]),
            ("keyboard", &["press", "page-up"]),
            ("home", &["now"]),
        ] {
            assert_eq!(
                run(&s, command, words, NONE).unwrap_err().code,
                "UNSUPPORTED_OPERATION"
            );
        }
    }

    #[test]
    fn the_app_switcher_takes_two_presses() {
        let mut cards = screen(&[]);
        (cards.app, cards.switcher) = (None, true);
        let (s, p) = open(vec![login(), cards, login()]);
        run(&s, "app-switcher", &[], NONE).unwrap();
        assert_eq!(did(&p), [Act::Press("home"), Act::Press("home")]);
        // one that does not open is no success
        let f = run(&s, "app-switcher", &[], NONE).unwrap_err();
        assert_eq!(f.message, "The app switcher did not open");
    }

    #[test]
    fn locking_waits_until_the_phone_is_locked() {
        let dark = || {
            let mut s = screen(&[]);
            (s.app, s.locked) = (None, true);
            s
        };
        let (s, p) = open(vec![dark(), login(), dark(), dark(), login()]);
        let lock = |to: &str| run(&s, "lock-screen", &[to], NONE);
        // not locked: nothing to do
        assert_eq!(lock("unlock").unwrap()["state"], "unlocked");
        assert_eq!(did(&p), []);
        // it says so for one more look after the button was pressed
        p.first.lock().unwrap().extend([login(), login()]);
        assert_eq!(lock("lock").unwrap()["state"], "locked");
        assert!(p.first.lock().unwrap().is_empty());
        assert_eq!(lock("status").unwrap()["state"], "locked");
        assert_eq!(lock("unlock").unwrap()["state"], "unlocked");
        assert_eq!(did(&p), [Act::Press("lock"), Act::Press("unlock")]);
        // the button by itself does the same, and only wakes a phone that is locked
        for _ in 0..2 {
            run(&s, "hardware-button", &["power"], NONE).unwrap();
            assert_eq!(did(&p), [Act::Press("lock")]);
            assert_eq!(lock("status").unwrap()["state"], "locked");
        }
        lock("unlock").unwrap();
        // one that never locks
        let f = lock("lock").unwrap_err();
        assert_eq!(f.message, "The phone did not lock");
    }
}
