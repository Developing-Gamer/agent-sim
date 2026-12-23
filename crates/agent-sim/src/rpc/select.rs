//! agent-device's selectors (`id="login" || label="Sign in" role=button`) over agent-sim's snapshot, and the locators
//! of its `find`.

use super::Fail;
use crate::ax::Element;
use unicode_normalization::UnicodeNormalization;

/// Alternatives in the order they are tried: the first one that matches anything decides.
#[derive(Debug, PartialEq)]
pub struct Selector {
    pub text: String,
    alternatives: Vec<Vec<Term>>,
}

#[derive(Debug, PartialEq)]
enum Term {
    Text(Field, String),
    Is(Flag, bool),
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Field {
    Id,
    Role,
    Text,
    Label,
    Value,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Flag {
    /// Everything a snapshot lists is on screen and not covered: always true of an element, `hidden` never.
    Visible,
    Hidden,
    Editable,
    Selected,
    Enabled,
}

fn bad(message: String) -> Fail {
    Fail::new("INVALID_ARGS", message)
}

/// Splits `text` where `at` finds a separator outside quotes (its length in characters, 0 for none).
fn split(text: &str, at: impl Fn(&[char]) -> usize) -> Result<Vec<String>, Fail> {
    let chars: Vec<char> = text.chars().collect();
    let (mut parts, mut part) = (Vec::new(), String::new());
    let (mut quote, mut i) = (None, 0);
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            part.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                part.push(chars[i]);
            } else if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            part.push(c);
        } else {
            match at(&chars[i..]) {
                0 => part.push(c),
                n => {
                    parts.push(std::mem::take(&mut part));
                    i += n;
                    continue;
                }
            }
        }
        i += 1;
    }
    if quote.is_some() {
        return Err(bad(format!("Unclosed quote in selector: {text}")));
    }
    parts.push(part);
    Ok(parts)
}

/// A quoted value without its quotes and with its escapes read; anything else as it is.
fn unquote(v: &str) -> String {
    let inner = ['"', '\'']
        .iter()
        .find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q));
    let Some(inner) = inner else {
        return v.to_string();
    };
    let (mut out, mut rest) = (String::new(), inner.chars());
    while let Some(c) = rest.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let after = rest.clone();
        match rest.next() {
            Some(c @ ('"' | '\'' | '\\' | '/')) => out.push(c),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let hex: String = rest.clone().take(4).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(c) if hex.len() == 4 => {
                        out.push(c);
                        rest.nth(3);
                    }
                    _ => out.push_str("\\u"),
                }
            }
            // not an escape: the backslash stays
            _ => {
                out.push('\\');
                rest = after;
            }
        }
    }
    out
}

impl Selector {
    pub fn parse(text: &str) -> Result<Self, Fail> {
        if text.trim().is_empty() {
            return Err(bad("Selector expression cannot be empty".into()));
        }
        let mut alternatives = Vec::new();
        for part in split(text, |c| 2 * usize::from(c.starts_with(&['|', '|'])))? {
            if part.trim().is_empty() {
                return Err(bad(format!("Invalid selector fallback expression: {text}")));
            }
            let terms = split(part.trim(), |c| usize::from(c[0].is_whitespace()))?
                .iter()
                .filter(|t| !t.is_empty())
                .map(|t| Term::parse(t))
                .collect::<Result<_, _>>()?;
            alternatives.push(terms);
        }
        Ok(Self {
            text: text.trim().to_string(),
            alternatives,
        })
    }

