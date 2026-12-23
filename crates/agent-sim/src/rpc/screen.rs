//! A snapshot as agent-device reads it: its nodes, one line for each, and the refs a session may act on.

use super::Fail;
use crate::ax::Element;
use serde_json::{Value, json};

/// What agent-device calls an element: its class, then its kind and the older names `role=` still takes.
fn class(e: &Element) -> (&'static str, &'static [&'static str]) {
    match e.role.as_str() {
        "button" => ("Button", &["button"]),
        "link" => ("Link", &["link"]),
        "textfield" => ("TextField", &["text-field", "textfield"]),
        "text" => ("StaticText", &["text", "statictext"]),
        "heading" => ("StaticText", &["heading", "text", "statictext"]),
        "image" => ("Image", &["image"]),
        "key" => ("Key", &["key"]),
        // a slider, a picker or a stepper: iOS says of all three only that a swipe adjusts them
        "adjustable" => ("Adjustable", &["adjustable", "slider"]),
        // an app on the home screen
        "app" => ("Icon", &["icon"]),
        _ => ("Other", &["other"]),
    }
}

pub fn roles(e: &Element) -> &'static [&'static str] {
    class(e).1
}

fn has(e: &Element, state: &str) -> bool {
    e.states.iter().any(|s| s == state)
}

/// One element as a node. All are at the top: agent-sim's snapshot has no containers.
pub fn node(index: usize, e: &Element) -> Value {
    let (class, kinds) = class(e);
    let [x, y, width, height] = e.frame.map(|n| (n * 100.0).round() / 100.0);
    let mut n = json!({
        "index": index,
        "ref": e.reference,
        "type": class,
        "kind": kinds[0],
        "rect": { "x": x, "y": y, "width": width, "height": height },
        "enabled": !has(e, "disabled"),
        "selected": has(e, "selected"),
        // a snapshot leaves out what is covered or off the screen
        "hittable": true,
        "depth": 0,
    });
    for (key, v) in [
        ("label", &e.label),
        ("value", &e.value),
        ("identifier", &e.id),
    ] {
        if let Some(v) = v {
            n[key] = json!(v);
        }
    }
    match e.role.as_str() {
        "textfield" => n["editable"] = json!(true),
        "heading" => n["heading"] = json!(true),
        _ => {}
    }
    n
}

pub fn nodes(elements: &[Element]) -> Vec<Value> {
    elements
        .iter()
        .enumerate()
        .map(|(i, e)| node(i, e))
        .collect()
}

/// The first of `from` that says anything, on one line.
fn first(from: [&Option<String>; 3]) -> Option<String> {
    from.into_iter().flatten().find_map(|v| {
        let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
        let v: String = v.chars().filter(|c| !c.is_control()).collect();
        (!v.is_empty()).then_some(v)
    })
}

/// An element without its ref, which the next snapshot gives out anew: `[button] "Sign in" [disabled]`.
pub fn describe(e: &Element) -> String {
    let field = e.role == "textfield";
    let mut out = format!("[{}]", roles(e)[0]);
    let shown = first(if field {
        [&e.value, &e.label, &e.id]
    } else {
        [&e.label, &e.value, &e.id]
    });
    if let Some(s) = &shown {
        out.push_str(&format!(" \"{s}\""));
    }
    for state in ["disabled", "selected"] {
        if has(e, state) {
            out.push_str(&format!(" [{state}]"));
        }
    }
    let value = first([&e.value, &None, &None]);
    if let Some(v) = value.filter(|v| !field && Some(v) != shown.as_ref()) {
        out.push_str(&format!(" [value:\"{}\"]", v.replace('"', "\\\"")));
    }
    out
}

/// The element as a line of agent-device's snapshot: `@e3 [button] "Sign in"`.
pub fn line(e: &Element) -> String {
    format!("@{} {}", e.reference, describe(e))
}

