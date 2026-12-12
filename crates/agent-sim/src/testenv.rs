//! A known starting state for tests: the phone's settings in one command (`agent-sim env`), and saved phones to start
//! each run from (`agent-sim snapshot-phone save|restore`, x86Sim's `clone` of a phone that is off).
//!
//! The phone's clock cannot be set: it reads the machine's time (x86Sim has no clock override). `status-bar --time`
//! fixes the time the status bar shows, which is what screenshots need.

use crate::cmd;
use crate::device::Device;
use crate::phone;
use anyhow::{Context, Result, bail};
use std::process::Command;

/// What `agent-sim env` sets; each is left as it is when not given.
#[derive(Default, Debug, Clone)]
pub struct Settings {
    pub appearance: Option<String>,
    /// preferred languages, comma-separated (fr-CA,en)
    pub language: Option<String>,
    /// region format, e.g. fr_CA
    pub locale: Option<String>,
    /// an Olson time zone (Europe/Paris), or `host`
    pub timezone: Option<String>,
    /// a Dynamic Type size (large, extra-large, accessibility-medium...)
    pub content_size: Option<String>,
    pub status_bar_time: Option<String>,
    pub battery: Option<u8>,
    pub location: Option<String>,
    /// SERVICE=BUNDLE_ID permissions to grant
    pub grant: Vec<String>,
    pub keychain_reset: bool,
}

impl Settings {
    fn is_empty(&self) -> bool {
        self.appearance.is_none()
            && self.language.is_none()
            && self.locale.is_none()
            && self.timezone.is_none()
            && self.content_size.is_none()
            && self.status_bar_time.is_none()
            && self.battery.is_none()
            && self.location.is_none()
            && self.grant.is_empty()
            && !self.keychain_reset
    }

    /// The settings that take effect only when the phone (or its apps) start again.
    fn needs_restart(&self) -> bool {
        self.timezone.is_some() || self.language.is_some() || self.locale.is_some()
    }
}

fn x86sim_line(dev: &Device, args: &[&str]) -> Result<String> {
    Ok(phone::x86sim_ok(dev, args)?.trim_end().to_string())
}