    /// The elements the first alternative with any match names.
    pub fn matches<'a>(&self, elements: &'a [Element]) -> Vec<&'a Element> {
        self.alternatives
            .iter()
            .map(|terms| {
                elements
                    .iter()
                    .filter(|e| terms.iter().all(|t| t.matches(e)))
                    .collect::<Vec<_>>()
            })
            .find(|found| !found.is_empty())
            .unwrap_or_default()
    }

    /// The one element an action is meant for; None when nothing matches. Several matches are refused, as agent-device
    /// does, except a control and its own caption (one inside the other), which are the same thing to a finger.
    pub fn one<'a>(&self, elements: &'a [Element]) -> Result<Option<&'a Element>, Fail> {
        let found = self.matches(elements);
        match found[..] {
            [] => Ok(None),
            [e] => Ok(Some(e)),
            _ if nested(&found) => Ok(found.iter().copied().max_by_key(|e| acts(e))),
            _ => Err(Fail::new(
                "AMBIGUOUS_MATCH",
                format!(
                    "Selector matched {} distinct actionable elements: {}",
                    found.len(),
                    self.text
                ),
            )
            .hint(
                "Add more terms to disambiguate (e.g. role=button text=\"Sign in\"), use an @ref from snapshot -i, or \
                 use find <text> --first/--last.",
            )
            .with("selector", self.text.as_str())
            .candidates(&found)),
        }
    }
}

/// Whether an element does something when tapped, as its role says.
fn acts(e: &Element) -> bool {
    !matches!(
        e.role.as_str(),
        "text" | "heading" | "image" | "element" | ""
    )
}

fn nested(found: &[&Element]) -> bool {
    let holds = |a: &Element, b: &Element| {
        let ([ax, ay, aw, ah], [bx, by, bw, bh]) = (a.frame, b.frame);
        ax <= bx + 1.0 && ay <= by + 1.0 && ax + aw + 1.0 >= bx + bw && ay + ah + 1.0 >= by + bh
    };
    found
        .iter()
        .enumerate()
        .all(|(i, a)| found[i + 1..].iter().all(|b| holds(a, b) || holds(b, a)))
        && found.iter().filter(|e| acts(e)).count() <= 1
}

impl Term {
    fn parse(term: &str) -> Result<Self, Fail> {
        let (key, value) = match term.split_once('=') {
            Some((k, v)) => (k.trim().to_lowercase(), Some(v)),
            None => (term.to_lowercase(), None),
        };
        let field = match key.as_str() {
            "id" => Some(Field::Id),
            "role" => Some(Field::Role),
            "text" => Some(Field::Text),
            "label" => Some(Field::Label),
            "value" => Some(Field::Value),
            _ => None,
        };
        if let Some(field) = field {
            return match value {
                None => Err(bad(format!(
                    "Invalid selector term \"{term}\", expected key=value"
                ))),
                Some("") => Err(bad(format!("Missing selector value for key: {key}"))),
                Some(v) => Ok(Self::Text(field, unquote(v))),
            };
        }
        let flag = match key.as_str() {
            "visible" => Flag::Visible,
            "hidden" => Flag::Hidden,
            "editable" => Flag::Editable,
            "selected" => Flag::Selected,
            "enabled" => Flag::Enabled,
            // an element is listed only where a tap reaches it
            "hittable" => Flag::Visible,
            "checked" | "focused" | "appname" | "windowtitle" => {
                return Err(Fail::new(
                    "UNSUPPORTED_OPERATION",
                    format!("agent-sim's snapshot does not say \"{key}\" of an element"),
                )
                .hint("Select by id, role, text, label, value, selected, enabled or editable."));
            }
            _ if value.is_some() => return Err(bad(format!("Unknown selector key: {key}"))),
            _ => {
                return Err(bad(format!(
                    "Invalid selector term \"{term}\", expected key=value"
                )));
            }
        };
        match value.map(|v| unquote(v).to_lowercase()).as_deref() {
            None | Some("true") => Ok(Self::Is(flag, true)),
            Some("false") => Ok(Self::Is(flag, false)),
            Some(v) => Err(bad(format!("Invalid boolean value for {key}: {v}"))),
        }
    }

    fn matches(&self, e: &Element) -> bool {
        match self {
            Self::Text(Field::Role, v) => super::screen::roles(e).contains(&fold(v).as_str()),
            Self::Text(field, v) => fold(field.of(e)) == fold(v),
            Self::Is(flag, want) => {
                *want
                    == match flag {
                        Flag::Visible => true,
                        Flag::Hidden => false,
                        Flag::Editable => editable(e),
                        Flag::Selected => e.states.iter().any(|s| s == "selected"),
                        Flag::Enabled => !e.states.iter().any(|s| s == "disabled"),
                    }
            }
        }
    }
}

