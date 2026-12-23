//! agent-device's commands, done with what agent-sim's own CLI uses. A session holds one phone from `open` to `close`.
//!
//! What a command cannot do as asked, it refuses by name: an option that is ignored, or a guess at what the screen
//! says, would let a test pass that should not.

use super::Fail;
use super::files::Files;
use super::phones::{Act, Installed, Phone, Phones};
use super::screen::Frame;
use super::select;
use super::turn::Turn;
use serde_json::{Map, Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What is served, as `capabilities` lists it.
const SERVED: &[&str] = &[
    "app-switcher",
    "apps",
    "appstate",
    "back",
    "boot",
    "capabilities",
    "click",
    "clipboard",
    "close",
    "devices",
    "fill",
    "find",
    "focus",
    "gesture",
    "get",
    "hardware-button",
    "home",
    "install",
    "is",
    "keyboard",
    "lock-screen",
    "longpress",
    "open",
    "orientation",
    "press",
    "push",
    "reinstall",
    "screenshot",
    "scroll",
    "session",
    "settings",
    "shutdown",
    "snapshot",
    "swipe",
    "type",
    "uninstall",
    "wait",
];

const SAFARI: &str = "com.apple.mobilesafari";
/// The apps of iOS that share their name with a service of its own, which is in the list of apps as well.
const WITH_ICON: [&str; 6] = [
    SAFARI,
    "com.apple.MobileAddressBook",
    "com.apple.MobileSMS",
    "com.apple.Passbook",
    "com.apple.Preferences",
    "com.apple.shortcuts",
];

/// Options that say how the client talks or prints, not what a command does.
const GENERAL: &[&str] = &[
    "clientId",
    "config",
    "cost",
    "daemonBaseUrl",
    "daemonServerMode",
    "daemonTransport",
    "device",
    "json",
    "kind",
    "noRecord",
    "platform",
    "postGestureStabilization",
    "record",
    "recordAs",
    "remoteConfig",
    "responseLevel",
    "runId",
    "session",
    "sessionIsolation",
    "sessionLock",
    "sessionLockConflicts",
    "sessionLocked",
    "stateDir",
    "target",
    "tenant",
    "textStdin",
    "udid",
    "verbose",
];

/// One command as the client sends it.
pub struct Call {
    pub command: String,
    session: String,
    pub words: Vec<String>,
    pub input: Value,
    flags: Map<String, Value>,
    meta: Map<String, Value>,
    runtime: Value,
}

impl Call {
    /// None when the parameters name no command.
    pub fn read(params: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        let map = |key: &str| params.get(key).and_then(Value::as_object).cloned();
        let command = text("command").trim().to_string();
        let words = params.get("positionals").and_then(Value::as_array);
        (!command.is_empty()).then(|| Self {
            command,
            session: match text("session").trim() {
                "" => "default".into(),
                s => s.into(),
            },
            words: words
                .into_iter()
                .flatten()
                .map(|w| w.as_str().map_or_else(|| w.to_string(), str::to_string))
                .collect(),
            input: params.get("input").cloned().unwrap_or_default(),
            flags: map("flags").unwrap_or_default(),
            meta: map("meta").unwrap_or_default(),
            runtime: params.get("runtime").cloned().unwrap_or_default(),
        })
    }

    pub fn words(&self) -> Vec<&str> {
        self.words.iter().map(String::as_str).collect()
    }

    /// An option that was given (one set to false was not).
    pub fn flag(&self, name: &str) -> Option<&Value> {
        self.flags
            .get(name)
            .filter(|v| !v.is_null() && **v != Value::Bool(false))
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.flag(name).and_then(Value::as_str)
    }

    pub fn number(&self, name: &str) -> Result<Option<f64>, Fail> {
        match self.flag(name) {
            None => Ok(None),
            Some(v) => v
                .as_f64()
                .filter(|n| *n >= 0.0)
                .map(Some)
                .ok_or_else(|| Fail::args(format!("{name} has to be a number, not {v}"))),
        }
    }

    pub fn millis(&self, name: &str, otherwise: u64) -> Result<Duration, Fail> {
        let ms = self.number(name)?.map_or(otherwise, |n| n as u64);
        Ok(Duration::from_millis(ms))
    }

    /// Refuses an option this command does not have here.
    pub fn only(&self, known: &[&str]) -> Result<(), Fail> {
        let strange = self
            .flags
            .keys()
            .filter(|k| self.flag(k).is_some())
            .find(|k| !known.contains(&k.as_str()) && !GENERAL.contains(&k.as_str()));
        match strange {
            None => Ok(()),
            Some(k) => Err(Fail::missing(format!(
                "agent-sim does not have the option {k} of {}",
                self.command
            ))
            .with("option", k.as_str())),
        }
    }

    /// What tells the session apart. As in agent-device, a client's working folder has a "default" of its own, and one
    /// named with --session is the same from everywhere.
    fn key(&self) -> String {
        let meta = |key: &str| {
            self.meta
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let tenant = meta("tenantId");
        if self.meta.get("sessionExplicit") == Some(&Value::Bool(true)) {
            return format!("{tenant}:{}", self.session);
        }
        let mut h = DefaultHasher::new();
        meta("cwd").hash(&mut h);
        format!("{tenant}:cwd:{:016x}:{}", h.finish(), self.session)
    }
}

/// agent-device can have the daemon fetch an app itself, from a URL or a path of its machine.
pub fn no_source() -> Fail {
    Fail::missing("agent-sim installs only an app the client sends, none from a URL or a path of this machine")
        .hint("Run `agent-device install <app> <path>` with the .app or .ipa on the client's machine.")
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Server {
    phones: Box<dyn Phones>,
    /// The phone for a caller that names none.
    device: String,
    sessions: Mutex<Vec<Arc<Session>>>,
    /// The phones something is being done to; the lock is only for commands that no session orders.
    busy: Mutex<Vec<(String, Arc<Mutex<()>>)>>,
    /// agent-sim prepares every app in the same folder: one at a time.
    installing: Mutex<()>,
    pub files: Files,
}

struct Session {
    key: String,
    name: String,
    phone: String,
    since: SystemTime,
    state: Mutex<State>,
}

impl Session {
    /// What `--session` takes to name it from any folder.
    fn address(&self) -> &str {
        self.key.trim_start_matches(':')
    }
}

#[derive(Default)]
pub struct State {
    /// The app the session is about.
    pub app: Option<String>,
    /// The phone's apps, once something needed them.
    pub apps: Vec<Installed>,
    pub frame: Option<Frame>,
    pub generation: u64,
    /// The app last seen with something on the screen.
    pub shown: Option<String>,
}

fn identity(p: &Phone) -> Value {
    json!({
        "platform": "ios",
        "target": "mobile",
        "device": p.name,
        "id": p.udid,
        "kind": "simulator",
        "appleOs": "ios",
        "model": p.model,
        "osVersion": p.version,
    })
}

fn listed(p: &Phone) -> Value {
    json!({
        "platform": "ios",
        "target": "mobile",
        "id": p.udid,
        "name": p.name,
        "kind": "simulator",
        "booted": p.running,
        "appleOs": "ios",
        "model": p.model,
        "osVersion": p.version,
    })
}

/// `{"success": true}` as the client reads it from a simulator that was shut down.
fn stopped() -> Value {
    json!({ "success": true, "exitCode": 0, "stdout": "", "stderr": "" })
}

fn is_url(s: &str) -> bool {
    s.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

fn is_web(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    url.starts_with("http://") || url.starts_with("https://")
}

fn no_session() -> Fail {
    Fail::new("SESSION_NOT_FOUND", "No active session")
        .hint("Run `agent-device open <app>` first, then the command again.")
}

impl Server {
    pub fn new(phones: Box<dyn Phones>, device: String, files: Files) -> Self {
        Self {
            phones,
            device,
            sessions: Mutex::default(),
            busy: Mutex::default(),
            installing: Mutex::default(),
            files,
        }
    }

    pub fn run(&self, call: &Call, gone: &AtomicBool) -> Result<Value, Fail> {
        let platform = call.text("platform").unwrap_or("ios");
        let target = call.text("target").unwrap_or("mobile");
        if !matches!(platform, "ios" | "apple") || target != "mobile" {
            return Err(Fail::new(
                "UNSUPPORTED_PLATFORM",
                format!("agent-sim has iPhones only, no {platform} {target}"),
            ));
        }
        match call.command.as_str() {
            "devices" => {
                call.only(&[])?;
                let all: Vec<Value> = self.phones.list()?.iter().map(listed).collect();
                Ok(json!({ "devices": all }))
            }
            "session_list" => self.session_list(),
            "open" => self.open(call, gone),
            "close" => self.close(call, gone),
            "apps" | "boot" | "capabilities" | "install" | "push" | "reinstall" | "settings"
            | "shutdown" | "uninstall" => self.on_phone(call),
            "install_source" => Err(no_source()),
            "snapshot" | "screenshot" | "press" | "click" | "longpress" | "fill" | "type"
            | "focus" | "scroll" | "swipe" | "gesture" | "back" | "home" | "app-switcher"
            | "orientation" | "keyboard" | "hardware-button" | "lock-screen" | "clipboard"
            | "wait" | "is" | "get" | "find" | "appstate" => {
                let session = self.session(call).ok_or_else(no_session)?;
                self.turn(&session, call, gone).run()
            }
            other => Err(unserved(other)),
        }
    }

    fn session(&self, call: &Call) -> Option<Arc<Session>> {
        let key = call.key();
        lock(&self.sessions).iter().find(|s| s.key == key).cloned()
    }

    fn session_list(&self) -> Result<Value, Fail> {
        let phones = self.phones.list()?;
        let sessions: Vec<Value> = lock(&self.sessions)
            .iter()
            .filter_map(|s| {
                let mut v = identity(phones.iter().find(|p| p.name == s.phone)?);
                v["name"] = json!(s.name);
                v["address"] = json!(s.address());
                v["surface"] = json!("app");
                v["device_id"] = v["id"].clone();
                v["device_udid"] = v["id"].clone();
                v["ios_simulator_device_set"] = Value::Null;
                let since = s.since.duration_since(UNIX_EPOCH).unwrap_or_default();
                v["createdAt"] = json!(since.as_millis() as u64);
                Some(v)
            })
            .collect();
        Ok(json!({ "sessions": sessions }))
    }

    fn phone(&self, name: &str) -> Result<Phone, Fail> {
        self.phones
            .list()?
            .into_iter()
            .find(|p| p.name == name)
            .ok_or_else(|| Fail::new("DEVICE_NOT_FOUND", format!("The phone {name} is gone")))
    }

    /// The phone a call means that has no session yet: the one it names, else the one the server was started for, else
    /// another that runs and no session has.
    fn choose(&self, call: &Call, sessions: &[Arc<Session>]) -> Result<Phone, Fail> {
        let all = self.phones.list()?;
        let user = |p: &Phone| sessions.iter().find(|s| s.phone == p.name);
        let taken = |p: &Phone, by: &Session| {
            Err(Fail::new(
                "DEVICE_IN_USE",
                format!("The phone {} is in use by session \"{}\"", p.name, by.name),
            )
            .hint(format!(
                "If nobody uses that session any more, `agent-device close --session {}` ends it. Or start another phone.",
                by.address()
            )))
        };
        if let Some(want) = call.text("udid").or(call.text("device")) {
            let named = |p: &&Phone| {
                [&p.udid, &p.name]
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(want))
            };
            let Some(p) = all.iter().find(named) else {
                let have: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
                return Err(Fail::new(
                    "DEVICE_NOT_FOUND",
                    format!("There is no phone {want}; there is {}", have.join(", ")),
                )
                .hint("Name one of `agent-device devices`, or leave --device and --udid out."));
            };
            return match user(p) {
                Some(s) => taken(p, s),
                None => Ok(p.clone()),
            };
        }
        let first = all.iter().find(|p| p.name == self.device);
        let free = first
            .into_iter()
            .chain(all.iter().filter(|p| p.running))
            .find(|p| user(p).is_none());
        match (free, first) {
            (Some(p), _) => Ok(p.clone()),
            (None, Some(p)) => taken(p, user(p).expect("not free")),
            (None, None) => Err(Fail::new(
                "DEVICE_NOT_FOUND",
                format!("There is no phone {}", self.device),
            )
            .hint("`agent-sim setup` makes one on the machine agent-sim runs on.")),
        }
    }

    /// Holds a phone for one command.
    fn hold(&self, phone: &str) -> Arc<Mutex<()>> {
        let mut busy = lock(&self.busy);
        if let Some((_, m)) = busy.iter().find(|(p, _)| p == phone) {
            return m.clone();
        }
        let m = Arc::<Mutex<()>>::default();
        busy.push((phone.into(), m.clone()));
        m
    }

    fn turn<'a>(&'a self, session: &'a Session, call: &'a Call, gone: &'a AtomicBool) -> Turn<'a> {
        Turn {
            server: self,
            phones: &*self.phones,
            phone: &session.phone,
            call,
            gone,
            state: lock(&session.state),
            seen: None,
            mark: None,
        }
    }

    /// The session `open` works in, and whether it is new. It has its phone from here on, so that no other call takes
    /// the same one meanwhile.
    fn enter(&self, call: &Call) -> Result<(Arc<Session>, bool), Fail> {
        let key = call.key();
        let mut all = lock(&self.sessions);
        if let Some(s) = all.iter().find(|s| s.key == key).cloned() {
            if let Some(want) = call.text("udid").or(call.text("device")) {
                let p = self.phone(&s.phone)?;
                if ![&p.udid, &p.name]
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(want))
                {
                    return Err(Fail::args(format!(
                        "Session \"{}\" has the phone {}, not {want}",
                        s.name, s.phone
                    ))
                    .hint("Close it first, or give the other phone a session of its own (--session NAME)."));
                }
            }
            return Ok((s, false));
        }
        let phone = self.choose(call, &all)?;
        let s = Arc::new(Session {
            key,
            name: call.session.clone(),
            phone: phone.name,
            since: SystemTime::now(),
            state: Mutex::default(),
        });
        all.push(s.clone());
        Ok((s, true))
    }

    fn leave(&self, session: &Session) {
        lock(&self.sessions).retain(|s| s.key != session.key);
    }

    fn open(&self, call: &Call, gone: &AtomicBool) -> Result<Value, Fail> {
        // (a boot has its own limit here, and the client gives up by itself when its --timeout is over)
        call.only(&["launchArgs", "relaunch", "snapshot", "timeoutMs"])?;
        let (app, url) = match call.words()[..] {
            [] => (None, None),
            [t] if is_url(t) => (None, Some(t)),
            [t] => (Some(t), None),
            [a, u] if is_url(u) => (Some(a), Some(u)),
            _ => return Err(Fail::args("open takes an app, a URL, or an app and a URL")),
        };
        let url = url.or(call.runtime.get("launchUrl").and_then(Value::as_str));
        if let Some(u) = url {
            // the first would be read as an option by the program that opens it, the second names a file here
            if !is_url(u) || u.to_ascii_lowercase().starts_with("file:") {
                return Err(Fail::args(format!("{u} is not a URL a phone can open")));
            }
        }
        let args = match call.flag("launchArgs") {
            None => Vec::new(),
            Some(v) => serde_json::from_value::<Vec<String>>(v.clone())
                .map_err(|_| Fail::args("launchArgs has to be a list of strings"))?,
        };
        let (session, new) = self.enter(call)?;
        let done = self.open_in(&session, call, gone, app, url, args, new);
        if new && done.is_err() {
            self.leave(&session);
        }
        done
    }

    #[allow(clippy::too_many_arguments)]
    fn open_in(
        &self,
        session: &Session,
        call: &Call,
        gone: &AtomicBool,
        app: Option<&str>,
        url: Option<&str>,
        args: Vec<String>,
        new: bool,
    ) -> Result<Value, Fail> {
        let mut turn = self.turn(session, call, gone);
        let held = self.hold(&session.phone);
        let _held = lock(&held);
        let mut phone = self.phone(&session.phone)?;
        if !phone.running {
            self.phones.up(&phone.name)?;
            phone.running = true;
        }
        // an app reads its arguments only when it starts
        let relaunch = call.flag("relaunch").is_some() || !args.is_empty();
        let app = match app {
            Some(a) => Some(turn.app(a)?),
            None if relaunch => Some(turn.state.app.clone().ok_or_else(|| {
                Fail::args("open --relaunch needs an app: the session has none yet")
            })?),
            None => None,
        };
        if let Some(bundle) = &app {
            if relaunch {
                turn.act(Act::Terminate(bundle.clone()))?;
            }
            turn.act(Act::Launch {
                bundle: bundle.clone(),
                args,
            })?;
            turn.state.app = Some(bundle.clone());
        }
        // the session is about the app a link leads to: Safari when it is a web page's, else the one in front after it
        let mut about = app;
        if let Some(u) = url {
            turn.act(Act::OpenUrl(u.into()))?;
            if about.is_none() && is_web(u) {
                about = Some(SAFARI.into());
                turn.state.app.clone_from(&about);
            }
        }
        let mut out = identity(&phone);
        out["session"] = json!(session.name);
        out["surface"] = json!("app");
        out["sessionReused"] = json!(!new);
        out["device_udid"] = json!(phone.udid);
        out["ios_simulator_device_set"] = Value::Null;
        let any = about.is_some() || url.is_some();
        // (--no-snapshot sets it to false)
        if any && call.flags.get("snapshot") != Some(&Value::Bool(false)) {
            // the app is open whether or not its screen can be read
            match turn.first_screen(about.as_deref()) {
                Ok(snapshot) => out["snapshot"] = snapshot,
                Err(f) => {
                    out["initialSnapshotError"] = json!({ "code": f.code, "message": f.message });
                }
            }
            if about.is_none() && turn.state.shown.is_some() {
                turn.state.app = turn.state.shown.clone();
            }
        }
        let mut opened = url.map(str::to_string);
        if let Some(bundle) = turn.state.app.clone().filter(|_| any) {
            let name = turn.name_of(&bundle);
            out["appBundleId"] = json!(bundle);
            out["appName"] = json!(name);
            opened.get_or_insert(name);
        }
        let opened = opened.as_ref().unwrap_or(&session.name);
        out["message"] = json!(format!("Opened: {opened}"));
        Ok(out)
    }

    fn close(&self, call: &Call, gone: &AtomicBool) -> Result<Value, Fail> {
        call.only(&["shutdown"])?;
        let session = self.session(call).ok_or_else(no_session)?;
        let mut turn = self.turn(&session, call, gone);
        // the session gives its phone up, below, before its app has stopped: the next `open` waits for the rest of this
        let held = self.hold(&session.phone);
        let _held = lock(&held);
        let words = call.words();
        if let Some(app) = words.first() {
            let bundle = turn.app(app)?;
            turn.act(Act::Terminate(bundle.clone()))?;
            if turn.state.app.as_ref() == Some(&bundle) {
                turn.state.app = None;
            }
            return Ok(json!({ "app": app, "message": format!("Closed: {app}") }));
        }
        let mut out = json!({
            "session": session.name,
            "message": format!("Closed: {}", session.name),
        });
        // the session ends whatever becomes of its app: a phone that crashed must not keep it
        self.leave(&session);
        if let Some(app) = turn.state.app.take() {
            if self.phone(&session.phone).is_ok_and(|p| p.running) {
                if let Err(f) = turn.act(Act::Terminate(app)) {
                    out["warnings"] = json!([f.message]);
                }
            }
        }
        if call.flag("shutdown").is_some() {
            self.phones.down(&session.phone)?;
            out["shutdown"] = stopped();
        }
        Ok(out)
    }

    /// The commands about a phone and its apps, which need no session: a session's are about its phone.
    fn on_phone(&self, call: &Call) -> Result<Value, Fail> {
        let session = self.session(call);
        let mut phone = match &session {
            Some(s) => self.phone(&s.phone)?,
            // looking at a phone does not disturb the session that has it
            None if matches!(call.command.as_str(), "apps" | "capabilities") => {
                self.choose(call, &[])?
            }
            None => self.choose(call, &lock(&self.sessions))?,
        };
        let state = session.as_ref().map(|s| lock(&s.state));
        let held = self.hold(&phone.name);
        let _held = lock(&held);
        match call.command.as_str() {
            "capabilities" => {
                call.only(&[])?;
                return Ok(json!({ "device": listed(&phone), "availableCommands": SERVED }));
            }
            "shutdown" => {
                call.only(&[])?;
                if session.is_some() {
                    return Err(Fail::args("The phone has an active session")
                        .hint("Run `agent-device close --shutdown`."));
                }
                self.phones.down(&phone.name)?;
                let mut out = identity(&phone);
                out["shutdown"] = stopped();
                return Ok(out);
            }
            _ => {}
        }
        if !phone.running {
            self.phones.up(&phone.name)?;
            phone.running = true;
        }
        let act = |a: Act| self.phones.act(&phone.name, &a).map_err(Fail::from);
        let words = call.words();
        match call.command.as_str() {
            "boot" => {
                call.only(&["timeoutMs"])?;
                let mut out = identity(&phone);
                out["booted"] = json!(true);
                Ok(out)
            }
            "apps" => {
                call.only(&["appsFilter"])?;
                let all = call.text("appsFilter") == Some("all");
                let apps = self.phones.apps(&phone.name)?;
                let shown = apps.iter().filter(|a| all || a.user);
                let lines: Vec<String> = shown
                    .map(|a| match a.name.as_str() {
                        "" => a.id.clone(),
                        n => format!("{n} ({})", a.id),
                    })
                    .collect();
                Ok(json!({ "apps": lines }))
            }
            "install" | "reinstall" => {
                call.only(&[])?;
                self.install(call, &phone)
            }
            "uninstall" => {
                call.only(&[])?;
                let [app] = words[..] else {
                    return Err(Fail::args("uninstall takes an app"));
                };
                let mut out = json!({ "platform": "ios", "app": app });
                match find_app(&self.phones.apps(&phone.name)?, app) {
                    Ok(found) => {
                        act(Act::Uninstall(found.id.clone()))?;
                        out["wasInstalled"] = json!(true);
                        out["appId"] = json!(found.id);
                        out["message"] = json!(format!("Uninstalled: {app}"));
                    }
                    Err(f) if f.code == "APP_NOT_INSTALLED" => {
                        out["wasInstalled"] = json!(false);
                        out["message"] = json!(format!("Not installed: {app}"));
                    }
                    Err(f) => return Err(f),
                }
                Ok(out)
            }
            "push" => {
                call.only(&[])?;
                let [app, payload] = words[..] else {
                    return Err(Fail::args("push takes an app and the notification as JSON"));
                };
                if !payload.trim_start().starts_with('{') {
                    return Err(Fail::args(
                        "agent-sim opens no file a caller names: give the notification itself, as JSON",
                    ));
                }
                let bundle = find_app(&self.phones.apps(&phone.name)?, app)?.id;
                act(Act::Push {
                    bundle: bundle.clone(),
                    payload: payload.into(),
                })
                .map_err(|f| match f.message.contains("not authorized") {
                    true => f.hint("The app may not show notifications yet: open it, and allow them when it asks."),
                    false => f,
                })?;
                Ok(json!({
                    "platform": "ios",
                    "bundleId": bundle,
                    "message": format!("Pushed notification to {bundle}"),
                }))
            }
            _ => {
                call.only(&["app"])?;
                let app = match call.text("app") {
                    Some(a) => Some(find_app(&self.phones.apps(&phone.name)?, a)?.id),
                    None => state.and_then(|s| s.app.clone()),
                };
                let (what, change) = setting(&words, app)?;
                act(change)?;
                Ok(json!({
                    "setting": words[0],
                    "state": words[1],
                    "message": format!("Updated setting: {what}"),
                }))
            }
        }
    }

    fn install(&self, call: &Call, phone: &Phone) -> Result<Value, Fail> {
        let words = call.words();
        let Some(app) = words.first() else {
            return Err(Fail::args(
                "install takes an app and the path of its .app or .ipa",
            ));
        };
        let Some(id) = self.uploaded(call) else {
            return Err(no_source());
        };
        let refused = |e: anyhow::Error| {
            Fail::from(e).hint(
                "It takes a build for the iOS simulator or for an arm64 device: an .app folder, or an .ipa, .zip or \
                 .tar.gz that holds one.",
            )
        };
        let _one = lock(&self.installing);
        let new = self.files.unpack(id).map_err(refused)?;
        let bundle = crate::ipa::bundle_id(&new.app)
            .map_err(|_| Fail::args("The app has no Info.plist that names it"))?;
        let had = || -> Result<bool, Fail> {
            let apps = self.phones.apps(&phone.name)?;
            Ok(apps.iter().any(|a| a.id == bundle))
        };
        if call.command == "reinstall" && had()? {
            // its data goes with it, which is what a reinstall is for
            let act = Act::Uninstall(bundle.clone());
            self.phones.act(&phone.name, &act)?;
        }
        let act = Act::Install(new.app.clone());
        self.phones.act(&phone.name, &act).map_err(refused)?;
        Ok(json!({
            "platform": "ios",
            "app": app,
            "appPath": words.get(1),
            "bundleId": bundle,
            "launchTarget": bundle,
            "message": format!("Installed: {bundle}"),
        }))
    }

    fn uploaded<'a>(&self, call: &'a Call) -> Option<&'a str> {
        call.meta.get("uploadedArtifactId").and_then(Value::as_str)
    }
}

