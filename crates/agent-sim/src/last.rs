//! What the last command did to the phone, kept for the command after it.
//!
//! A command that taps, types or presses a button is back once the phone has the input. The phone answers it after
//! that: an app takes some tenths of a second, at times more than one, until it starts to move, and then its next page
//! slides in. An agent that thinks between two commands does not notice. A script runs the next one at once
//! (`agent-sim tap General && agent-sim snapshot`), and would read the page before, or tap one on its way. So an action
//! leaves the screen it began with and the time it was over, and the next command that reads the screen or acts on
//! what is there waits until the phone has settled since then; one that comes later waits for nothing.

use crate::ax;
use crate::device::Device;
use crate::hook::Answers;
use crate::phone;
use crate::ring::{Ring, Settle, Settled};
use anyhow::Result;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long the focus takes to reach a text field that was tapped (a web field above all): what is typed before that
/// lands elsewhere.
const FOCUS: Duration = Duration::from_millis(1200);
/// The same while another field still has it: a busy page can take longer, and what is typed would go there.
const ELSEWHERE: Duration = Duration::from_secs(5);
/// How soon after the first one iOS takes a second tap for the other half of a double tap.
const DOUBLE_TAP: Duration = Duration::from_millis(350);
/// How long a key takes at most until the app has it. Text goes to the app by a shorter way and could overtake it.
const KEY: Duration = Duration::from_millis(100);
/// How long an app does nothing once it is done with the text it got: longer than from one step to the next of what it
/// animates itself (the page moving up for the keyboard).
const DONE: Duration = Duration::from_millis(150);

/// What was done, for how the phone answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A touch, a turn, a change of appearance
    Touch,
    /// Keys, and text with a Return in it
    Typing,
    /// A hardware button
    Button,
    /// An app started, or a URL opened
    Load,
    /// Text for a field, which stays where it is
    Text,
    /// An app that runs already brought to the front
    Return,
}

impl Kind {
    const ALL: [Self; 6] = [
        Self::Touch,
        Self::Typing,
        Self::Button,
        Self::Load,
        Self::Text,
        Self::Return,
    ];

    fn settle(self) -> Settle {
        match self {
            Self::Touch | Self::Typing | Self::Text => Settle::ACTION,
            Self::Button => Settle::BUTTON,
            Self::Load => Settle::LOAD,
            Self::Return => Settle::RETURN,
        }
    }
}

/// An action under way.
pub struct Action<'a> {
    dev: &'a Device,
    before: Vec<u32>,
}

/// Notes the screen as it is: call this right before the input goes out.
pub fn begin(dev: &Device) -> Action<'_> {
    let before = dev
        .ring_path()
        .ok()
        .and_then(|p| Ring::new(&p).mark())
        .unwrap_or_default();
    Action { dev, before }
}

impl Action<'_> {
    /// The phone has the input. (Should this not be written down, the next command does not wait, as for an action of
    /// long ago.)
    pub fn done(self, kind: Kind) {
        let last = Last {
            kind,
            ended: SystemTime::now(),
            before: self.before,
        };
        let _ = file(self.dev, "last-action").and_then(|f| {
            let new = f.with_extension(std::process::id().to_string());
            std::fs::write(&new, last.to_bytes())?;
            Ok(std::fs::rename(new, f)?)
        });
    }

    /// The same, and waits here and now for what the phone does: for a command that is only done once that is over.
    pub fn settle(self, kind: Kind) -> Option<Settled> {
        let dev = self.dev;
        self.done(kind);
        settle(dev)
    }
}

fn file(dev: &Device, name: &str) -> Result<PathBuf> {
    Ok(phone::state_dir(dev)?.join(name))
}

/// The last action, as its file holds it: one byte for its kind, eight for the time it was over (ns since 1970), then
/// the grid of the screen before it.
#[derive(Debug, PartialEq, Eq)]
struct Last {
    kind: Kind,
    ended: SystemTime,
    before: Vec<u32>,
}

impl Last {
    fn just_touched(&self) -> bool {
        self.kind == Kind::Touch && self.ended.elapsed().is_ok_and(|ago| ago < DOUBLE_TAP)
    }

    fn to_bytes(&self) -> Vec<u8> {
        let ns = self
            .ended
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut out = Vec::with_capacity(9 + 4 * self.before.len());
        out.push(self.kind as u8);
        out.extend(ns.to_le_bytes());
        out.extend(self.before.iter().flat_map(|p| p.to_le_bytes()));
        out
    }

    fn from_bytes(b: &[u8]) -> Option<Self> {
        let (kind, rest) = b.split_first()?;
        let (ns, grid) = rest.split_at_checked(8)?;
        Some(Self {
            kind: *Kind::ALL.get(usize::from(*kind))?,
            ended: UNIX_EPOCH + Duration::from_nanos(u64::from_le_bytes(ns.try_into().ok()?)),
            before: grid
                .chunks_exact(4)
                .map(|p| u32::from_le_bytes(p.try_into().unwrap()))
                .collect(),
        })
    }
}

