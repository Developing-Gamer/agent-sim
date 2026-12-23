//! `agent-sim mcp`: agent-sim's commands as Model Context Protocol tools, over stdio (JSON-RPC, one message per
//! line), for Claude Code, Cursor, Codex and other MCP clients.
//!
//! Actions that change the screen (tap, type, scroll, swipe, press, launch, open) answer with a fresh snapshot once the
//! screen settles (it stops moving, read from the frame ring: no fixed sleep), so an agent sees the result without
//! another call. When the elements are the ones this session last showed, the answer says so and lists only those that
//! changed, if they are few; with `agent-sim mcp --diff` it also is only what changed where some elements are new or gone.
//! An element keeps its reference (`@e3`) from one snapshot to the next.

use crate::ax;
use crate::cmd;
use crate::device::Device;
use crate::last;
use crate::refs;
use crate::ring::{Ring, Settle, Settled};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const PROTOCOL: &str = "2025-06-18";

/// The tools, as `tools/list` answers. A client puts all of this in front of the model on every turn, so each word is
/// paid for again and again: say what the names do not, and say it once (`device`, the same everywhere, in the first).
fn tools() -> Value {
    let tool = |name: &str, description: &str, props: Value, required: &[&str]| {
        let mut p = props.as_object().cloned().unwrap_or_default();
        p.insert(
            "device".into(),
            if name == "snapshot" {
                json!({"type": "string", "description": "The phone's name, when there are several (in every tool)"})
            } else {
                json!({"type": "string"})
            },
        );
        let mut schema = json!({"type": "object", "properties": p});
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        json!({"name": name, "description": description, "inputSchema": schema})
    };
    json!([
        tool(
            "snapshot",
            "Read the screen as text: one line per element (role, label, value, id, center) with a reference like @e3 for tap. Covers the app in front, system alerts, the home screen and the status bar.",
            json!({
                "no_occlusion": {"type": "boolean", "description": "Also list elements hidden behind opaque views"},
                "diff": {"type": "boolean", "description": "Only what changed since your last snapshot"}
            }),
            &[]
        ),
        tool(
            "screenshot",
            "The screen as an image, to check visual details; prefer snapshot. At the default scale a point in the image is the point tap takes (add the region's x and y).",
            json!({
                "format": {"type": "string", "enum": ["jpeg", "png"], "description": "Default jpeg"},
                "scale": {"type": "number", "description": "Pixels per screen point, default 1 (2 is full size)"},
                "region": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "[x, y, width, height] in screen points"},
                "quality": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Of the JPEG, default 75"}
            }),
            &[]
        ),
        tool(
            "tap",
            "Tap an element: its reference from the last snapshot (@e3), text its label, value or id contains, or a point \"x y\" in screen points.",
            json!({"target": {"type": "string"}, "hold_ms": {"type": "integer", "description": "600+ is a long press"}}),
            &["target"]
        ),
        tool(
            "type",
            "Type text into the field that has focus, or into the field that into names (@e3, its text, or \"x y\"; no tap needed). \\n presses Return.",
            json!({
                "text": {"type": "string"},
                "into": {"type": "string"},
                "replace": {"type": "boolean", "description": "With into: replace what the field holds"},
                "keys": {"type": "boolean", "description": "Send hardware key presses instead (ASCII only)"}
            }),
            &["text"]
        ),
        tool(
            "key",
            "Press a hardware keyboard key: a character, or return, escape, backspace, tab, space, up, down, left, right, shift, control, option, command. With action down and up it is held across calls, as games need.",
            json!({
                "name": {"type": "string"},
                "action": {"type": "string", "enum": ["press", "down", "up"], "description": "Default press"},
                "ms": {"type": "integer", "description": "How long a press holds it, default 60"}
            }),
            &["name"]
        ),
        tool(
            "wait",
            "Wait until the screen stops moving, at most seconds (default 5), then read it; with still=false, wait exactly seconds.",
            json!({
                "seconds": {"type": "number"},
                "still": {"type": "boolean", "description": "Default true"}
            }),
            &[]
        ),
        tool(
            "batch",
            "Run several tools in one call, in order, each once the screen has settled after the one before, and read the screen at the end. All steps are checked before any runs; it stops at the first that fails and says which. For steps whose outcome you are sure of (fill in a form, then submit).",
            json!({
                "steps": {"type": "array", "items": {"type": "object", "properties": {"tool": {"type": "string"}, "args": {"type": "object"}}, "required": ["tool"]}, "description": "[{\"tool\": \"type\", \"args\": {\"into\": \"Email\", \"text\": \"me@example.com\"}}, {\"tool\": \"tap\", \"args\": {\"target\": \"Sign in\"}}]"}
            }),
            &["steps"]
        ),
        tool(
            "scroll",
            "Scroll the content; down shows what is below.",
            json!({"direction": {"type": "string", "enum": ["up", "down", "left", "right"]}, "amount": {"type": "number", "description": "Default 1, about a third of the screen"}}),
            &["direction"]
        ),
        tool(
            "swipe",
            "Drag from (x1, y1) to (x2, y2) in screen points. From a screen edge it is a system gesture (up from the bottom edge goes home).",
            json!({"x1": {"type": "number"}, "y1": {"type": "number"}, "x2": {"type": "number"}, "y2": {"type": "number"}, "ms": {"type": "integer"}}),
            &["x1", "y1", "x2", "y2"]
        ),
        tool(
            "pinch",
            "Pinch with two fingers around (cx, cy): each goes from r1 to r2 screen points from there (r2 > r1 zooms in).",
            json!({
                "cx": {"type": "number"},
                "cy": {"type": "number"},
                "r1": {"type": "number"},
                "r2": {"type": "number"},
                "ms": {"type": "integer", "description": "Default 500"}
            }),
            &["cx", "cy", "r1", "r2"]
        ),
        tool(
            "orientation",
            "Turn the phone to an orientation, or say which it has (no name).",
            json!({"name": {"type": "string", "enum": cmd::ORIENTATIONS}}),
            &[]
        ),
        tool(
            "rotate",
            "Turn the phone 90 degrees left (counterclockwise) or right.",
            json!({"direction": {"type": "string", "enum": ["left", "right"]}}),
            &["direction"]
        ),
        tool(
            "press",
            "Press a hardware button: home, lock, volup, voldown, siri, action; or unlock, which wakes and opens a locked phone.",
            json!({"button": {"type": "string"}, "ms": {"type": "integer", "description": "How long to hold it, default 100"}}),
            &["button"]
        ),
        tool(
            "launch",
            "Start an app, or bring it to the front.",
            json!({
                "bundle_id": {"type": "string"},
                "logs": {"type": "boolean", "description": "Capture its os_log (restarts it when it runs)"},
                "env": {"type": "object", "additionalProperties": {"type": "string"}},
                "args": {"type": "array", "items": {"type": "string"}}
            }),
            &["bundle_id"]
        ),
        tool(
            "terminate",
            "Stop an app.",
            json!({"bundle_id": {"type": "string"}}),
            &["bundle_id"]
        ),
        tool(
            "appearance",
            "Switch the phone to light or dark mode.",
            json!({"mode": {"type": "string", "enum": ["light", "dark"]}}),
            &["mode"]
        ),
        tool(
            "status_bar",
            "Set what the status bar shows, for clean screenshots; clear puts it back.",
            json!({
                "time": {"type": "string", "description": "The clock's text, e.g. 9:41"},
                "battery": {"type": "integer", "minimum": 0, "maximum": 100},
                "charging": {"type": "boolean"},
                "clear": {"type": "boolean"}
            }),
            &[]
        ),
        tool(
            "clipboard",
            "Put text on the phone's clipboard, or read the text on it (no text given).",
            json!({"text": {"type": "string"}}),
            &[]
        ),
        tool(
            "logs",
            "An app's os_log messages (launch it with logs=true first) and the report of its last run, with a crash's cause.",
            json!({
                "bundle_id": {"type": "string"},
                "lines": {"type": "integer", "description": "The last so many, default 100"},
                "grep": {"type": "string", "description": "Only lines that contain this"}
            }),
            &["bundle_id"]
        ),
        tool(
            "test",
            "Run XCTest and XCUITest bundles, as xcodebuild test-without-building does (XCTest's frameworks come from Xcode): an xctestrun, an app (its unit tests), a test_bundle (logic tests), a ui_test_runner with its app, or an spm package directory. Returns the exit status (0 all passed, 1 a test failed, 2 nothing ran), XCTest's output, and the paths of results.json and junit.xml.",
            json!({
                "xctestrun": {"type": "string"},
                "app": {"type": "string"},
                "test_bundle": {"type": "string"},
                "ui_test_runner": {"type": "string"},
                "spm": {"type": "string"},
                "only_testing": {"type": "array", "items": {"type": "string"}},
                "skip_testing": {"type": "array", "items": {"type": "string"}},
                "junit": {"type": "string"}
            }),
            &[]
        ),
        tool(
            "install",
            "Install an app from a path on this machine or an http(s) URL: a simulator .app, an .ipa (device builds are converted; App Store downloads are encrypted and refused), or an archive holding one (.tar.gz, .zip).",
            json!({"path": {"type": "string"}}),
            &["path"]
        ),
        tool(
            "uninstall",
            "Remove an app.",
            json!({"bundle_id": {"type": "string"}}),
            &["bundle_id"]
        ),
        tool(
            "apps",
            "List the installed apps and their bundle ids; all=true adds the system's.",
            json!({"all": {"type": "boolean"}}),
            &[]
        ),
        tool(
            "open_url",
            "Open a URL: a web page in Safari, another scheme in the app that handles it (deep links).",
            json!({"url": {"type": "string"}}),
            &["url"]
        ),
        tool(
            "wait_for",
            "Wait until text is on screen (gone=true: until it is not). Returns its element, then the screen.",
            json!({"text": {"type": "string"}, "timeout": {"type": "number", "description": "Seconds, default 20"}, "gone": {"type": "boolean"}}),
            &["text"]
        ),
        tool(
            "location",
            "Set the phone's GPS position (latitude and longitude, in degrees), or clear it.",
            json!({
                "action": {"type": "string", "enum": ["set", "clear"]},
                "latitude": {"type": "number"},
                "longitude": {"type": "number"}
            }),
            &["action"]
        ),
        tool(
            "addmedia",
            "Add photos or videos to the photo library, from paths on this machine.",
            json!({"paths": {"type": "array", "items": {"type": "string"}}}),
            &["paths"]
        ),
        tool(
            "files",
            "The Files app's On My iPhone, for documents that apps open: push copies paths from this machine into it (or into its folder to), ls lists it (or its folder dir), rm removes path.",
            json!({
                "action": {"type": "string", "enum": ["push", "ls", "rm"]},
                "paths": {"type": "array", "items": {"type": "string"}},
                "to": {"type": "string"},
                "dir": {"type": "string"},
                "path": {"type": "string"}
            }),
            &["action"]
        ),
        tool(
            "privacy",
            "Grant, revoke or reset an app's permission without its prompt, as simctl privacy.",
            json!({
                "action": {"type": "string", "enum": ["grant", "revoke", "reset"]},
                "service": {"type": "string", "enum": cmd::PRIVACY_SERVICES},
                "bundle_id": {"type": "string", "description": "Not needed to reset a service for every app"}
            }),
            &["action", "service"]
        ),
        tool(
            "push",
            "Send an app a push notification.",
            json!({
                "bundle_id": {"type": "string", "description": "Or \"Simulator Target Bundle\" in the payload"},
                "payload": {"type": "object", "description": "APNs JSON with an aps object"}
            }),
            &["payload"]
        ),
        tool(
            "boot",
            "Boot the phone and wait for its home screen (15-40 s). It usually runs already.",
            json!({}),
            &[]
        ),
    ])
}