/// Why a command is not served, for the ones agent-device has.
fn unserved(command: &str) -> Fail {
    let why = match command {
        "replay" | "test" | "batch" => {
            "agent-device runs it in its own daemon, which agent-sim does not have: send its steps one by one"
        }
        "record" | "trace" => "agent-sim makes no recordings over this protocol yet",
        "logs" | "network" | "events" | "perf" | "audio" => {
            "agent-sim hands out no logs or measurements over this protocol yet"
        }
        "alert" => "an alert's buttons are in the snapshot: press one",
        _ => "",
    };
    let mut message = format!("agent-sim does not serve the command \"{command}\"");
    if !why.is_empty() {
        message.push_str(&format!(" ({why})"));
    }
    Fail::missing(message)
        .with("command", command)
        .hint("`agent-device capabilities` lists the commands agent-sim serves.")
}

/// An installed app by its bundle id, else by the name under its icon.
pub fn find_app(apps: &[Installed], want: &str) -> Result<Installed, Fail> {
    if let Some(a) = apps.iter().find(|a| a.id == want) {
        return Ok(a.clone());
    }
    let name = select::fold(want);
    let mut fit: Vec<&Installed> = apps
        .iter()
        .filter(|a| !a.name.is_empty() && select::fold(&a.name) == name)
        .collect();
    // an app of the user's is meant before one of iOS's, and one with an icon before the services of the same name
    let better: [fn(&&Installed) -> bool; 2] = [|a| a.user, |a| WITH_ICON.contains(&a.id.as_str())];
    for is_better in better {
        let best: Vec<&Installed> = fit.iter().copied().filter(is_better).collect();
        if !best.is_empty() {
            fit = best;
        }
    }
    match fit[..] {
        [a] => Ok(a.clone()),
        [] => Err(
            Fail::new("APP_NOT_INSTALLED", format!("No app {want} is installed"))
                .hint("`agent-device apps --all` lists the apps, `agent-device install` adds one."),
        ),
        _ => {
            let ids: Vec<&str> = fit.iter().map(|a| a.id.as_str()).collect();
            Err(Fail::args(format!(
                "Multiple apps matched \"{want}\": {}",
                ids.join(", ")
            ))
            .hint("Use the bundle id."))
        }
    }
}

