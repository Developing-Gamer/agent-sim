//! What the commands ask of the phones: a trait, so that each command is tested without one, and agent-sim's own.

use crate::ax::{self, Snapshot};
use crate::cmd::{self, Image, KeyAction, Shot};
use crate::device::{self, Device};
use crate::input;
use crate::last;
use crate::phone::{self, Screen};
use crate::ring::{Ring, Settle, Settled};
use anyhow::{Context, Result};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Phone {
    pub name: String,
    pub udid: String,
    pub model: String,
    pub version: String,
    pub running: bool,
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub id: String,
    pub name: String,
    /// Installed by a person, not part of iOS.
    pub user: bool,
}

/// One thing to do to a phone. Points are the upright screen's, as a snapshot has them.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Tap {
        at: (f64, f64),
        /// What the snapshot calls the element there; empty for a bare point.
        role: String,
        orientation: Option<String>,
        hold_ms: u64,
    },
    Fill {
        at: (f64, f64),
        what: String,
        role: String,
        text: String,
    },
    Type(String),
    Key(String),
    Press(&'static str),
    Swipe {
        from: (f64, f64),
        to: (f64, f64),
        ms: u64,
    },
    /// `amount` as `agent-sim scroll` takes it: 1 is 35% of the screen.
    Scroll {
        direction: &'static str,
        amount: f64,
    },
    Pinch {
        at: (f64, f64),
        from: f64,
        to: f64,
    },
    Rotate(&'static str),
    Launch {
        bundle: String,
        args: Vec<String>,
    },
    Terminate(String),
    OpenUrl(String),
    Install(PathBuf),
    Uninstall(String),
    Clipboard(String),
    Appearance(&'static str),
    Privacy {
        action: &'static str,
        service: String,
        bundle: String,
    },
    Location(f64, f64),
    Push {
        bundle: String,
        payload: String,
    },
}

/// The screen at one moment, for `settle` to compare with.
pub type Mark = Option<Vec<u32>>;

pub trait Phones: Send + Sync {
    /// The phones a caller may use.
    fn list(&self) -> Result<Vec<Phone>>;
    fn up(&self, phone: &str) -> Result<()>;
    fn down(&self, phone: &str) -> Result<()>;
    /// Does something, and returns what agent-sim's command says it did.
    fn act(&self, phone: &str, act: &Act) -> Result<String>;
    /// Waits until what was last done to the phone, from here or by another agent-sim command, shows on its screen.
    /// None when that is long over, or something has waited for it.
    fn rest(&self, phone: &str) -> Option<Settled>;
    fn mark(&self, phone: &str) -> Mark;
    fn settle(&self, phone: &str, before: &Mark, how: Settle) -> Settled;
    fn look(&self, phone: &str) -> Result<Snapshot>;
    /// The upright screen's width and height in points: as the app in front has it, which may not turn with the phone.
    fn size(&self, phone: &str, orientation: Option<&str>) -> Result<(f64, f64)>;
    /// How many pixels the phone draws to a point: 2, or 1 or 3 if it was set up so.
    fn density(&self, phone: &str) -> Result<f64>;
    /// The screen as a PNG with `scale` pixels to a point, at most what the phone draws.
    fn picture(&self, phone: &str, scale: f64, region: Option<[f64; 4]>) -> Result<Image>;
    fn apps(&self, phone: &str) -> Result<Vec<Installed>>;
    fn clipboard(&self, phone: &str) -> Result<String>;
}

/// The phones of this machine.
pub struct Own {
    /// The phone the server was started for, offered whatever its name is.
    pub device: String,
}

impl Phones for Own {
    fn list(&self) -> Result<Vec<Phone>> {
        let mut out = Vec::new();
        let Ok(var) = std::fs::read_dir(device::data_dir()?.join("var")) else {
            return Ok(out);
        };
        for e in var.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let Some(name) = file.strip_prefix("device-a64-") else {
                continue;
            };
            // saved phones are never started, and the pool's are pool.sh's to hand out
            if name != self.device
                && ["snap-", "base-", "pool"]
                    .iter()
                    .any(|p| name.starts_with(p))
            {
                continue;
            }
            // (Device::find would wake a paused phone)
            let Ok(dev) = Device::peek(name) else {
                continue;
            };
            let Ok(env) = phone::sim_env(&dev) else {
                continue;
            };
            let get = |key: &str| env.get(key).cloned().unwrap_or_default();
            out.push(Phone {
                name: name.into(),
                udid: get("SIMULATOR_UDID"),
                model: get("SIMULATOR_MODEL_IDENTIFIER"),
                version: get("SIMULATOR_RUNTIME_VERSION"),
                running: phone::is_running(&dev),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn up(&self, phone: &str) -> Result<()> {
        cmd::up(phone)
    }

    fn down(&self, phone: &str) -> Result<()> {
        cmd::down(phone)
    }

    fn act(&self, phone: &str, act: &Act) -> Result<String> {
        let dev = &Device::find(phone)?;
        match act {
            Act::Tap {
                at,
                role,
                orientation,
                hold_ms,
            } => cmd::tap_at(dev, *at, role, orientation.clone(), *hold_ms).map(|()| String::new()),
            Act::Fill {
                at,
                what,
                role,
                text,
            } => cmd::fill_at(dev, *at, what, role, text, true),
            Act::Type(text) => cmd::type_text(dev, text, false),
            Act::Key(name) => {
                let shift = shifted(name);
                if shift {
                    cmd::key(dev, "shift", KeyAction::Down)?;
                }
                // (a web page's field misses a key that is up again before the page has seen it)
                let done = cmd::key(dev, name, KeyAction::Press(150));
                if shift {
                    cmd::key(dev, "shift", KeyAction::Up)?;
                }
                done
            }
            Act::Press(button) => cmd::press(dev, button, 100),
            Act::Swipe { from, to, ms } => cmd::swipe(dev, *from, *to, *ms),
            Act::Scroll { direction, amount } => cmd::scroll(dev, direction, *amount),
            Act::Pinch { at, from, to } => cmd::pinch(dev, at.0, at.1, *from, *to, 400),
            Act::Rotate(to) => cmd::set_orientation(dev, Some(to)),
            Act::Launch { bundle, args } => cmd::launch(dev, bundle, false, &[], args),
            Act::Terminate(bundle) => cmd::terminate(dev, bundle),
            Act::OpenUrl(url) => cmd::open_url(dev, url),
            Act::Install(app) => cmd::install(dev, app),
            Act::Uninstall(bundle) => cmd::uninstall(dev, bundle),
            Act::Clipboard(text) => cmd::clipboard(dev, Some(text)),
            Act::Appearance(mode) => cmd::appearance(dev, mode),
            Act::Privacy {
                action,
                service,
                bundle,
            } => cmd::privacy(dev, action, service, Some(bundle)),
            Act::Location(lat, lon) => cmd::location_set(dev, *lat, *lon),
            Act::Push { bundle, payload } => cmd::push_json(dev, Some(bundle), payload.as_bytes()),
        }
    }

    fn rest(&self, phone: &str) -> Option<Settled> {
        last::settle(&Device::find(phone).ok()?)
    }

    fn mark(&self, phone: &str) -> Mark {
        ring(phone).ok()?.mark()
    }

    fn settle(&self, phone: &str, before: &Mark, how: Settle) -> Settled {
        match ring(phone) {
            Ok(mut r) => r.settle(before.as_deref(), how),
            Err(_) => Settled {
                changed: false,
                quiet: false,
                waited: std::time::Duration::ZERO,
                first_move: None,
                seen: false,
            },
        }
    }

    fn look(&self, phone: &str) -> Result<Snapshot> {
        ax::snapshot(&Device::find(phone)?)
    }

    fn size(&self, phone: &str, orientation: Option<&str>) -> Result<(f64, f64)> {
        let dev = &Device::find(phone)?;
        let turned = orientation.map_or_else(|| cmd::input_orientation(dev), str::to_string);
        Ok(cmd::upright_bounds(Screen::of(dev)?, &turned))
    }

    fn density(&self, phone: &str) -> Result<f64> {
        let dev = &Device::find(phone)?;
        let frame = Ring::new(&dev.ring_path()?).latest();
        let frame = frame.context("no frame yet: is the phone running?")?;
        Ok((frame.width as f64 / Screen::of(dev)?.width).round())
    }

    fn picture(&self, phone: &str, scale: f64, region: Option<[f64; 4]>) -> Result<Image> {
        let shot = Shot {
            jpeg: None,
            scale: Some(scale),
            region,
        };
        cmd::screenshot_image(&Device::find(phone)?, shot)
    }

    fn apps(&self, phone: &str) -> Result<Vec<Installed>> {
        Ok(installed(&cmd::apps(&Device::find(phone)?, true)?))
    }

    fn clipboard(&self, phone: &str) -> Result<String> {
        cmd::clipboard(&Device::find(phone)?, None)
    }
}

fn ring(phone: &str) -> Result<Ring> {
    Ok(Ring::new(&Device::find(phone)?.ring_path()?))
}

/// Whether a key is a capital letter or a sign, which is another key with shift held.
fn shifted(key: &str) -> bool {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => input::key_usage(c).is_some_and(|(_, shift)| shift),
        _ => false,
    }
}

/// The rows of `agent-sim apps`: id, name and kind with tabs between them.
fn installed(rows: &str) -> Vec<Installed> {
    rows.lines()
        .filter_map(|row| {
            let (id, rest) = row.split_once('\t')?;
            let (name, kind) = rest.rsplit_once('\t')?;
            Some(Installed {
                id: id.into(),
                name: name.trim().into(),
                user: kind == "user",
            })
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Phones of paper: they show the screens they are given, one for each thing done to them, and note what was
    /// done.
    #[derive(Default)]
    pub struct Paper {
        pub phones: Mutex<Vec<Phone>>,
        pub screens: Mutex<Vec<Snapshot>>,
        /// What the next looks see instead.
        pub first: Mutex<Vec<Snapshot>>,
        pub done: Mutex<Vec<Act>>,
        /// What the next act fails with.
        pub fails: Mutex<Option<String>>,
        /// What the next act says it did.
        pub says: Mutex<String>,
    }

    impl Phones for Arc<Paper> {
        fn list(&self) -> Result<Vec<Phone>> {
            Ok(self.phones.lock().unwrap().clone())
        }
        fn up(&self, phone: &str) -> Result<()> {
            self.set(phone, true);
            Ok(())
        }
        fn down(&self, phone: &str) -> Result<()> {
            self.set(phone, false);
            Ok(())
        }
        fn act(&self, _: &str, act: &Act) -> Result<String> {
            if let Some(why) = self.fails.lock().unwrap().take() {
                anyhow::bail!(why);
            }
            self.done.lock().unwrap().push(act.clone());
            let mut screens = self.screens.lock().unwrap();
            if screens.len() > 1 {
                screens.remove(0);
            }
            Ok(std::mem::take(&mut *self.says.lock().unwrap()))
        }
        fn rest(&self, phone: &str) -> Option<Settled> {
            Some(self.settle(phone, &None, Settle::ACTION))
        }
        fn mark(&self, _: &str) -> Mark {
            None
        }
        fn settle(&self, _: &str, _: &Mark, how: Settle) -> Settled {
            Settled {
                changed: true,
                quiet: how.quiet < how.cap,
                waited: how.quiet,
                first_move: None,
                seen: true,
            }
        }
        fn look(&self, _: &str) -> Result<Snapshot> {
            if let Some(s) = self.first.lock().unwrap().pop() {
                return Ok(s);
            }
            // (a snapshot has no Clone)
            let screens = self.screens.lock().unwrap();
            Ok(serde_json::from_value(serde_json::to_value(&screens[0])?)?)
        }
        fn size(&self, _: &str, _: Option<&str>) -> Result<(f64, f64)> {
            Ok((400.0, 800.0))
        }
        fn density(&self, _: &str) -> Result<f64> {
            Ok(2.0)
        }
        fn picture(&self, _: &str, scale: f64, region: Option<[f64; 4]>) -> Result<Image> {
            let [.., w, h] = region.unwrap_or([0.0, 0.0, 400.0, 800.0]);
            Ok(Image {
                bytes: format!("{scale} {region:?}").into_bytes(),
                mime: "image/png",
                width: (w * scale) as usize,
                height: (h * scale) as usize,
            })
        }
        fn apps(&self, _: &str) -> Result<Vec<Installed>> {
            Ok(installed(
                "com.example.demo\tDemo\tuser\ncom.example.two\tTwin\tuser\ncom.example.twin\ttwin\tuser\n\
                 com.apple.CarPlaySettings\tSettings\tsystem\ncom.apple.Preferences\tSettings\tsystem",
            ))
        }
        fn clipboard(&self, _: &str) -> Result<String> {
            Ok("copied".into())
        }
    }

    impl Paper {
        fn set(&self, phone: &str, running: bool) {
            for p in self.phones.lock().unwrap().iter_mut() {
                if p.name == phone {
                    p.running = running;
                }
            }
        }
    }

    #[test]
    fn capitals_and_signs_need_shift() {
        for key in ["A", "!", "?"] {
            assert!(shifted(key), "{key}");
        }
        for key in ["a", "1", "/", "return", ""] {
            assert!(!shifted(key), "{key}");
        }
    }

    #[test]
    fn app_rows_are_read() {
        let got = installed("a.b\tMy\tApp\tuser\nc.d\t\tsystem");
        assert_eq!(
            (got[0].id.as_str(), got[0].name.as_str(), got[0].user),
            ("a.b", "My\tApp", true)
        );
        assert_eq!((got[1].name.as_str(), got[1].user), ("", false));
        // what `apps` says when there are none
        assert!(installed("no apps installed yet (`agent-sim install`)").is_empty());
    }
}