fn last(dev: &Device) -> Option<Last> {
    Last::from_bytes(&std::fs::read(file(dev, "last-action").ok()?).ok()?)
}

/// Whether the phone was touched a moment ago, and nobody has waited since: the next tap can be the second one of a
/// double tap.
pub fn just_touched(dev: &Device) -> bool {
    last(dev).is_some_and(|l| l.just_touched())
}

/// Waits until the phone has settled since the last action. None when there was none in the last seconds, or another
/// command has waited for it: what it did is over then.
pub fn settle(dev: &Device) -> Option<Settled> {
    settle_by(dev, |ring, before, start, how, works| {
        ring.settle_since(before, start, how, works)
    })
}

/// The same, with the screen it led to, as `read` gives it: read in the last moments of the wait where it can be, so
/// that nobody waits for it after that.
pub fn settle_reading(
    dev: &Device,
    read: impl Fn() -> Result<ax::Snapshot>,
) -> (Option<Settled>, Result<ax::Snapshot>) {
    let answers = Answers::open(dev).ok();
    let holds = |s: &Result<ax::Snapshot>| matches!((s, &answers), (Ok(s), Some(answers)) if s.holds(answers));
    let mut snap = None;
    let settled = settle_by(dev, |ring, before, start, how, works| {
        let (settled, s) = ring.settle_reading(before, start, how, works, &read, holds);
        snap = Some(s);
        settled
    });
    (settled, snap.unwrap_or_else(read))
}

fn settle_by(
    dev: &Device,
    wait: impl FnOnce(
        &mut Ring,
        Option<&[u32]>,
        Instant,
        Settle,
        &mut dyn FnMut(Duration) -> bool,
    ) -> Settled,
) -> Option<Settled> {
    let last = last(dev)?;
    let _ = std::fs::remove_file(file(dev, "last-action").ok()?);
    // an Err is a time ahead of the clock, which was set back meanwhile
    let ago = last.ended.elapsed().ok()?;
    let debug = std::env::var_os("AGENT_SIM_DEBUG_SETTLE").is_some();
    let mut how = last.kind.settle();
    if ago >= how.cap {
        return None;
    }
    if debug {
        // wait long for a first movement, to see how long apps take to answer
        how.react = Duration::from_secs(3);
    }
    let before = (!last.before.is_empty()).then_some(&last.before[..]);
    let mut ring = Ring::new(&dev.ring_path().ok()?);
    let start = Instant::now().checked_sub(ago)?;
    let settled = wait(&mut ring, before, start, how, &mut works(dev, last.kind));
    if debug {
        eprintln!("settle: {settled:?} after {:?}", last.kind);
    }
    Some(settled)
}

/// Whether the app in front works on one thing all through a time (`Answers::works`). It is not asked after a button,
/// which leads out of the app, and after a start: SpringBoard has not named the new one yet.
fn works(dev: &Device, after: Kind) -> impl FnMut(Duration) -> bool {
    let answers = (!matches!(after, Kind::Button | Kind::Load)).then(|| Answers::open(dev).ok());
    let app = answers.flatten().and_then(|a| Some((a.front().ok()??, a)));
    // its number in Linux, which takes a look at every process
    let mut linux = None;
    move |time| {
        let Some((pid, answers)) = app.as_ref().filter(|(pid, a)| a.busy(*pid)) else {
            return false;
        };
        let find = || Some(phone::process_ids(dev, |p, _| p == *pid).ok()?.first()?.0);
        linux
            .get_or_insert_with(find)
            .is_some_and(|linux| answers.works(*pid, linux, time))
    }
}

/// Waits until a text field can be looked for: until the phone has settled since the last action. Text for another field
/// leads to no other screen, so then it is enough that the app is done with it.
pub fn before_field(dev: &Device) {
    let left = last(dev)
        .filter(|l| l.kind == Kind::Text)
        .and_then(|l| Settle::ACTION.react.checked_sub(l.ended.elapsed().ok()?));
    if left.is_some_and(|left| app_done(dev, left)) {
        // waited for: whoever looks for the field need not
        let _ = file(dev, "last-action").and_then(|f| Ok(std::fs::remove_file(f)?));
    }
    settle(dev);
}

/// Waits until the main thread of the app in front has done nothing for a moment, but no longer than `timeout`. False
/// when it does not say what it does (an older hook).
fn app_done(dev: &Device, timeout: Duration) -> bool {
    let Ok(answers) = Answers::open(dev) else {
        return false;
    };
    matches!(answers.front(), Ok(Some(pid)) if answers.rests(&[pid], DONE, timeout))
}

/// The text field at this point was tapped: `focus` waits until it has the cursor.
pub fn field_tapped(dev: &Device, at: (f64, f64)) {
    // by its reference, which it keeps when the page makes room for the keyboard
    let field = ax::field_at(dev, at).unwrap_or_default();
    let _ = file(dev, "field-tapped").and_then(|f| Ok(std::fs::write(f, field)?));
}