/// `settings permission grant camera` and the like, as what to do and what it is called.
fn setting(words: &[&str], app: Option<String>) -> Result<(&'static str, Act), Fail> {
    let app = || {
        app.clone().ok_or_else(|| {
            Fail::args("This setting is an app's: open the app first, or name it with --app")
        })
    };
    let number = |w: &str| {
        w.parse::<f64>()
            .map_err(|_| Fail::args(format!("{w} is not a coordinate")))
    };
    let allow = |w: &str| match w {
        "grant" | "on" => Ok("grant"),
        "deny" | "off" => Ok("revoke"),
        "reset" => Ok("reset"),
        _ => Err(Fail::args(format!("{w}: use grant, deny or reset"))),
    };
    match words {
        ["appearance", "light"] => Ok(("appearance", Act::Appearance("light"))),
        ["appearance", "dark"] => Ok(("appearance", Act::Appearance("dark"))),
        ["location", "set", lat, lon] => {
            Ok(("location", Act::Location(number(lat)?, number(lon)?)))
        }
        ["location", state @ ("on" | "off")] => Ok((
            "location",
            Act::Privacy {
                action: allow(state)?,
                service: "location".into(),
                bundle: app()?,
            },
        )),
        ["permission", action, service] | ["permission", action, service @ "photos", _] => {
            let action = allow(action)?;
            let service = match words.get(3) {
                None | Some(&"full") => *service,
                Some(&"limited") => "photos-add",
                Some(mode) => return Err(Fail::args(format!("{mode}: use full or limited"))),
            };
            if !crate::cmd::PRIVACY_SERVICES.contains(&service) {
                return Err(Fail::missing(format!(
                    "agent-sim cannot set the permission \"{service}\"; it can set {}",
                    crate::cmd::PRIVACY_SERVICES.join(", ")
                )));
            }
            Ok((
                "permission",
                Act::Privacy {
                    action,
                    service: service.to_string(),
                    bundle: app()?,
                },
            ))
        }
        _ => Err(Fail::missing(format!(
            "agent-sim does not have the setting \"{}\"",
            words.join(" ")
        ))
        .hint("It has: permission grant|deny|reset NAME, location set LAT LON, location on|off, appearance light|dark.")),
    }
}