/// Sets what is given and says what changed; with nothing given, prints the current settings. Time zone and
/// language apply when the phone (time zone) or the app (language) starts again: `restart` reboots the phone after
/// setting them, before the settings that live in the running phone (status bar, location, appearance).
pub fn apply(name: &str, s: &Settings, restart: bool) -> Result<String> {
    let dev = Device::find(name)?;
    if s.is_empty() {
        let mut out = vec![
            format!("timezone: {}", x86sim_line(&dev, &["timezone"])?),
            x86sim_line(&dev, &["locale"])?,
        ];
        out.push(x86sim_line(&dev, &["ui"])?);
        return Ok(out.join("\n"));
    }
    for g in &s.grant {
        if g.split_once('=').is_none() {
            bail!("--grant SERVICE=BUNDLE_ID (e.g. photos=com.example.app), not {g}");
        }
    }
    let loc = s.location.as_deref().map(cmd::parse_lat_lon).transpose()?;
    let mut out = Vec::new();
    let was_running = phone::is_running(&dev);
    // set on a running phone, the language went back to the old one when the phone stopped (its preferences daemon
    // wrote what it held): with --restart they are set while it is off
    let reboot = restart && s.needs_restart() && was_running;
    if reboot {
        phone::script("phone.sh", &["stop", name], &[])?;
    }
    if let Some(tz) = &s.timezone {
        x86sim_line(&dev, &["timezone", tz])?;
        out.push(format!("timezone {tz}"));
    }
    // SpringBoard's processes before a language change: on a running phone SpringBoard restarts for it a few seconds
    // later (as on a phone), and a launch or a tap sent meanwhile is lost
    let springboard_before =
        (was_running && !reboot && changes_language(&dev, s.language.as_deref()))
            .then(|| springboard_pids(&dev))
            .flatten();
    if s.language.is_some() || s.locale.is_some() {
        let mut a = vec!["locale"];
        if let Some(l) = &s.language {
            a.extend(["--language", l]);
        }
        if let Some(l) = &s.locale {
            a.extend(["--locale", l]);
        }
        x86sim_line(&dev, &a)?;
        out.push(format!(
            "language {} locale {}",
            s.language.as_deref().unwrap_or("(kept)"),
            s.locale.as_deref().unwrap_or("(kept)")
        ));
    }
    if let Some(c) = &s.content_size {
        x86sim_line(&dev, &["ui", "content_size", c])?;
        out.push(format!("content size {c}"));
    }
    if s.keychain_reset {
        x86sim_line(&dev, &["keychain", "reset"])?;
        out.push("keychain emptied".into());
    }
    if reboot {
        cmd::up(name)?;
        out.push("restarted the phone for the time zone and language".into());
    } else if s.needs_restart() && was_running {
        if let Some(before) = springboard_before {
            out.push(wait_springboard_restart(&dev, &before));
        }
        out.push(
            "the time zone applies at the next boot and the language at each app's next start \
             (--restart reboots the phone now)"
                .into(),
        );
    } else if s.needs_restart() {
        out.push("the phone is off: it boots with these".into());
    }
    let live = s.appearance.is_some()
        || s.status_bar_time.is_some()
        || s.battery.is_some()
        || loc.is_some()
        || !s.grant.is_empty();
    if live && !phone::is_running(&dev) {
        bail!(
            "{}; appearance, status bar, location and permissions need the phone running (`agent-sim up`)",
            out.join(", ")
        );
    }
    if let Some(a) = &s.appearance {
        out.push(cmd::appearance(&dev, a)?);
    }
    if s.status_bar_time.is_some() || s.battery.is_some() {
        cmd::status_bar(&dev, s.status_bar_time.as_deref(), s.battery, false, false)?;
        out.push(format!(
            "status bar{}{}",
            s.status_bar_time
                .as_deref()
                .map(|t| format!(" time {t}"))
                .unwrap_or_default(),
            s.battery
                .map(|b| format!(" battery {b}%"))
                .unwrap_or_default()
        ));
    }
    if let Some((lat, lon)) = loc {
        out.push(cmd::location_set(&dev, lat, lon)?);
    }
    for g in &s.grant {
        let (service, bundle) = g.split_once('=').unwrap_or_default();
        out.push(cmd::privacy(&dev, "grant", service, Some(bundle))?);
    }
    Ok(out.join("\n"))
}

/// The device a saved phone is kept as.
fn snap_device(snap: &str) -> Result<String> {
    if snap.is_empty()
        || !snap
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("a saved phone's name is letters, digits, - and _ ({snap:?})");
    }
    Ok(format!("snap-{snap}"))
}

/// `x86sim ARGS` from x86Sim's data directory, for commands that name devices themselves (clone, device delete).
fn x86sim_global(args: &[&str]) -> Result<String> {
    let out = Command::new(phone::x86sim()?)
        .arg("x86sim")
        .args(args)
        .current_dir(crate::device::data_dir()?)
        .output()
        .context("running x86sim")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("failed");
        bail!("x86sim {}: {msg}", args.join(" "));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn exists(name: &str) -> bool {
    Device::find(name).is_ok()
}

/// Saves the phone as it is now (apps, data, settings) under `snap`: a copy made with `x86sim clone` while it is
/// off (about 15 s). A running phone is stopped for the copy and booted again.
pub fn save(name: &str, snap: &str) -> Result<String> {
    let target = snap_device(snap)?;
    let dev = Device::find(name)?;
    let was_running = phone::is_running(&dev);
    phone::script("phone.sh", &["stop", name], &[])?;
    if exists(&target) {
        x86sim_global(&["device", "delete", &target, "--stop"])?;
    }
    let r = x86sim_global(&["clone", name, &target]);
    if was_running {
        cmd::up(name)?;
    }
    r?;
    Ok(format!(
        "saved {name} as {snap}{}",
        if was_running {
            " (and booted it again)"
        } else {
            ""
        }
    ))
}

/// Puts the phone back to a saved state: the phone is deleted and made again as a copy of the saved one, then
/// booted when `boot`.
pub fn restore(name: &str, snap: &str, boot: bool) -> Result<String> {
    let source = snap_device(snap)?;
    if name == source {
        bail!("{name} is the saved phone itself");
    }
    if !exists(&source) {
        bail!("no saved phone {snap} (`agent-sim snapshot-phone save {snap}` makes one)");
    }
    if exists(name) {
        let _ = phone::script("phone.sh", &["stop", name], &[]);
        x86sim_global(&["device", "delete", name, "--stop"])?;
    }
    x86sim_global(&["clone", &source, name])?;
    if boot {
        cmd::up(name)?;
    }
    Ok(format!(
        "{name} restored from {snap}{}",
        if boot { " and booted" } else { "" }
    ))
}

pub fn list() -> Result<String> {
    let var = crate::device::data_dir()?.join("var");
    let mut names: Vec<String> = std::fs::read_dir(&var)
        .with_context(|| format!("reading {}", var.display()))?
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_prefix("device-a64-snap-")
                .map(String::from)
        })
        .collect();
    names.sort();
    Ok(if names.is_empty() {
        "no saved phones (`agent-sim snapshot-phone save NAME`)".into()
    } else {
        names.join("\n")
    })
}

