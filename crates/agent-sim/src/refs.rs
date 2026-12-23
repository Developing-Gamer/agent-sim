//! References (`@e3`) that stay with an element from one snapshot to the next, and what changed between two snapshots.
//!
//! An element is the same one when its process, role, identifier and label are, wherever it is by now; one of several
//! that share these only when it lies where it did, or moved as the rest of the screen did. Failing that, an element
//! whose label changed is known by its identifier, or, on a screen that is otherwise nearly the same, by its place.

use crate::ax::{Element, NotThere, Snapshot, format, header, line};
use anyhow::Result;
use std::collections::{HashMap, HashSet};

/// References go from e1 to e999, then begin again: that of an element that is gone is not soon another's. (Further where
/// a screen has more elements than that.)
const LAST: u32 = 999;

/// How far two positions may be apart, in points, and still be the same.
const NEAR: f64 = 3.0;

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() <= NEAR && (a.1 - b.1).abs() <= NEAR
}

fn corner(e: &Element) -> (f64, f64) {
    (e.frame[0], e.frame[1])
}

/// For each element of `now`, which one of `before` it is.
fn matches(now: &[Element], before: &[Element]) -> Vec<Option<usize>> {
    let mut of: Vec<Option<usize>> = vec![None; now.len()];
    let mut taken = vec![false; before.len()];
    type Key<'a> = (&'a str, &'a str, Option<&'a str>, Option<&'a str>);
    fn group<'a>(
        all: &'a [Element],
        key: impl Fn(&'a Element) -> Option<Key<'a>>,
    ) -> HashMap<Key<'a>, Vec<usize>> {
        let mut m: HashMap<Key, Vec<usize>> = HashMap::new();
        for (i, e) in all.iter().enumerate() {
            if let Some(k) = key(e) {
                m.entry(k).or_default().push(i);
            }
        }
        m
    }
    let named = |e| {
        let e: &Element = e;
        Some((
            e.owner.as_str(),
            e.role.as_str(),
            e.id.as_deref(),
            e.label.as_deref(),
        ))
    };
    let (new, old) = (group(now, named), group(before, named));
    let mut shifts: HashMap<(i64, i64), usize> = HashMap::new();
    for (k, i) in &new {
        if let ([i], Some([j])) = (i.as_slice(), old.get(k).map(Vec::as_slice)) {
            of[*i] = Some(*j);
            taken[*j] = true;
            let (a, b) = (corner(&now[*i]), corner(&before[*j]));
            *shifts
                .entry(((a.0 - b.0).round() as i64, (a.1 - b.1).round() as i64))
                .or_default() += 1;
        }
    }
    // several of a kind: where they were, or moved by as much as most others that moved
    let moved = shifts
        .iter()
        .filter(|(s, _)| **s != (0, 0))
        .max_by_key(|(s, n)| (**n, **s))
        .map_or((0.0, 0.0), |(s, _)| (s.0 as f64, s.1 as f64));
    for shift in [moved, (0.0, 0.0)] {
        for (k, new) in &new {
            for &i in new {
                if of[i].is_some() {
                    continue;
                }
                let at = corner(&now[i]);
                let from = (at.0 - shift.0, at.1 - shift.1);
                let found = old.get(k).into_iter().flatten().copied();
                if let Some(j) = found
                    .filter(|&j| !taken[j])
                    .find(|&j| near(corner(&before[j]), from))
                {
                    of[i] = Some(j);
                    taken[j] = true;
                }
            }
        }
    }
    // another label, the same identifier
    let known = |e| {
        let e: &Element = e;
        let id = e.id.as_deref()?;
        Some((e.owner.as_str(), e.role.as_str(), Some(id), None))
    };
    let (new, old) = (group(now, known), group(before, known));
    for (k, i) in &new {
        if let ([i], Some([j])) = (i.as_slice(), old.get(k).map(Vec::as_slice))
            && of[*i].is_none()
            && !taken[*j]
        {
            of[*i] = Some(*j);
            taken[*j] = true;
        }
    }
    // another label in the same place, on a screen that is otherwise nearly the same
    let same = of.iter().flatten().count();
    if same * 4 >= now.len().max(before.len()) * 3 {
        for (i, e) in now.iter().enumerate().filter(|(_, e)| e.id.is_none()) {
            if of[i].is_none() {
                of[i] = before.iter().enumerate().position(|(j, b)| {
                    !taken[j]
                        && b.id.is_none()
                        && (&b.owner, &b.role) == (&e.owner, &e.role)
                        && (0..4).all(|k| (b.frame[k] - e.frame[k]).abs() <= NEAR)
                });
                if let Some(j) = of[i] {
                    taken[j] = true;
                }
            }
        }
    }
    of
}