#[cfg(test)]
pub mod tests {
    use super::super::files::tests::{archive, files, upload};
    use super::super::phones::tests::Paper;
    use super::*;
    use crate::ax::Snapshot;

    fn phone(name: &str, running: bool) -> Phone {
        Phone {
            name: name.into(),
            udid: format!("UDID-{name}"),
            model: "iPhone18,1".into(),
            version: "27.2".into(),
            running,
        }
    }

    /// A screen of `com.example.demo` with these elements: role, label, id.
    pub fn screen(elements: &[(&str, &str, &str)]) -> Snapshot {
        let list: Vec<Value> = elements
            .iter()
            .enumerate()
            .map(|(i, (role, label, id))| {
                json!({
                    "ref": format!("e{}", i + 1), "role": role, "label": label, "id": id, "owner": "Demo",
                    "frame": [20.0, 100.0 * (i + 1) as f64, 360.0, 50.0],
                })
            })
            .collect();
        serde_json::from_value(json!({ "app": "com.example.demo", "elements": list })).unwrap()
    }

    pub fn login() -> Snapshot {
        screen(&[
            ("heading", "Sign in to Demo", ""),
            ("textfield", "Email", "email"),
            ("textfield", "Password", "password"),
            ("button", "Sign in", "submit"),
        ])
    }