fn s<'a>(args: &'a Value, k: &str) -> Result<&'a str> {
    args.get(k)
        .and_then(Value::as_str)
        .with_context(|| format!("missing argument {k}"))
}
fn f(args: &Value, k: &str) -> Result<f64> {
    args.get(k)
        .and_then(Value::as_f64)
        .with_context(|| format!("missing number {k}"))
}
fn parse_env(args: &Value) -> Result<Vec<String>> {
    let Some(v) = args.get("env") else {
        return Ok(Vec::new());
    };
    let map = v
        .as_object()
        .context("env must be an object of string values")?;
    let mut out = Vec::with_capacity(map.len());
    for (k, val) in map {
        let s = val
            .as_str()
            .with_context(|| format!("env.{k} must be a string"))?;
        out.push(format!("{k}={s}"));
    }
    Ok(out)
}
fn parse_string_list(args: &Value, k: &str) -> Result<Vec<String>> {
    let Some(v) = args.get(k) else {
        return Ok(Vec::new());
    };
    let arr = v
        .as_array()
        .with_context(|| format!("{k} must be an array of strings"))?;
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .with_context(|| format!("{k} items must be strings"))
        })
        .collect()
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// What a session remembers between calls: the snapshot it last showed, per phone.
#[derive(Default)]
pub struct Session {
    shown: HashMap<PathBuf, ax::Snapshot>,
    /// Inside a batch: actions settle but do not read the screen (the batch reads it once at the end).
    quiet: bool,
    /// The next step of the batch types into a field, too: it waits itself for as long as it needs to.
    more_text: bool,
    /// Actions answer with what changed since the last snapshot this session showed (`agent-sim mcp --diff`).
    diff: bool,
}