/// What a person reads off the element: a field's content, else its label, else its value, else its id.
pub fn text(e: &Element) -> String {
    let order = if e.role == "textfield" {
        [&e.value, &e.label, &e.id]
    } else {
        [&e.label, &e.value, &e.id]
    };
    order
        .into_iter()
        .flatten()
        .find(|v| !v.trim().is_empty())
        .cloned()
        .unwrap_or_default()
}

/// The session's last snapshot: what its refs name.
pub struct Frame {
    pub generation: u64,
    pub elements: Vec<Element>,
    pub orientation: Option<String>,
    /// Something was done to the phone since: a ref might now name something else.
    pub stale: bool,
}

/// `@e12`, or `@e12-s3` for the ref as snapshot 3 gave it out.
fn parse_ref(r: &str) -> Option<(&str, Option<u64>)> {
    let body = r.strip_prefix('@')?;
    let (name, generation) = match body.split_once("-s") {
        Some((n, g)) => (n, Some(g.parse().ok()?)),
        None => (body, None),
    };
    let digits = name.strip_prefix('e')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some((name, generation))
}

const LOOK_AGAIN: &str =
    "Take a new snapshot (snapshot -i) and use its refs, or a selector, then try again.";

impl Frame {
    /// The element `r` names. Unless it is only read, the ref has to be from a snapshot nothing was done after.
    pub fn element(&self, r: &str, read: bool) -> Result<&Element, Fail> {
        let Some((name, generation)) = parse_ref(r) else {
            return Err(Fail::args(format!("Invalid ref: {r}")).hint("A ref looks like @e3."));
        };
        let no = |reason: &str, message: String| {
            Err(Fail::new("COMMAND_FAILED", message)
                .with("reason", reason)
                .with("ref", name)
                .hint(LOOK_AGAIN))
        };
        if let Some(g) = generation.filter(|g| *g != self.generation) {
            return no(
                "ref_generation_mismatch",
                format!(
                    "Ref {r} is from snapshot {g}; the last one was {}",
                    self.generation
                ),
            );
        }
        if self.stale && !read {
            return no(
                "ref_frame_expired",
                format!("Ref {r} has expired: something was done to the phone since its snapshot"),
            );
        }
        match self.elements.iter().find(|e| e.reference == name) {
            Some(e) => Ok(e),
            None => no(
                "ref_not_found",
                format!("Ref {r} is not in the last snapshot"),
            ),
        }
    }
}