/// Gives each element of `now` the reference it had in `before`, or a new one, counting on from `next`. Returns where
/// to count on from after it.
pub fn keep(now: &mut [Element], before: &[Element], mut next: u32) -> u32 {
    let of = matches(now, before);
    let last = LAST.max(now.len() as u32);
    let mut used: HashSet<String> = of
        .iter()
        .flatten()
        .map(|&j| before[j].reference.clone())
        .collect();
    for (e, j) in now.iter_mut().zip(of) {
        e.reference = match j {
            Some(j) => before[j].reference.clone(),
            None => loop {
                let r = format!("e{}", next.clamp(1, last));
                next = if next >= last { 1 } else { next.max(1) + 1 };
                if used.insert(r.clone()) {
                    break r;
                }
            },
        };
    }
    next
}

/// The element `last` calls `r`, as it is in the snapshot `now` takes (None: the last one still holds).
pub fn follow(
    last: Snapshot,
    r: &str,
    now: impl FnOnce() -> Option<Snapshot>,
) -> Result<(Element, Option<String>)> {
    let want = r.trim_start_matches('@');
    let find = |s: Snapshot| {
        let e = s.elements.into_iter().find(|e| e.reference == want)?;
        Some((e, s.orientation))
    };
    let old = find(last).ok_or_else(|| NotThere(format!("no element {r} in the last snapshot")))?;
    match now() {
        // (what an app shows that does not answer is not known)
        Some(s) if !s.app_not_answering && !s.modal_not_answering => {
            let gone = || NotThere(format!("{} is not on the screen any more", line(&old.0)));
            Ok(find(s).ok_or_else(gone)?)
        }
        _ => Ok(old),
    }
}

/// `@e4 @e7-@e9`: references in reading order, those that count on as a range.
fn ranges(refs: &[&str]) -> String {
    let number = |r: &str| r[1..].parse::<u32>().unwrap_or(0);
    let mut out = String::new();
    let mut i = 0;
    while i < refs.len() {
        let mut j = i;
        while j + 1 < refs.len() && number(refs[j + 1]) == number(refs[j]) + 1 {
            j += 1;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("@{}", refs[i]));
        if j > i {
            out.push_str(if j == i + 1 { " " } else { "-" });
            out.push_str(&format!("@{}", refs[j]));
        }
        i = j + 1;
    }
    out
}

/// The lines of `now` that are others than in `before`, when both list the same elements and most as before: a field that
/// was typed into, a switch, a button that can be pressed by now.
pub fn except(now: &Snapshot, before: &Snapshot) -> Option<String> {
    let pairs = || now.elements.iter().zip(&before.elements);
    let same = now.numbering == before.numbering
        && now.elements.len() == before.elements.len()
        && header(now) == header(before)
        && pairs().all(|(a, b)| a.reference == b.reference);
    let new: Vec<String> = pairs()
        .filter_map(|(a, b)| Some(line(a)).filter(|a| *a != line(b)))
        .collect();
    (same && new.len() * 4 <= now.elements.len()).then(|| new.join("\n"))
}

/// `now` as told to somebody who last saw `before`: only what changed, when their references agree and that is shorter,
/// else all of it.
pub fn since(now: &Snapshot, before: Option<&Snapshot>) -> String {
    let same = before.filter(|b| b.numbering == now.numbering && b.numbering > 0);
    same.and_then(|b| changes(now, b))
        .unwrap_or_else(|| format(now))
        .trim_end()
        .to_string()
}