impl Session {
    /// What an action answers with: the snapshot, or what changed since the last one shown, or one line when this
    /// session last showed the same elements (`moved`: the screen moved since the action, so something did happen).
    fn show(&mut self, dev: &Device, snap: ax::Snapshot, moved: bool) -> String {
        let last = self.shown.get(&dev.dir);
        if last.is_some_and(|l| ax::format(l) == ax::format(&snap)) {
            return if moved {
                "Same elements as the last snapshot (its @e references still hold).".into()
            } else {
                "The screen did not change: same elements as the last snapshot (its @e references still hold).".into()
            };
        }
        let text = match last
            .filter(|_| !self.diff)
            .and_then(|l| refs::except(&snap, l))
        {
            Some(lines) => format!(
                "Same elements as the last snapshot (its @e references still hold), except:\n{lines}"
            ),
            None => refs::since(&snap, last.filter(|_| self.diff)),
        };
        self.shown.insert(dev.dir.clone(), snap);
        text
    }
}

/// Runs an action, waits for the screen to settle, and answers with the action's result and the screen it led to.
/// When what it was for is not there, the error says what is: an agent asks for that next.
fn act(sess: &mut Session, dev: &Device, action: impl FnOnce() -> Result<String>) -> Result<Value> {
    let done = match action() {
        Err(e) if e.is::<ax::NotThere>() && !sess.quiet => match ax::snapshot(dev) {
            Ok(s) => bail!("{e:#}\n\n{}", sess.show(dev, s, true)),
            Err(_) => return Err(e),
        },
        done => done?,
    };
    if sess.quiet {
        let settled = (!sess.more_text).then(|| last::settle(dev)).flatten();
        return Ok(in_batch(done, settled));
    }
    let (settled, snap) = last::settle_reading(dev, || read_screen(dev));
    then_show(sess, dev, done, settled, snap)
}

