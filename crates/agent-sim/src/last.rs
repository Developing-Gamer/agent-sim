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
/// How long a key takes at most until the app has it. Text goes to the app by a shorter way and could overtake it.
const KEY: Duration = Duration::from_millis(100);

/// What was done, for how the phone answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A touch, a turn, a change of appearance
    Touch,
    /// Text or keys
    Typing,
    /// A hardware button
    Button,
    /// An app started, or a URL opened
    Load,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Touch, Self::Typing, Self::Button, Self::Load];

    fn settle(self) -> Settle {
        match self {
            Self::Touch | Self::Typing => Settle::ACTION,
            Self::Button => Settle::BUTTON,
            Self::Load => Settle::LOAD,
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

/// Waits until the phone has settled since the last action. None when there was none in the last seconds, or another
/// command has waited for it: what it did is over then.
pub fn settle(dev: &Device) -> Option<Settled> {
    settle_by(dev, Ring::settle_since)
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
    let settled = settle_by(dev, |ring, before, start, how| {
        let (settled, s) = ring.settle_reading(before, start, how, &read, holds);
        snap = Some(s);
        settled
    });
    (settled, snap.unwrap_or_else(read))
}

fn settle_by(
    dev: &Device,
    wait: impl FnOnce(&mut Ring, Option<&[u32]>, Instant, Settle) -> Settled,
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
    let settled = wait(&mut ring, before, Instant::now().checked_sub(ago)?, how);
    if debug {
        eprintln!("settle: {settled:?} after {:?}", last.kind);
    }
    Some(settled)
}

/// A text field was tapped: `before_typing` waits until it has the focus.
pub fn field_tapped(dev: &Device) {
    let _ = file(dev, "field-tapped").and_then(|f| Ok(std::fs::write(f, "")?));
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
        Some(l) if l.kind == Kind::Typing => rest(KEY, l.ended),
        _ => {
            settle(dev);
        }
    }
    let tapped = file(dev, "field-tapped")
        .ok()
        .and_then(|f| std::fs::metadata(f).ok()?.modified().ok());
    if let Some(at) = tapped {
        rest(FOCUS, at);
    }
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
}