impl Field {
    fn of(self, e: &Element) -> &str {
        let given = |v: &Option<String>| v.as_deref().is_some_and(|t| !t.trim().is_empty());
        match self {
            Self::Id => e.id.as_deref(),
            Self::Role => Some(e.role.as_str()),
            Self::Label => e.label.as_deref(),
            Self::Value => e.value.as_deref(),
            // what the element reads as: the first of the three it has
            Self::Text => [&e.label, &e.value, &e.id]
                .into_iter()
                .find(|v| given(v))
                .and_then(|v| v.as_deref()),
        }
        .unwrap_or_default()
    }
}

/// What selectors take as an element's text, and `is text` with them: its label comes first, even a field's.
pub fn text(e: &Element) -> &str {
    Field::Text.of(e).trim()
}

pub fn editable(e: &Element) -> bool {
    e.role == "textfield" && !e.states.iter().any(|s| s == "disabled")
}

/// Text as selectors compare it: without case, spacing at the ends or doubled, or the way an accent is encoded (names
/// from Foundation come decomposed, text typed on a keyboard composed).
pub fn fold(v: &str) -> String {
    v.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

/// Whether the screen shows `text`: part of a label, a value or an id. What a person typed into a field does not count,
/// or waiting for a word would end on the word just typed.
pub fn shows(elements: &[Element], text: &str) -> bool {
    let want = fold(text);
    elements.iter().any(|e| {
        let value = e.value.as_ref().filter(|_| e.role != "textfield");
        [e.label.as_ref(), value, e.id.as_ref()]
            .into_iter()
            .flatten()
            .any(|v| fold(v).contains(&want))
    })
}

/// The elements `find LOCATOR QUERY` names: those that equal it, else those that contain it.
pub fn find<'a>(elements: &'a [Element], locator: &str, query: &str) -> Vec<&'a Element> {
    let want = fold(query);
    let fields: &[Field] = match locator {
        "id" => &[Field::Id],
        "label" => &[Field::Label],
        "value" => &[Field::Value],
        _ => &[Field::Label, Field::Value, Field::Id],
    };
    let by = |hit: &dyn Fn(&str) -> bool| -> Vec<&'a Element> {
        elements
            .iter()
            .filter(|e| match locator {
                "role" => super::screen::roles(e).iter().any(|r| hit(r)),
                _ => fields.iter().any(|f| hit(&fold(f.of(e)))),
            })
            .collect()
    };
    let exact = by(&|v| v == want);
    if exact.is_empty() {
        by(&|v| v.contains(&want))
    } else {
        exact
    }
}

#[cfg(test)]
mod tests {
    use super::super::screen::tests::element;
    use super::*;

    fn refs(s: &str, elements: &[Element]) -> Vec<String> {
        Selector::parse(s)
            .unwrap()
            .matches(elements)
            .iter()
            .map(|e| e.reference.clone())
            .collect()
    }

    fn login() -> Vec<Element> {
        let mut out = vec![
            element("e1", "heading", "Sign in", [16.0, 60.0, 200.0, 40.0]),
            element("e2", "textfield", "Email", [16.0, 120.0, 370.0, 44.0]),
            element("e3", "button", "Sign in", [16.0, 200.0, 370.0, 50.0]),
            element(
                "e4",
                "button",
                "Forgot  password?",
                [16.0, 260.0, 370.0, 50.0],
            ),
        ];
        out[1].value = Some("me@example.com".into());
        out[1].id = Some("email".into());
        out[3].states = vec!["disabled".into()];
        out
    }