/// The result of a batch's step, without the screen.
fn in_batch(done: String, settled: Option<Settled>) -> Value {
    let mut out = done;
    if let Some(s) = settled.filter(|s| s.seen && !s.quiet) {
        out.push_str(&format!(
            " (still changing after {:.1} s)",
            s.waited.as_secs_f64()
        ));
    }
    json!([{"type": "text", "text": out}])
}

/// The screen, for an answer. An app that is still starting does not answer yet: it is asked again, for up to 14 s (by
/// time and not so many times, as one that has not loaded the hook yet does not even take the question).
fn read_screen(dev: &Device) -> Result<ax::Snapshot> {
    let start = Instant::now();
    let mut snap = ax::snapshot(dev);
    while matches!(&snap, Ok(s) if s.app_not_answering || s.modal_not_answering)
        && start.elapsed() < Duration::from_secs(14)
    {
        std::thread::sleep(Duration::from_millis(400));
        snap = ax::snapshot(dev);
    }
    snap
}

/// The result of something that was waited for, then the screen.
fn then_snapshot(
    sess: &mut Session,
    dev: &Device,
    done: String,
    settled: Option<Settled>,
) -> Result<Value> {
    if sess.quiet {
        return Ok(in_batch(done, settled));
    }
    then_show(sess, dev, done, settled, read_screen(dev))
}

/// The result of an action, then the screen it led to.
fn then_show(
    sess: &mut Session,
    dev: &Device,
    done: String,
    settled: Option<Settled>,
    snap: Result<ax::Snapshot>,
) -> Result<Value> {
    let mut out = done;
    if let Some(s) = settled.filter(|s| s.seen && !s.quiet) {
        out.push_str(&format!(
            "\n(the screen was still changing after {:.1} s: an animation or a video; snapshot again to see it later)",
            s.waited.as_secs_f64()
        ));
    }
    let snap = match snap {
        Ok(s) => sess.show(dev, s, settled.is_none_or(|s| s.changed)),
        Err(e) => format!("(no snapshot: {e:#})"),
    };
    Ok(json!([{"type": "text", "text": format!("{out}\n\n{snap}")}]))
}

/// Runs `steps` in order with one snapshot at the end. Every step is checked against the tools' schemas first, so a
/// typo does not leave the phone half way through.
/// Whether `v` fits the JSON schema `p` (type, enum, bounds, items): a batch checks its steps with it before any runs.
fn fits(p: &Value, v: &Value) -> std::result::Result<(), String> {
    let ty = p["type"].as_str().unwrap_or("");
    let ok = match ty {
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.as_f64().is_some_and(|f| f.fract() == 0.0),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    };
    if !ok {
        return Err(format!(
            "must be a{} {ty} (got {v})",
            if ty == "integer" || ty == "array" || ty == "object" {
                "n"
            } else {
                ""
            }
        ));
    }
    if let Some(choices) = p["enum"].as_array() {
        if !choices.contains(v) {
            return Err(format!(
                "must be one of {} (got {v})",
                Value::Array(choices.clone())
            ));
        }
    }
    if let Some(f) = v.as_f64() {
        if p["minimum"].as_f64().is_some_and(|m| f < m)
            || p["maximum"].as_f64().is_some_and(|m| f > m)
        {
            return Err(format!("is out of range (got {v})"));
        }
    }
    if let Some(items) = v.as_array() {
        if p["minItems"]
            .as_u64()
            .is_some_and(|m| (items.len() as u64) < m)
            || p["maxItems"]
                .as_u64()
                .is_some_and(|m| (items.len() as u64) > m)
        {
            return Err(format!(
                "has the wrong number of items (got {})",
                items.len()
            ));
        }
        for item in items {
            fits(&p["items"], item).map_err(|e| format!("item {e}"))?;
        }
    }
    if let (Some(o), Some(extra)) = (v.as_object(), p.get("additionalProperties")) {
        for item in o.values() {
            fits(extra, item).map_err(|e| format!("value {e}"))?;
        }
    }
    Ok(())
}