pub fn delete(snap: &str) -> Result<String> {
    let d = snap_device(snap)?;
    if !exists(&d) {
        bail!("no saved phone {snap}");
    }
    x86sim_global(&["device", "delete", &d])?;
    Ok(format!("deleted {snap}"))
}

/// Whether `language` differs from the phone's preferred languages (`x86sim locale` prints "languages: en-US", more
/// than one comma-separated).
fn changes_language(dev: &Device, language: Option<&str>) -> bool {
    let Some(l) = language else { return false };
    let want = l.replace(' ', "");
    x86sim_line(dev, &["locale"]).map_or(true, |cur| {
        !cur.lines().any(|line| {
            line.strip_prefix("languages: ")
                .is_some_and(|v| v.replace(' ', "") == want)
        })
    })
}

/// SpringBoard's Linux process ids, or None when it cannot be found.
fn springboard_pids(dev: &Device) -> Option<Vec<u32>> {
    let p: Vec<u32> = phone::process_ids(dev, |_, exe| exe == "SpringBoard")
        .ok()?
        .into_iter()
        .map(|(linux, _)| linux)
        .collect();
    (!p.is_empty()).then_some(p)
}

/// Waits for SpringBoard to restart after a language change (it went in 5-6 s on the test VM, and answered again
/// about 4 s later) and says how it went.
fn wait_springboard_restart(dev: &Device, before: &[u32]) -> String {
    let start = std::time::Instant::now();
    let mut restarted = false;
    while start.elapsed() < std::time::Duration::from_secs(25) {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let now = springboard_pids(dev);
        if !restarted
            && now
                .as_deref()
                .is_none_or(|n| n.iter().all(|p| !before.contains(p)))
        {
            restarted = true;
        }
        if restarted && now.is_some() && phone::springboard_answers(dev) == Some(true) {
            return format!(
                "SpringBoard restarted for the language ({:.1} s): the home screen shows it",
                start.elapsed().as_secs_f64()
            );
        }
        // the language was already in place: SpringBoard did not restart
        if !restarted && start.elapsed() > std::time::Duration::from_secs(12) {
            return "SpringBoard did not restart (the language may be the same as before)".into();
        }
    }
    if springboard_pids(dev).is_none() {
        // launchd_sim missed its exit once (SpringBoard left a zombie): the watchdog restarts such a phone
        return "SpringBoard has not come back after the language change; if it is not back within a minute, the \
                phone's watchdog restarts the phone (or `agent-sim up` does now)"
            .into();
    }
    "SpringBoard is restarting for the language and does not answer yet".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_phone_names() {
        assert_eq!(snap_device("ready-1").unwrap(), "snap-ready-1");
        assert!(snap_device("").is_err());
        assert!(snap_device("../p").is_err());
        assert!(snap_device("a b").is_err());
    }

    #[test]
    fn what_needs_a_restart() {
        let s = Settings {
            appearance: Some("dark".into()),
            ..Default::default()
        };
        assert!(!s.is_empty());
        assert!(!s.needs_restart());
        let s = Settings {
            timezone: Some("Europe/Paris".into()),
            ..Default::default()
        };
        assert!(s.needs_restart());
        assert!(Settings::default().is_empty());
    }
}