    /// A server with the phones p, which runs, and q, which does not.
    pub fn server() -> (Server, Arc<Paper>) {
        let paper = Arc::new(Paper::default());
        *paper.phones.lock().unwrap() = vec![phone("p", true), phone("q", false)];
        *paper.screens.lock().unwrap() = vec![login()];
        let s = Server::new(Box::new(paper.clone()), "p".into(), files());
        (s, paper)
    }

    pub fn call(command: &str, words: &[&str], flags: Value) -> Value {
        json!({ "session": "default", "command": command, "positionals": words, "flags": flags,
            "meta": { "cwd": "/work", "sessionExplicit": false } })
    }

    pub fn send(s: &Server, params: &Value) -> Result<Value, Fail> {
        let c = Call::read(params.as_object().unwrap()).unwrap();
        s.run(&c, &AtomicBool::new(false))
    }

    fn done(p: &Paper) -> Vec<Act> {
        std::mem::take(&mut p.done.lock().unwrap())
    }

    fn launch(bundle: &str) -> Act {
        Act::Launch {
            bundle: bundle.into(),
            args: Vec::new(),
        }
    }

    #[test]
    fn a_session_has_its_phone_until_it_is_closed() {
        let (s, p) = server();
        let open = call("open", &["Demo"], json!({}));
        assert_eq!(send(&s, &open).unwrap()["device"], "p");
        assert_eq!(send(&s, &open).unwrap()["sessionReused"], true);
        // another folder's client: p is taken and q does not run
        let mut other = open.clone();
        other["meta"]["cwd"] = json!("/elsewhere");
        let f = send(&s, &other).unwrap_err();
        assert_eq!(f.code, "DEVICE_IN_USE");
        assert!(f.message.contains("\"default\""));
        // it gets q when it names it, which starts it
        other["flags"] = json!({ "device": "Q", "platform": "ios" });
        assert_eq!(send(&s, &other).unwrap()["id"], "UDID-q");
        assert!(p.phones.lock().unwrap()[1].running);
        other["flags"] = json!({ "udid": "udid-p" });
        assert_eq!(send(&s, &other).unwrap_err().code, "INVALID_ARGS");
        let all = send(&s, &call("session_list", &[], json!({}))).unwrap();
        assert_eq!(all["sessions"][0]["device_udid"], "UDID-p");
        assert_eq!(all["sessions"][1]["name"], "default");
        // one that was left open is ended from another folder by its address
        let address = all["sessions"][0]["address"].as_str().unwrap();
        assert!(f.hint.unwrap().contains(&format!("--session {address}`")));
        let mut end = call("close", &[], json!({}));
        end["session"] = json!(address);
        end["meta"] = json!({ "cwd": "/elsewhere", "sessionExplicit": true });
        send(&s, &end).unwrap();
        let f = send(&s, &call("close", &[], json!({}))).unwrap_err();
        assert_eq!(f.code, "SESSION_NOT_FOUND");
        // a session with a name is the same from every folder
        let mut named = open.clone();
        named["session"] = json!("ci");
        named["meta"]["sessionExplicit"] = json!(true);
        assert_eq!(send(&s, &named).unwrap()["sessionReused"], false);
        named["meta"]["cwd"] = json!("/elsewhere");
        assert_eq!(send(&s, &named).unwrap()["sessionReused"], true);
    }