fn batch(sess: &mut Session, dev_name: &str, args: &Value) -> Result<Value> {
    let steps = args
        .get("steps")
        .and_then(Value::as_array)
        .context("steps must be an array of {tool, args}")?;
    if steps.is_empty() {
        bail!("steps is empty");
    }
    let list = tools();
    let mut plan = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        let name = step
            .get("tool")
            .and_then(Value::as_str)
            .with_context(|| format!("step {n} has no tool"))?;
        if name == "batch" {
            bail!("step {n}: a batch cannot hold a batch");
        }
        let schema = list
            .as_array()
            .and_then(|a| a.iter().find(|t| t["name"] == name))
            .with_context(|| format!("step {n}: no tool {name:?}"))?;
        let mut a = step.get("args").cloned().unwrap_or_else(|| json!({}));
        let obj = a
            .as_object_mut()
            .with_context(|| format!("step {n} ({name}): args must be an object"))?;
        for req in schema["inputSchema"]["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !obj.contains_key(req) {
                bail!("step {n} ({name}): missing argument {req}");
            }
        }
        if let Some(props) = schema["inputSchema"]["properties"].as_object() {
            for (k, v) in obj.iter() {
                if let Some(p) = props.get(k) {
                    fits(p, v).map_err(|e| anyhow::anyhow!("step {n} ({name}): {k} {e}"))?;
                }
            }
        }
        obj.entry("device")
            .or_insert_with(|| Value::String(dev_name.to_string()));
        plan.push((name, a));
    }
    sess.quiet = true;
    let mut lines = Vec::new();
    let mut images = Vec::new();
    let mut failed = None;
    let text = |(name, a): &(&str, Value)| {
        let has_return = |t: &str| t.contains('\n') || t.contains("\\n");
        *name == "type" && !a["text"].as_str().is_some_and(has_return)
    };
    for (i, (name, a)) in plan.iter().enumerate() {
        sess.more_text = text(&plan[i]) && plan.get(i + 1).is_some_and(|(next, _)| *next == "type");
        match call(sess, dev_name, name, a) {
            Ok(content) => {
                for c in content.as_array().into_iter().flatten() {
                    match c.get("text").and_then(Value::as_str) {
                        Some(t) => lines.push(format!("{}. {name}: {t}", i + 1)),
                        None => images.push(c.clone()),
                    }
                }
            }
            Err(e) => {
                failed = Some(format!(
                    "{}. {name} failed: {e:#} (the {} steps after it did not run)",
                    i + 1,
                    plan.len() - i - 1
                ));
                break;
            }
        }
    }
    sess.quiet = false;
    sess.more_text = false;
    let ok = failed.is_none();
    lines.extend(failed);
    let dev = Device::find(dev_name)?;
    let mut content = then_snapshot(sess, &dev, lines.join("\n"), None)?;
    if let Some(arr) = content.as_array_mut() {
        arr.extend(images);
    }
    if ok {
        Ok(content)
    } else {
        // the steps that ran and the screen they left, as the error
        bail!("{}", content[0]["text"].as_str().unwrap_or_default())
    }
}

/// A region given as [x, y, width, height].
fn region(args: &Value) -> Result<Option<[f64; 4]>> {
    let Some(v) = args.get("region") else {
        return Ok(None);
    };
    let a: Vec<f64> = v
        .as_array()
        .context("region must be [x, y, width, height]")?
        .iter()
        .filter_map(Value::as_f64)
        .collect();
    match a[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Ok(Some([x, y, w, h])),
        _ => {
            bail!("region must be [x, y, width, height] in screen points, width and height above 0")
        }
    }
}