    #[test]
    fn terms_match_all_and_alternatives_in_order() {
        let s = login();
        assert_eq!(refs("text=\"sign IN\"", &s), ["e1", "e3"]);
        assert_eq!(refs("role=button label='Sign in'", &s), ["e3"]);
        assert_eq!(refs("id=nothing || id=email", &s), ["e2"]);
        assert_eq!(refs("id=email || role=button", &s), ["e2"]);
        assert_eq!(refs("role=text-field", &s), ["e2"]);
        assert_eq!(refs("value=\"me@example.com\"", &s), ["e2"]);
        assert_eq!(refs("editable", &s), ["e2"]);
        let mut off = s.clone();
        off[1].states = vec!["disabled".into()];
        assert_eq!(refs("editable", &off), [""; 0]);
        assert_eq!(refs("role=button enabled=false", &s), ["e4"]);
        assert_eq!(refs("label=\"Forgot password?\"", &s), ["e4"]);
        assert_eq!(refs("role=button hidden", &s), [""; 0]);
        assert_eq!(refs("label=\"a || b\" || role=heading visible", &s), ["e1"]);
    }

    #[test]
    fn quoted_values_read_their_escapes() {
        assert_eq!(unquote(r#""a \"b\" \\ \u00e9 \n""#), "a \"b\" \\ é \n");
        assert_eq!(unquote(r#""\d \u12""#), r"\d \u12");
        assert_eq!(unquote("plain"), "plain");
        assert_eq!(unquote("\""), "\"");
    }

    #[test]
    fn mistakes_are_named() {
        let err = |s: &str| {
            let f = Selector::parse(s).unwrap_err();
            (f.code, f.message)
        };
        assert_eq!(err(" ").1, "Selector expression cannot be empty");
        assert_eq!(err("id=\"a").1, "Unclosed quote in selector: id=\"a");
        assert_eq!(
            err("id=a || ").1,
            "Invalid selector fallback expression: id=a || "
        );
        assert_eq!(err("colour=red").1, "Unknown selector key: colour");
        assert_eq!(err("id=").1, "Missing selector value for key: id");
        assert_eq!(
            err("visible=maybe").1,
            "Invalid boolean value for visible: maybe"
        );
        assert_eq!(err("Sign in").0, "INVALID_ARGS");
        // true or false would both be a guess: the snapshot does not have it
        assert_eq!(err("focused").0, "UNSUPPORTED_OPERATION");
    }

    #[test]
    fn an_action_takes_one_element_or_none() {
        let s = login();
        let one = |t: &str, s: &[Element]| {
            Selector::parse(t)
                .unwrap()
                .one(s)
                .map(|e| e.map(|e| e.reference.clone()))
        };
        assert_eq!(one("id=email", &s).unwrap().as_deref(), Some("e2"));
        assert_eq!(one("id=nothing", &s).unwrap(), None);
        let several = one("text=\"Sign in\"", &s).unwrap_err();
        assert_eq!(several.code, "AMBIGUOUS_MATCH");
        assert_eq!(several.details["matches"], 2);
        assert_eq!(several.details["candidates"][1], "@e3 [button] \"Sign in\"");
        // a button and the caption drawn in it are one target
        let mut s = s;
        s[0].frame = [150.0, 210.0, 100.0, 30.0];
        assert_eq!(one("text=\"Sign in\"", &s).unwrap().as_deref(), Some("e3"));
    }

    #[test]
    fn text_on_screen_leaves_out_what_was_typed() {
        let s = login();
        assert!(shows(&s, "forgot password"));
        assert!(shows(&s, "EMAIL"));
        assert!(!shows(&s, "me@example.com"));
        let composed = [element("e1", "text", "Cafe\u{301}", [0.0, 0.0, 9.0, 9.0])];
        assert!(shows(&composed, "café"));
    }

    #[test]
    fn find_prefers_an_exact_match() {
        let s = login();
        let refs = |l: &str, q: &str| -> Vec<&str> {
            find(&s, l, q)
                .iter()
                .map(|e| e.reference.as_str())
                .collect()
        };
        assert_eq!(refs("any", "sign in"), ["e1", "e3"]);
        assert_eq!(refs("any", "password"), ["e4"]);
        assert_eq!(refs("id", "email"), ["e2"]);
        assert_eq!(refs("role", "heading"), ["e1"]);
        assert_eq!(refs("role", "field"), ["e2"]);
        assert_eq!(refs("text", "me@example"), ["e2"]);
        assert_eq!(refs("label", "me@example.com"), [""; 0]);
    }
}