    #[test]
    fn open_starts_the_app_and_shows_its_screen() {
        let (s, p) = server();
        let got = send(&s, &call("open", &["demo"], json!({}))).unwrap();
        assert_eq!(done(&p), [launch("com.example.demo")]);
        assert_eq!(got["appBundleId"], "com.example.demo");
        assert_eq!(got["message"], "Opened: Demo");
        assert_eq!(got["snapshot"]["nodes"][3]["label"], "Sign in");
        let args = json!({ "launchArgs": ["-reset", "YES"], "snapshot": false });
        let got = send(&s, &call("open", &["com.example.demo"], args)).unwrap();
        assert!(got.get("snapshot").is_none());
        assert_eq!(
            done(&p),
            [
                Act::Terminate("com.example.demo".into()),
                Act::Launch {
                    bundle: "com.example.demo".into(),
                    args: vec!["-reset".into(), "YES".into()],
                },
            ]
        );
        // no app named: the session's
        send(&s, &call("open", &[], json!({ "relaunch": true }))).unwrap();
        assert_eq!(done(&p).len(), 2);
        // an app that is not in front is no failure of `open`, but it is said
        let got = send(&s, &call("open", &["Settings"], json!({}))).unwrap();
        assert_eq!(
            got["snapshot"]["warnings"],
            json!(["com.apple.Preferences is not in front"])
        );
    }