fn call(sess: &mut Session, default_device: &str, name: &str, args: &Value) -> Result<Value> {
    let dev_name = args
        .get("device")
        .and_then(Value::as_str)
        .unwrap_or(default_device)
        .to_string();
    if name == "batch" {
        return batch(sess, &dev_name, args);
    }
    if name == "boot" {
        cmd::up(&dev_name)?;
        let dev = Device::find(&dev_name)?;
        let settled = Ring::new(&dev.ring_path()?).settle(
            None,
            Settle {
                react: Duration::ZERO,
                quiet: Duration::from_millis(500),
                min: Duration::ZERO,
                cap: Duration::from_secs(5),
            },
        );
        return then_snapshot(sess, &dev, format!("{dev_name} is up"), Some(settled));
    }
    let dev = Device::find(&dev_name)?;
    let text = |t: String| Ok(json!([{"type": "text", "text": t}]));
    match name {
        "snapshot" => {
            let set = |k: &str| args.get(k).and_then(Value::as_bool).unwrap_or(false);
            let how = ax::Options {
                no_occlusion: set("no_occlusion"),
                ..Default::default()
            };
            let snap = cmd::settled(&dev, how)?;
            let last = sess.shown.get(&dev.dir).filter(|_| set("diff"));
            let out = refs::since(&snap, last);
            sess.shown.insert(dev.dir.clone(), snap);
            text(out)
        }
        "screenshot" => {
            let jpeg = match args.get("format").and_then(Value::as_str) {
                None | Some("jpeg") | Some("jpg") => Some(
                    args.get("quality")
                        .and_then(Value::as_u64)
                        .unwrap_or(75)
                        .clamp(1, 100) as u8,
                ),
                Some("png") => None,
                Some(other) => bail!("format must be jpeg or png (got {other:?})"),
            };
            let img = cmd::screenshot_image(
                &dev,
                cmd::Shot {
                    jpeg,
                    scale: Some(args.get("scale").and_then(Value::as_f64).unwrap_or(1.0)),
                    region: region(args)?,
                },
            )?;
            Ok(json!([{
                "type": "image",
                "mimeType": img.mime,
                "data": b64(&img.bytes),
            }]))
        }
        "tap" => {
            let target: Vec<String> = s(args, "target")?
                .split_whitespace()
                .map(str::to_string)
                .collect();
            let target = if target.len() == 2 && target.iter().all(|t| t.parse::<f64>().is_ok()) {
                target
            } else {
                vec![s(args, "target")?.to_string()]
            };
            let hold = args.get("hold_ms").and_then(Value::as_u64).unwrap_or(80);
            act(sess, &dev, || cmd::tap(&dev, &target, hold))
        }
        "type" => {
            let keys = args.get("keys").and_then(Value::as_bool).unwrap_or(false);
            let t = s(args, "text")?.replace("\\n", "\n");
            match args.get("into").and_then(Value::as_str) {
                Some(into) => {
                    let replace = args
                        .get("replace")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    act(sess, &dev, || {
                        cmd::fill(&dev, &cmd::target_words(into), &t, replace)
                    })
                }
                None => act(sess, &dev, || cmd::type_text(&dev, &t, keys)),
            }
        }
        "key" => {
            let name = s(args, "name")?;
            let action = match args.get("action").and_then(Value::as_str) {
                None | Some("press") => {
                    cmd::KeyAction::Press(args.get("ms").and_then(Value::as_u64).unwrap_or(60))
                }
                Some("down") => cmd::KeyAction::Down,
                Some("up") => cmd::KeyAction::Up,
                Some(other) => bail!("action must be press, down or up (got {other:?})"),
            };
            act(sess, &dev, || cmd::key(&dev, name, action))
        }
        "wait" => {
            let secs = args
                .get("seconds")
                .and_then(Value::as_f64)
                .unwrap_or(5.0)
                .clamp(0.0, 600.0);
            if args.get("still").and_then(Value::as_bool).unwrap_or(true) {
                let settled = Ring::new(&dev.ring_path()?).settle(
                    None,
                    Settle {
                        quiet: Duration::from_millis(400),
                        cap: Duration::from_secs_f64(secs),
                        ..Settle::ACTION
                    },
                );
                let done = format!("waited {:.1} s", settled.waited.as_secs_f64());
                then_snapshot(sess, &dev, done, Some(settled))
            } else {
                std::thread::sleep(Duration::from_secs_f64(secs));
                then_snapshot(sess, &dev, format!("waited {secs:.1} s"), None)
            }
        }
        "scroll" => {
            let amount = args.get("amount").and_then(Value::as_f64).unwrap_or(1.0);
            let dir = s(args, "direction")?;
            act(sess, &dev, || cmd::scroll(&dev, dir, amount))
        }
        "swipe" => {
            let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(300);
            let (from, to) = (
                (f(args, "x1")?, f(args, "y1")?),
                (f(args, "x2")?, f(args, "y2")?),
            );
            act(sess, &dev, || cmd::swipe(&dev, from, to, ms))
        }
        "pinch" => {
            let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(500);
            let (cx, cy, r1, r2) = (
                f(args, "cx")?,
                f(args, "cy")?,
                f(args, "r1")?,
                f(args, "r2")?,
            );
            act(sess, &dev, || cmd::pinch(&dev, cx, cy, r1, r2, ms))
        }
        "orientation" => match args.get("name").and_then(Value::as_str) {
            Some(n) => act(sess, &dev, || cmd::set_orientation(&dev, Some(n))),
            None => text(cmd::set_orientation(&dev, None)?),
        },
        "rotate" => {
            let dir = s(args, "direction")?;
            act(sess, &dev, || cmd::rotate_device(&dev, dir))
        }
        "press" => {
            let button = s(args, "button")?;
            let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(100);
            act(sess, &dev, || cmd::press(&dev, button, ms))
        }
        "launch" => {
            let logs = args.get("logs").and_then(Value::as_bool).unwrap_or(false);
            let env = parse_env(args)?;
            let app_args = parse_string_list(args, "args")?;
            let bundle = s(args, "bundle_id")?;
            act(sess, &dev, || {
                cmd::launch(&dev, bundle, logs, &env, &app_args)
            })
        }
        "terminate" => text(cmd::terminate(&dev, s(args, "bundle_id")?)?),
        "appearance" => {
            let mode = s(args, "mode")?;
            act(sess, &dev, || cmd::appearance(&dev, mode))
        }
        "status_bar" => text(cmd::status_bar(
            &dev,
            args.get("time").and_then(Value::as_str),
            args.get("battery")
                .and_then(Value::as_u64)
                .map(|b| b.min(100) as u8),
            args.get("charging")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            args.get("clear").and_then(Value::as_bool).unwrap_or(false),
        )?),
        "clipboard" => text(cmd::clipboard(
            &dev,
            args.get("text").and_then(Value::as_str),
        )?),
        "logs" => text(cmd::logs(
            &dev,
            s(args, "bundle_id")?,
            args.get("lines").and_then(Value::as_u64).unwrap_or(100) as usize,
            args.get("grep").and_then(Value::as_str),
        )?),
        "test" => {
            let st = |k: &str| args.get(k).and_then(Value::as_str).map(String::from);
            let list = |k: &str| -> Vec<String> {
                args.get(k)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let a = cmd::test_args(&cmd::TestRun {
                xctestrun: st("xctestrun"),
                app: st("app"),
                test_bundle: st("test_bundle"),
                ui_test_runner: st("ui_test_runner"),
                spm: st("spm"),
                only_testing: list("only_testing"),
                skip_testing: list("skip_testing"),
                junit: st("junit"),
            })?;
            text(cmd::test_captured(&dev, &a)?)
        }
        "install" => text(cmd::install(&dev, &PathBuf::from(s(args, "path")?))?),
        "uninstall" => text(cmd::uninstall(&dev, s(args, "bundle_id")?)?),
        "apps" => text(cmd::apps(
            &dev,
            args.get("all").and_then(Value::as_bool).unwrap_or(false),
        )?),
        "open_url" => {
            let url = s(args, "url")?;
            act(sess, &dev, || cmd::open_url(&dev, url))
        }
        "wait_for" => {
            let t = args.get("timeout").and_then(Value::as_f64).unwrap_or(20.0);
            let (found, snap) = cmd::wait_seeing(
                &dev,
                s(args, "text")?,
                Duration::from_secs_f64(t.clamp(0.0, 600.0)),
                args.get("gone").and_then(Value::as_bool).unwrap_or(false),
            )?;
            match found {
                _ if sess.quiet => Ok(in_batch(found?, None)),
                Ok(found) => then_show(sess, &dev, found, None, Ok(snap)),
                Err(late) => bail!("{late:#}\n\n{}", sess.show(&dev, snap, true)),
            }
        }
        "location" => match s(args, "action")? {
            "set" => text(cmd::location_set(
                &dev,
                f(args, "latitude")?,
                f(args, "longitude")?,
            )?),
            "clear" => text(cmd::location_clear(&dev)?),
            other => bail!("location action must be set or clear (got {other:?})"),
        },
        "addmedia" => {
            let paths: Vec<PathBuf> = args
                .get("paths")
                .and_then(Value::as_array)
                .context("missing array paths")?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(PathBuf::from)
                        .context("paths entries must be strings")
                })
                .collect::<Result<_>>()?;
            text(cmd::addmedia(&dev, &paths)?)
        }
        "files" => match s(args, "action")? {
            "push" => {
                let paths: Vec<PathBuf> = args
                    .get("paths")
                    .and_then(Value::as_array)
                    .context("push needs an array paths")?
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(PathBuf::from)
                            .context("paths entries must be strings")
                    })
                    .collect::<Result<_>>()?;
                text(crate::files::push(
                    &dev,
                    &paths,
                    args.get("to").and_then(Value::as_str),
                )?)
            }
            "ls" => text(crate::files::ls(
                &dev,
                args.get("dir").and_then(Value::as_str),
            )?),
            "rm" => text(crate::files::rm(&dev, s(args, "path")?)?),
            other => bail!("files action must be push, ls or rm (got {other:?})"),
        },
        "privacy" => text(cmd::privacy(
            &dev,
            s(args, "action")?,
            s(args, "service")?,
            args.get("bundle_id").and_then(Value::as_str),
        )?),
        "push" => {
            let payload_val = args.get("payload").context("missing argument payload")?;
            let bytes = match payload_val {
                Value::String(s) => s.as_bytes().to_vec(),
                other => serde_json::to_vec(other)?,
            };
            text(cmd::push_json(
                &dev,
                args.get("bundle_id").and_then(Value::as_str),
                &bytes,
            )?)
        }
        _ => bail!("unknown tool {name}"),
    }
}