/// The processes that a text field's page is in, to know when they are done with something. (None of them where the field
/// does not say that it has the cursor.)
pub struct Page {
    answers: Option<Answers>,
    pids: Vec<u32>,
    /// when the field was tapped
    tapped: Option<SystemTime>,
    /// Whether no field at all has the cursor, as the screen says: the tap was lost.
    pub nowhere: bool,
}

impl Page {
    /// Presses keys and waits until the page has done what they do: text goes to it by a shorter way, and would come
    /// before them on a busy phone.
    pub fn press(&self, keys: impl FnOnce() -> Result<()>) -> Result<()> {
        let before = self.answers.as_ref().and_then(|a| a.counts(&self.pids));
        keys()?;
        match (&self.answers, before) {
            (Some(answers), Some(before)) if !before.is_empty() => {
                answers.changed(&before, FOCUS);
                answers.rests(&self.pids, DONE, FOCUS);
            }
            _ => std::thread::sleep(DONE),
        }
        Ok(())
    }

    /// Waits until the page is done with giving the field the cursor and has moved for the keyboard, for up to FOCUS from
    /// the tap on. Keys reach it from then on.
    pub fn rests(&self) {
        if let (Some(answers), false) = (&self.answers, self.pids.is_empty()) {
            let since = self.tapped.and_then(|t| t.elapsed().ok());
            let left = FOCUS.saturating_sub(since.unwrap_or_default());
            answers.rests(&self.pids, DONE, left.max(2 * DONE));
        }
    }
}

/// Waits until the text field that was tapped has the cursor, for up to FOCUS from the tap on (a field that is neither
/// UIKit's nor a web page's does not say so). None when another field still has it after ELSEWHERE.
pub fn focus(dev: &Device) -> Option<Page> {
    let mut page = Page {
        answers: Answers::open(dev).ok(),
        pids: Vec::new(),
        tapped: None,
        nowhere: false,
    };
    let tapped = file(dev, "field-tapped").ok().and_then(|f| {
        let at = std::fs::metadata(&f).ok()?.modified().ok()?;
        Some((std::fs::read_to_string(&f).ok()?, at))
    });
    let Some((field, at)) = tapped else {
        return Some(page);
    };
    page.tapped = Some(at);
    let left = |most: Duration| most.checked_sub(at.elapsed().ok()?);
    let known = left(FOCUS).filter(|_| !field.is_empty());
    let mut watch = known.and_then(|_| ax::Watch::new(dev).ok());
    let mut most = FOCUS;
    while let Some(time) = left(most) {
        let Some(watch) = &mut watch else {
            std::thread::sleep(time);
            break;
        };
        let said = watch.look().ok().map(|s| s.has_focus(&field));
        page.nowhere = said == Some(None);
        most = match said.flatten() {
            Some(true) => {
                page.pids = watch.who();
                return Some(page);
            }
            Some(false) => ELSEWHERE,
            None => FOCUS,
        };
        watch.sleep(left(most).unwrap_or_default());
    }
    (most == FOCUS).then_some(page)
}

/// Waits until what is typed next goes where the last action led: into the page that came up, and there into the
/// field that was tapped. What was typed before stays where it is, so more of it need not wait for the screen.
pub fn before_typing(dev: &Device) {
    let rest = |of: Duration, since: SystemTime| {
        if let Some(left) = since.elapsed().ok().and_then(|t| of.checked_sub(t)) {
            std::thread::sleep(left);
        }
    };
    match last(dev) {
        Some(l) if matches!(l.kind, Kind::Typing | Kind::Text) => rest(KEY, l.ended),
        _ => {
            settle(dev);
        }
    }
    focus(dev);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_action_survives_its_file() {
        for kind in Kind::ALL {
            let last = Last {
                kind,
                ended: UNIX_EPOCH + Duration::from_nanos(1_790_000_000_123_456_789),
                before: vec![0xff00_1122, 0, 7],
            };
            assert_eq!(Last::from_bytes(&last.to_bytes()), Some(last));
        }
        // a phone that draws nothing has no screen to note
        let none = Last {
            kind: Kind::Touch,
            ended: UNIX_EPOCH,
            before: Vec::new(),
        };
        assert_eq!(Last::from_bytes(&none.to_bytes()), Some(none));
        assert_eq!(Last::from_bytes(b""), None);
        assert_eq!(Last::from_bytes(b"\x00short"), None);
        assert_eq!(Last::from_bytes(b"\x0912345678"), None);
    }

    #[test]
    fn a_tap_can_be_the_second_of_a_double_tap_only_soon_after_the_first() {
        let after = |kind, ms| {
            Last {
                kind,
                ended: SystemTime::now() - Duration::from_millis(ms),
                before: Vec::new(),
            }
            .just_touched()
        };
        assert!(after(Kind::Touch, 0));
        assert!(!after(Kind::Touch, 400));
        assert!(!after(Kind::Typing, 0));
    }
}