    #[test]
    fn open_waits_for_an_app_that_is_still_starting() {
        let (s, p) = server();
        let starting = || {
            let mut s = screen(&[]);
            s.app_not_answering = true;
            s
        };
        // at first the app that was in front before still is
        let before = || {
            let mut s = login();
            s.app = Some("com.apple.Preferences".into());
            s
        };
        let looks = (0..8).map(|_| before()).chain((0..8).map(|_| starting()));
        p.first.lock().unwrap().extend(looks);
        let got = send(&s, &call("open", &["Demo"], json!({}))).unwrap();
        assert_eq!(got["snapshot"]["nodes"].as_array().unwrap().len(), 4);
        assert_eq!(got["snapshot"].get("warnings"), None);
        assert!(p.first.lock().unwrap().is_empty());
    }

    #[test]
    fn open_takes_urls_that_a_phone_can_open() {
        let (s, p) = server();
        for (words, runtime) in [
            (&["demo://home"][..], Value::Null),
            (&["Demo", "https://example.com/a?b=c"], Value::Null),
            (&["Demo"], json!({ "launchUrl": "demo://home" })),
        ] {
            let mut c = call("open", words, json!({}));
            c["runtime"] = runtime;
            send(&s, &c).unwrap();
            assert!(
                matches!(done(&p).last(), Some(Act::OpenUrl(_))),
                "{words:?}"
            );
        }
        // a web link is Safari's, and the session's app is what is closed at the end
        let got = send(&s, &call("open", &["https://example.com"], json!({}))).unwrap();
        assert_eq!(got["appBundleId"], SAFARI);
        assert_eq!(got["message"], "Opened: https://example.com");
        let got = send(&s, &call("open", &["demo://home"], json!({}))).unwrap();
        assert_eq!(got["appBundleId"], "com.example.demo");
        done(&p);
        send(&s, &call("close", &[], json!({}))).unwrap();
        assert_eq!(done(&p), [Act::Terminate("com.example.demo".into())]);
        for words in [
            &["file:///etc/passwd"][..],
            &["FILE:/etc/passwd"],
            &["Demo", "FILE:/etc/passwd"],
        ] {
            let f = send(&s, &call("open", words, json!({}))).unwrap_err();
            assert_eq!(f.code, "INVALID_ARGS", "{words:?}");
        }
        let mut c = call("open", &["Demo"], json!({}));
        c["runtime"] = json!({ "launchUrl": "--help" });
        assert_eq!(send(&s, &c).unwrap_err().code, "INVALID_ARGS");
        assert!(done(&p).is_empty());
    }

    #[test]
    fn an_app_that_cannot_be_opened_leaves_the_phone_free() {
        let (s, p) = server();
        let f = send(&s, &call("open", &["Nope"], json!({}))).unwrap_err();
        assert_eq!(f.code, "APP_NOT_INSTALLED");
        let f = send(&s, &call("open", &["Twin"], json!({}))).unwrap_err();
        assert!(f.message.contains("com.example.two, com.example.twin"));
        *p.fails.lock().unwrap() = Some("it did not start".into());
        let f = send(&s, &call("open", &["Demo"], json!({}))).unwrap_err();
        assert_eq!(
            (f.code, f.message.as_str()),
            ("COMMAND_FAILED", "it did not start")
        );
        let all = send(&s, &call("session_list", &[], json!({}))).unwrap();
        assert_eq!(all["sessions"], json!([]));
    }

    #[test]
    fn close_stops_what_open_started() {
        let (s, p) = server();
        send(&s, &call("open", &["Demo"], json!({}))).unwrap();
        done(&p);
        send(&s, &call("close", &["Settings"], json!({}))).unwrap();
        assert_eq!(done(&p), [Act::Terminate("com.apple.Preferences".into())]);
        let got = send(&s, &call("close", &[], json!({ "shutdown": true }))).unwrap();
        assert_eq!(got["shutdown"]["success"], true);
        assert_eq!(done(&p), [Act::Terminate("com.example.demo".into())]);
        assert!(!p.phones.lock().unwrap()[0].running);
        let f = send(&s, &call("close", &[], json!({}))).unwrap_err();
        assert_eq!(f.code, "SESSION_NOT_FOUND");
    }

    #[test]
    fn close_does_its_work_while_nobody_else_is_at_the_phone() {
        let (s, p) = server();
        send(&s, &call("open", &["Demo"], json!({}))).unwrap();
        done(&p);
        let held = s.hold("p");
        let at_work = lock(&held);
        std::thread::scope(|t| {
            let close = t.spawn(|| send(&s, &call("close", &[], json!({}))));
            std::thread::sleep(Duration::from_millis(100));
            assert!(done(&p).is_empty());
            let all = send(&s, &call("session_list", &[], json!({}))).unwrap();
            assert_eq!(all["sessions"][0]["name"], "default");
            drop(at_work);
            close.join().unwrap().unwrap();
        });
        assert_eq!(done(&p), [Act::Terminate("com.example.demo".into())]);
    }