fn reply(out: &mut impl Write, id: &Value, result: Result<Value, (i64, String)>) -> Result<()> {
    let msg = match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    };
    writeln!(out, "{msg}")?;
    out.flush()?;
    Ok(())
}

pub fn run(default_device: &str, diff: bool) -> Result<()> {
    let mut sess = Session {
        diff,
        ..Session::default()
    };
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                reply(
                    &mut out,
                    &Value::Null,
                    Err((-32700, format!("parse error: {e}"))),
                )?;
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else {
            continue; // a notification (initialized, cancelled): nothing to answer
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "agent-sim", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": if diff {
                        "agent-sim drives an iOS simulator. Read the screen with snapshot (text, with @e references), act with tap/type/scroll/press, and install, launch and stop apps. Actions return what changed on the screen since the last answer; snapshot returns all of it."
                    } else {
                        "agent-sim drives an iOS simulator. Read the screen with snapshot (text, with @e references), act with tap/type/scroll/press, and install, launch and stop apps. Actions return the screen that follows, or when its elements are the same as before only those that changed; snapshot returns all of it."
                    },
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                Ok(match call(&mut sess, default_device, name, &args) {
                    Ok(content) => json!({"content": content}),
                    Err(e) => {
                        json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true})
                    }
                })
            }
            _ => Err((-32601, format!("unknown method {method}"))),
        };
        reply(&mut out, &id, result)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn a_batch_is_checked_before_any_step_runs() {
        let mut sess = Session::default();
        let err = |steps: Value| {
            format!(
                "{:#}",
                batch(
                    &mut Session::default(),
                    "nophone",
                    &json!({ "steps": steps })
                )
                .unwrap_err()
            )
        };
        let e = err(json!([{"tool": "press", "args": {"button": "home"}}, {"tool": "tapp"}]));
        assert!(e.contains("step 2") && e.contains("tapp"), "{e}");
        let e = err(json!([{"tool": "tap", "args": {}}]));
        assert!(e.contains("missing argument target"), "{e}");
        let e = err(
            json!([{"tool": "press", "args": {"button": "home"}}, {"tool": "type", "args": {"text": 42}}]),
        );
        assert!(e.contains("step 2 (type): text must be a string"), "{e}");
        let e = err(json!([{"tool": "scroll", "args": {"direction": "sideways"}}]));
        assert!(e.contains("direction must be one of"), "{e}");
        let e = err(json!([{"tool": "screenshot", "args": {"region": [1, 2, 3]}}]));
        assert!(e.contains("region has the wrong number"), "{e}");
        let e = err(json!([{"tool": "press", "args": {"button": "home", "ms": "long"}}]));
        assert!(e.contains("ms must be an integer"), "{e}");
        let e = err(json!([{"tool": "batch", "args": {"steps": []}}]));
        assert!(e.contains("cannot hold a batch"), "{e}");
        assert!(batch(&mut sess, "nophone", &json!({"steps": []})).is_err());
        assert!(!sess.quiet);
    }

    #[test]
    fn every_tool_has_a_schema() {
        let list = tools();
        let arr = list.as_array().unwrap();
        for t in arr {
            assert!(t["name"].is_string());
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        let names: Vec<&str> = arr.iter().filter_map(|t| t["name"].as_str()).collect();
        for want in [
            "snapshot",
            "screenshot",
            "tap",
            "type",
            "scroll",
            "swipe",
            "pinch",
            "orientation",
            "rotate",
            "press",
            "launch",
            "terminate",
            "appearance",
            "status_bar",
            "clipboard",
            "logs",
            "test",
            "install",
            "uninstall",
            "apps",
            "open_url",
            "wait_for",
            "location",
            "addmedia",
            "files",
            "privacy",
            "push",
            "boot",
            "key",
            "wait",
            "batch",
        ] {
            assert!(names.contains(&want), "missing MCP tool {want}");
        }
        let type_tool = arr.iter().find(|t| t["name"] == "type").unwrap();
        assert!(
            type_tool["inputSchema"]["properties"]["keys"].is_object(),
            "type tool missing keys option in schema"
        );
        // every agent pays for this on every turn
        let size = list.to_string().len();
        assert!(size < 12_000, "the list of tools has grown to {size} bytes");
    }
}