/// What of `now` is new to somebody who has seen `before` (both with references that were kept): one line for each new
/// (`+`) and each changed element (`~`), then the references of those that only moved and of those that are gone. None
/// when that is hardly shorter than all of it, as on another screen.
fn changes(now: &Snapshot, before: &Snapshot) -> Option<String> {
    let old: HashMap<&str, &Element> = before
        .elements
        .iter()
        .map(|e| (e.reference.as_str(), e))
        .collect();
    let here: HashSet<&str> = now.elements.iter().map(|e| e.reference.as_str()).collect();
    let point = |e: &Element| {
        let (x, y) = e.tap_point();
        (x.round() as i64, y.round() as i64)
    };
    let mut lines = String::new();
    let mut moved: Vec<((i64, i64), Vec<&str>)> = Vec::new();
    let mut same = 0;
    for e in &now.elements {
        let Some(b) = old.get(e.reference.as_str()) else {
            lines.push_str(&format!("+ {}\n", line(e)));
            continue;
        };
        if (&e.role, &e.label, &e.value, &e.id, &e.states)
            != (&b.role, &b.label, &b.value, &b.id, &b.states)
        {
            lines.push_str(&format!("~ {}\n", line(e)));
            continue;
        }
        let (a, b) = (point(e), point(b));
        let by = (a.0 - b.0, a.1 - b.1);
        if by.0.abs() <= 1 && by.1.abs() <= 1 {
            same += 1;
        } else {
            match moved.iter_mut().find(|m| m.0 == by) {
                Some(m) => m.1.push(&e.reference),
                None => moved.push((by, vec![&e.reference])),
            }
        }
    }
    for ((x, y), refs) in &moved {
        lines.push_str(&format!("moved by ({x},{y}): {}\n", ranges(refs)));
    }
    let gone: Vec<&str> = before
        .elements
        .iter()
        .map(|e| e.reference.as_str())
        .filter(|r| !here.contains(r))
        .collect();
    if !gone.is_empty() {
        lines.push_str(&format!("gone: {}\n", ranges(&gone)));
    }
    let head = header(now);
    if lines.is_empty() && head == header(before) {
        return Some(format!(
            "{head}: as in the last snapshot ({same} elements)\n"
        ));
    }
    let all: usize = now.elements.iter().map(|e| line(e).len() + 1).sum();
    if lines.len() * 10 > all * 7 {
        return None;
    }
    let rest = match same {
        0 => "nothing else is on the screen".to_string(),
        n => format!("{n} others as before"),
    };
    Some(format!(
        "{head}, what changed since the last snapshot (+ new, ~ changed):\n{lines}{rest}\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, label: &str, y: f64) -> Element {
        Element {
            reference: String::new(),
            role: role.into(),
            label: Some(label.into()),
            value: None,
            hint: None,
            id: None,
            states: vec![],
            frame: [0.0, y, 100.0, 20.0],
            point: None,
            owner: "App".into(),
        }
    }

    fn snap(elements: Vec<Element>) -> Snapshot {
        Snapshot {
            app: Some("app".into()),
            locked: false,
            notification_center: false,
            switcher: false,
            modal: None,
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            elements,
            seen: None,
            numbering: 1,
        }
    }

    fn refs(e: &[Element]) -> Vec<&str> {
        e.iter().map(|e| e.reference.as_str()).collect()
    }

    #[test]
    fn an_element_keeps_its_reference_and_a_new_one_gets_an_unused_one() {
        let mut a = vec![
            el("heading", "Settings", 0.0),
            el("button", "General", 40.0),
            el("button", "Camera", 80.0),
        ];
        let next = keep(&mut a, &[], 1);
        assert_eq!((refs(&a), next), (vec!["e1", "e2", "e3"], 4));
        // one gone, one new, one moved, one changed
        let mut b = vec![
            el("heading", "Settings", 0.0),
            el("button", "About", 40.0),
            Element {
                value: Some("on".into()),
                ..el("button", "Camera", 120.0)
            },
        ];
        let next = keep(&mut b, &a, next);
        assert_eq!((refs(&b), next), (vec!["e1", "e4", "e3"], 5));
        // the one that is gone comes back as another
        let mut c = vec![el("button", "General", 40.0)];
        assert_eq!(keep(&mut c, &b, next), 6);
        assert_eq!(refs(&c), ["e5"]);
    }

    #[test]
    fn the_same_row_is_found_after_scrolling() {
        let row = |n: u32, y: f64| {
            [
                el("text", &format!("Row {n}"), y),
                el("button", "Delete", y),
            ]
        };
        let mut a: Vec<Element> = (1..=4).flat_map(|n| row(n, 100.0 * n as f64)).collect();
        keep(&mut a, &[], 1);
        // scrolled by one row: row 1 is gone, row 5 came
        let mut b: Vec<Element> = (2..=5)
            .flat_map(|n| row(n, 100.0 * (n - 1) as f64))
            .collect();
        keep(&mut b, &a, 9);
        assert_eq!(refs(&b), ["e3", "e4", "e5", "e6", "e7", "e8", "e9", "e10"]);
    }

    #[test]
    fn another_label_is_another_element_unless_the_rest_is_the_same() {
        let rows = |labels: [&str; 4]| -> Vec<Element> {
            let place = labels.iter().zip([0.0, 40.0, 80.0, 120.0]);
            place.map(|(l, y)| el("button", l, y)).collect()
        };
        let mut a = rows(["One", "Two", "Three", "7 left"]);
        keep(&mut a, &[], 1);
        let mut b = rows(["One", "Two", "Three", "6 left"]);
        keep(&mut b, &a, 5);
        assert_eq!(refs(&b), ["e1", "e2", "e3", "e4"]);
        // another page with its buttons in the same places
        let mut c = rows(["One", "Red", "Green", "Blue"]);
        keep(&mut c, &a, 5);
        assert_eq!(refs(&c), ["e1", "e5", "e6", "e7"]);
        // an identifier says it is the same, wherever it is and whatever it says
        let id = |label, y| Element {
            id: Some("status".into()),
            ..el("text", label, y)
        };
        let mut before = vec![id("Loading", 10.0)];
        keep(&mut before, &[], 1);
        let mut now = vec![id("Done", 300.0)];
        keep(&mut now, &before, 2);
        assert_eq!(refs(&now), ["e1"]);
    }

    #[test]
    fn references_begin_again_without_giving_one_twice() {
        let mut a = vec![el("button", "Stays", 0.0)];
        assert_eq!(keep(&mut a, &[], 999), 1);
        assert_eq!(refs(&a), ["e999"]);
        let mut b = vec![el("button", "Stays", 0.0), el("button", "New", 40.0)];
        keep(&mut b, &a, 999);
        assert_eq!(refs(&b), ["e999", "e1"]);
        // more elements than that at once, then two thirds of them others
        let dots = |new: i32| -> Vec<Element> {
            let dot = |n: i32| el("button", &format!("{n} {}", n < new), n.into());
            (0..1500).map(dot).collect()
        };
        let mut before = b;
        for new in [0, 1000] {
            let mut now = dots(new);
            keep(&mut now, &before, 700);
            assert_eq!(refs(&now).into_iter().collect::<HashSet<_>>().len(), 1500);
            before = now;
        }
    }

    #[test]
    fn only_what_changed_is_told() {
        let rows = |from: u32, to: u32, top: f64| -> Vec<Element> {
            (from..=to)
                .map(|n| el("button", &format!("Row {n}"), top + 40.0 * n as f64))
                .collect()
        };
        let mut a = snap(rows(1, 10, 0.0));
        a.elements.push(el("textfield", "Search", 700.0));
        let next = keep(&mut a.elements, &[], 1);
        let mut b = snap(rows(3, 11, -80.0));
        b.elements.push(Element {
            value: Some("ro\"w".into()),
            ..el("textfield", "Search", 700.0)
        });
        keep(&mut b.elements, &a.elements, next);
        assert_eq!(
            since(&b, Some(&a)),
            "app app, what changed since the last snapshot (+ new, ~ changed):\n\
             + @e12 button \"Row 11\" (50,370)\n\
             ~ @e11 textfield \"Search\" value=\"ro\\\"w\" (50,710)\n\
             moved by (0,-80): @e3-@e10\n\
             gone: @e1 @e2\n\
             nothing else is on the screen"
        );
        assert_eq!(
            since(&a, Some(&a)),
            "app app: as in the last snapshot (11 elements)"
        );
        // another screen, references that began again since, or nothing seen yet: all of it
        let mut c = snap(vec![el("heading", "Elsewhere", 0.0)]);
        keep(&mut c.elements, &b.elements, 13);
        assert_eq!(
            since(&c, Some(&b)),
            "app app\n@e13 heading \"Elsewhere\" (50,10)"
        );
        let mut again = snap(b.elements.clone());
        again.numbering = 2;
        for before in [Some(&a), None] {
            assert_eq!(since(&again, before), format(&again).trim_end());
        }
    }

    #[test]
    fn of_the_same_elements_those_that_changed_are_told() {
        let form = |name: Option<&str>, ready: bool| -> Vec<Element> {
            let mut all: Vec<Element> = (0..8)
                .map(|n| el("textfield", &format!("Field {n}"), 40.0 * f64::from(n)))
                .collect();
            all[2].value = name.map(Into::into);
            all.push(Element {
                states: if ready {
                    vec![]
                } else {
                    vec!["disabled".into()]
                },
                ..el("button", "Send", 400.0)
            });
            all
        };
        let mut a = snap(form(None, false));
        let next = keep(&mut a.elements, &[], 1);
        let later = |mut all: Vec<Element>| {
            keep(&mut all, &a.elements, next);
            snap(all)
        };
        assert_eq!(except(&a, &a).as_deref(), Some(""));
        assert_eq!(
            except(&later(form(Some("Ada"), true)), &a).as_deref(),
            Some("@e3 textfield \"Field 2\" value=\"Ada\" (50,90)\n@e9 button \"Send\" (50,410)")
        );
        // most of it scrolled, one element more, one fewer, another in its place, another app, other references
        let scrolled = form(None, false).into_iter().map(|e| Element {
            frame: [0.0, e.frame[1] - 20.0, 100.0, 20.0],
            ..e
        });
        assert_eq!(except(&later(scrolled.collect()), &a), None);
        let more = [form(None, false), vec![el("text", "Sent", 440.0)]].concat();
        assert_eq!(except(&later(more), &a), None);
        assert_eq!(except(&later(form(None, false)[1..].to_vec()), &a), None);
        let mut other = form(None, false);
        other[4] = el("image", "Field 4", 160.0);
        assert_eq!(except(&later(other), &a), None);
        let mut elsewhere = later(form(None, false));
        elsewhere.app = Some("other".into());
        assert_eq!(except(&elsewhere, &a), None);
        let mut again = later(form(None, false));
        again.numbering = 2;
        assert_eq!(except(&again, &a), None);
    }

    #[test]
    fn references_are_told_as_ranges() {
        assert_eq!(
            ranges(&["e1", "e2", "e4", "e7", "e8", "e9", "e3"]),
            "@e1 @e2 @e4 @e7-@e9 @e3"
        );
    }

    #[test]
    fn a_reference_leads_to_where_the_element_is_now() {
        let screen = |names: &[&str], before: &[Element]| {
            let mut all: Vec<Element> = names
                .iter()
                .zip(0..)
                .map(|(n, i)| el("button", n, 40.0 * f64::from(i)))
                .collect();
            keep(&mut all, before, before.len() as u32 + 1);
            snap(all)
        };
        let last = || screen(&["One", "Two", "Three"], &[]);
        let later = |names: &[&str]| Some(screen(names, &last().elements));
        let two = |found: Result<(Element, Option<String>)>| {
            let e = found.unwrap().0;
            assert_eq!(e.label.as_deref(), Some("Two"));
            e.frame[1]
        };
        // nothing happened since
        assert_eq!(two(follow(last(), "@e2", || None)), 40.0);
        // something came in above it
        let moved = follow(last(), "e2", || later(&["Ad", "One", "Two", "Three"]));
        assert_eq!(two(moved), 80.0);
        // it is gone, and another one is in its place
        let gone = follow(last(), "@e2", || later(&["One", "Three"])).unwrap_err();
        assert!(gone.is::<NotThere>());
        assert_eq!(
            gone.to_string(),
            "@e2 button \"Two\" (50,50) is not on the screen any more"
        );
        // an app that does not answer does not tell
        let busy = Snapshot {
            app_not_answering: true,
            ..snap(vec![])
        };
        assert_eq!(two(follow(last(), "@e2", || Some(busy))), 40.0);
        let unknown = follow(last(), "@e9", || None).unwrap_err();
        assert!(unknown.is::<NotThere>());
    }
}