    #[test]
    fn install_takes_only_what_was_uploaded() {
        let (s, p) = server();
        let mut c = call("install", &["Demo", "/home/me/Demo.app"], json!({}));
        for upload in [Value::Null, json!("/etc/passwd"), json!("")] {
            c["meta"]["uploadedArtifactId"] = upload;
            assert!(send(&s, &c).is_err());
        }
        c["meta"]["uploadedArtifactId"] = json!(upload(&s.files, b"no app"));
        let f = send(&s, &c).unwrap_err();
        assert!(f.hint.unwrap().contains(".app folder"));
        let source = call("install_source", &[], json!({}));
        assert_eq!(send(&s, &source).unwrap_err().code, "UNSUPPORTED_OPERATION");
        assert!(done(&p).is_empty());

        let app = archive(&s.files, |d| {
            let app = d.join("Demo.app");
            std::fs::create_dir(&app).unwrap();
            let mut info = plist::Dictionary::new();
            info.insert("CFBundleIdentifier".into(), "com.example.demo".into());
            plist::Value::Dictionary(info)
                .to_file_xml(app.join("Info.plist"))
                .unwrap();
        });
        c["meta"]["uploadedArtifactId"] = json!(upload(&s.files, &app));
        let got = send(&s, &c).unwrap();
        assert_eq!(got["bundleId"], "com.example.demo");
        assert_eq!(got["message"], "Installed: com.example.demo");
        let acts = done(&p);
        assert!(
            matches!(&acts[..], [Act::Install(a)] if a.ends_with("Demo.app")),
            "{acts:?}"
        );
        // an upload is good for one install, and a reinstall starts without the app's data
        assert!(send(&s, &c).is_err());
        c["command"] = json!("reinstall");
        c["meta"]["uploadedArtifactId"] = json!(upload(&s.files, &app));
        send(&s, &c).unwrap();
        assert_eq!(done(&p)[0], Act::Uninstall("com.example.demo".into()));
    }

    #[test]
    fn another_sessions_phone_is_left_alone() {
        let (s, p) = server();
        send(&s, &call("open", &["Demo"], json!({}))).unwrap();
        done(&p);
        for (command, words) in [
            ("uninstall", &["Demo"][..]),
            ("push", &["Demo", "{}"]),
            ("settings", &["appearance", "dark"]),
            ("shutdown", &[]),
            ("boot", &[]),
        ] {
            let mut c = call(command, words, json!({}));
            c["meta"]["cwd"] = json!("/elsewhere");
            assert_eq!(send(&s, &c).unwrap_err().code, "DEVICE_IN_USE", "{command}");
        }
        assert!(done(&p).is_empty());
        let mut c = call("apps", &[], json!({ "appsFilter": "all" }));
        c["meta"]["cwd"] = json!("/elsewhere");
        let apps = send(&s, &c).unwrap();
        assert_eq!(apps["apps"][4], "Settings (com.apple.Preferences)");
        // nor can a session's own phone be shut down under it
        let f = send(&s, &call("shutdown", &[], json!({}))).unwrap_err();
        assert!(f.hint.unwrap().contains("close --shutdown"));
    }

    #[test]
    fn a_push_is_json_and_not_a_file() {
        let (s, p) = server();
        let push = |payload: &str| send(&s, &call("push", &["Demo", payload], json!({})));
        assert_eq!(push("/etc/passwd").unwrap_err().code, "INVALID_ARGS");
        let payload = r#"{"aps":{"alert":"Hi"}}"#;
        assert_eq!(push(payload).unwrap()["bundleId"], "com.example.demo");
        assert_eq!(
            done(&p),
            [Act::Push {
                bundle: "com.example.demo".into(),
                payload: payload.into()
            }]
        );
    }

    #[test]
    fn settings_become_agent_sims_own() {
        let set = |words: &[&str]| setting(words, Some("a.b".into()));
        let privacy = |action, service: &str| Act::Privacy {
            action,
            service: service.into(),
            bundle: "a.b".into(),
        };
        for (words, want) in [
            (
                &["permission", "grant", "camera"][..],
                privacy("grant", "camera"),
            ),
            (
                &["permission", "deny", "photos"],
                privacy("revoke", "photos"),
            ),
            (
                &["permission", "reset", "photos", "full"],
                privacy("reset", "photos"),
            ),
            (
                &["permission", "grant", "photos", "limited"],
                privacy("grant", "photos-add"),
            ),
            (&["location", "off"], privacy("revoke", "location")),
            (
                &["location", "set", "37.3", "-122"],
                Act::Location(37.3, -122.0),
            ),
            (&["appearance", "dark"], Act::Appearance("dark")),
        ] {
            assert_eq!(set(words).unwrap().1, want, "{words:?}");
        }
        for words in [
            &["permission", "grant", "notifications"][..],
            &["appearance", "toggle"],
            &["wifi", "off"],
            &[],
        ] {
            assert_eq!(
                set(words).unwrap_err().code,
                "UNSUPPORTED_OPERATION",
                "{words:?}"
            );
        }
        let mode = set(&["permission", "grant", "photos", "some"]).unwrap_err();
        assert_eq!(mode.code, "INVALID_ARGS");
        assert_eq!(
            setting(&["location", "on"], None).unwrap_err().code,
            "INVALID_ARGS"
        );
    }

    #[test]
    fn what_is_not_served_is_said_by_name() {
        let (s, p) = server();
        send(&s, &call("open", &["Demo"], json!({}))).unwrap();
        done(&p);
        let scope = json!({ "snapshotScope": "Email" });
        let f = send(&s, &call("press", &["@e4"], scope)).unwrap_err();
        assert_eq!(f.code, "UNSUPPORTED_OPERATION");
        assert!(f.message.contains("snapshotScope") && f.message.contains("press"));
        // one that is off, or is about the client, is no reason to refuse
        let fine =
            json!({ "snapshotScope": false, "count": null, "verbose": true, "stateDir": "/x" });
        send(&s, &call("press", &["@e4"], fine)).unwrap();
        let f = send(&s, &call("replay", &["a.ad"], json!({}))).unwrap_err();
        assert!(f.message.contains("daemon"));
        let f = send(
            &s,
            &call("open", &["Demo"], json!({ "platform": "android" })),
        )
        .unwrap_err();
        assert_eq!(f.code, "UNSUPPORTED_PLATFORM");
        // and what is listed as served is served
        let got = send(&s, &call("capabilities", &[], json!({}))).unwrap();
        for command in got["availableCommands"].as_array().unwrap() {
            let command = match command.as_str().unwrap() {
                "session" => "session_list",
                c => c,
            };
            let said = send(&s, &call(command, &[], json!({})));
            let message = said.err().map(|f| f.message).unwrap_or_default();
            assert!(!message.contains("does not serve the command"), "{command}");
        }
    }
}