/// The lines an action added to the screen and took from it, as the client prints them, and how many stayed.
pub fn diff(before: &[Element], after: &[Element]) -> Value {
    const MOST: usize = 80;
    let mut old: Vec<String> = before.iter().map(describe).collect();
    let mut lines = Vec::new();
    let mut unchanged = 0;
    for e in after {
        let text = describe(e);
        match old.iter().position(|o| *o == text) {
            Some(i) => {
                old.remove(i);
                unchanged += 1;
            }
            None => lines.push(json!({ "kind": "added", "text": line(e), "ref": e.reference })),
        }
    }
    let summary =
        json!({ "additions": lines.len(), "removals": old.len(), "unchanged": unchanged });
    lines.splice(
        0..0,
        old.iter().map(|o| json!({ "kind": "removed", "text": o })),
    );
    let mut out = json!({ "summary": summary });
    if lines.len() > MOST {
        // what is there now matters more than what went
        lines.drain(..lines.len() - MOST);
        out["truncated"] = json!(true);
    }
    out["lines"] = json!(lines);
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn element(reference: &str, role: &str, label: &str, frame: [f64; 4]) -> Element {
        Element {
            reference: reference.into(),
            role: role.into(),
            label: Some(label.into()),
            value: None,
            hint: None,
            id: None,
            states: Vec::new(),
            frame,
            point: None,
            owner: "Demo".into(),
        }
    }

    const AT: [f64; 4] = [10.0, 20.0, 30.0, 40.0];

    #[test]
    fn a_node_has_what_the_client_reads() {
        let mut e = element("e2", "textfield", "Email", AT);
        e.value = Some("me@example.com".into());
        e.id = Some("email".into());
        e.states = vec!["disabled".into()];
        assert_eq!(
            node(1, &e),
            json!({
                "index": 1, "ref": "e2", "type": "TextField", "kind": "text-field",
                "label": "Email", "value": "me@example.com", "identifier": "email",
                "rect": { "x": 10.0, "y": 20.0, "width": 30.0, "height": 40.0 },
                "enabled": false, "selected": false, "hittable": true, "depth": 0, "editable": true,
            })
        );
        let h = node(0, &element("e1", "heading", "Settings", AT));
        assert_eq!(
            (&h["kind"], &h["heading"]),
            (&json!("heading"), &json!(true))
        );
        assert!(h.get("value").is_none() && h.get("editable").is_none());
        assert_eq!(node(0, &element("e1", "element", "x", AT))["kind"], "other");
    }

    #[test]
    fn a_line_reads_as_the_clients() {
        let mut e = element("e3", "button", "Sign\nin", AT);
        assert_eq!(line(&e), "@e3 [button] \"Sign in\"");
        e.states = vec!["selected".into(), "disabled".into()];
        assert_eq!(line(&e), "@e3 [button] \"Sign in\" [disabled] [selected]");
        let mut s = element("e4", "adjustable", "Volume", AT);
        s.value = Some("50%".into());
        assert_eq!(line(&s), "@e4 [adjustable] \"Volume\" [value:\"50%\"]");
        s.label = None;
        assert_eq!(line(&s), "@e4 [adjustable] \"50%\"");
        let mut f = element("e5", "textfield", "Email", AT);
        assert_eq!(line(&f), "@e5 [text-field] \"Email\"");
        f.value = Some("me".into());
        assert_eq!(line(&f), "@e5 [text-field] \"me\"");
        assert_eq!(text(&f), "me");
    }

    #[test]
    fn refs_expire_with_the_screen_they_came_from() {
        let mut f = Frame {
            generation: 4,
            elements: vec![element("e1", "button", "OK", AT)],
            orientation: None,
            stale: false,
        };
        let why = |f: &Frame, r: &str| f.element(r, false).unwrap_err().details["reason"].clone();
        assert_eq!(f.element("@e1", false).unwrap().reference, "e1");
        assert_eq!(f.element("@e1-s4", false).unwrap().reference, "e1");
        assert_eq!(why(&f, "@e1-s3"), "ref_generation_mismatch");
        assert_eq!(why(&f, "@e2"), "ref_not_found");
        for bad in ["@", "@x1", "@e", "@e1-sx", "@e1x"] {
            assert_eq!(f.element(bad, false).unwrap_err().code, "INVALID_ARGS");
        }
        f.stale = true;
        assert_eq!(why(&f, "@e1"), "ref_frame_expired");
        // reading what it said is still fine
        assert_eq!(f.element("@e1", true).unwrap().reference, "e1");
    }

    #[test]
    fn a_diff_counts_and_names_what_changed() {
        let before = [
            element("e1", "heading", "Sign in", AT),
            element("e2", "button", "Go", AT),
            element("e3", "button", "Go", AT),
        ];
        let after = [
            element("e1", "heading", "Welcome", AT),
            element("e2", "button", "Go", AT),
        ];
        let d = diff(&before, &after);
        assert_eq!(
            d["summary"],
            json!({ "additions": 1, "removals": 2, "unchanged": 1 })
        );
        assert_eq!(
            d["lines"],
            json!([
                { "kind": "removed", "text": "[heading] \"Sign in\"" },
                { "kind": "removed", "text": "[button] \"Go\"" },
                { "kind": "added", "text": "@e1 [heading] \"Welcome\"", "ref": "e1" },
            ])
        );
        let many: Vec<Element> = (0..100)
            .map(|i| element(&format!("e{i}"), "text", &format!("row {i}"), AT))
            .collect();
        let d = diff(&[], &many);
        assert_eq!(d["truncated"], true);
        assert_eq!(d["lines"].as_array().unwrap().len(), 80);
        assert_eq!(d["summary"]["additions"], 100);
    }
}
