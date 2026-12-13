//! Apple's iOS Simulator inside a Mac, driven over SSH: the pool of simulators, and the backend agent-sim's phone
//! commands use when the device is named `mac:SIMULATOR` or `mac:MAC/SIMULATOR` (`agent-sim -d mac:m1/agent-sim\ 1
//! snapshot`).
//!
//! The seam is the device name: main.rs hands any command for a `mac:` device to [`phone_command`] before x86Sim is
//! looked for, so the same commands, `snapshot` references (`@e3`) and MCP tools work on both. Here they become
//! `xcrun simctl` (apps, screen, settings, push, location, recording), `xcodebuild test-without-building` (tests) and
//! agent-device (callstack/agent-device, MIT) for the accessibility tree and touches, run on the Mac.

use super::guest;
use super::vm::{self, Config};
use crate::Command;
use crate::ax::{Element, Snapshot};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::Path;

/// The pool's simulators are named `agent-sim N`.
const POOL_PREFIX: &str = "agent-sim ";

/// A simulator in a Mac.
pub struct Target {
    pub cfg: Config,
    pub udid: String,
    pub name: String,
}

/// `mac:SIM`, `mac:MAC/SIM` or `mac:` (the Mac's first booted simulator). SIM is a name or a UDID.
pub fn parse(device: &str) -> Option<(String, String)> {
    let rest = device.strip_prefix("mac:")?;
    Some(match rest.split_once('/') {
        Some((m, s)) => (m.to_string(), s.to_string()),
        None => (vm::pick(None), rest.to_string()),
    })
}

impl Target {
    pub fn find(device: &str) -> Result<Self> {
        let (mac, sim) = parse(device).context("not a mac: device")?;
        let cfg = Config::load(&vm::mac_dir(&mac)?)?;
        require_xcode(&cfg)?;
        let list: Value =
            serde_json::from_str(&guest::run_ok(&cfg, "xcrun simctl list devices -j", b"")?)?;
        let mut all = Vec::new();
        for devs in list["devices"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
        {
            for d in devs.as_array().into_iter().flatten() {
                let s = |k: &str| d[k].as_str().unwrap_or_default().to_string();
                all.push((s("udid"), s("name"), s("state")));
            }
        }
        let hit = if sim.is_empty() {
            all.iter().find(|(_, _, st)| st == "Booted")
        } else {
            all.iter().find(|(u, n, _)| u == &sim || n == &sim)
        };
        let (udid, name, _) = hit.cloned().with_context(|| {
            format!("no simulator {sim:?} on {mac} (`agent-sim mac -m {mac} sims list`)")
        })?;
        Ok(Self { cfg, udid, name })
    }

    fn simctl(&self, args: &str) -> Result<String> {
        guest::run_ok(&self.cfg, &format!("xcrun simctl {args}"), b"")
    }

    fn ad(&self, args: &str) -> Result<String> {
        guest::run_ok(
            &self.cfg,
            &format!(
                "export PATH=\"$HOME/.npm-global/bin:/usr/local/bin:$PATH\"; agent-device {args} --platform ios --udid {}",
                self.udid
            ),
            b"",
        )
    }

    fn screenshot_png(&self) -> Result<Vec<u8>> {
        let out = guest::run(
            &self.cfg,
            &format!(
                "f=$(mktemp -t agent-sim).png; xcrun simctl io {} screenshot --type=png \"$f\" >/dev/null 2>&1 && cat \"$f\"; rm -f \"$f\"",
                self.udid
            ),
            b"",
        )?;
        if !out.stdout.starts_with(b"\x89PNG") {
            bail!("the simulator gave no screenshot (is it booted? `agent-sim mac sims pool`)");
        }
        Ok(out.stdout)
    }

    /// The accessibility tree as agent-sim's snapshot, through agent-device on the Mac. Coordinates are in points.
    fn snapshot(&self) -> Result<Snapshot> {
        let v: Value = serde_json::from_str(&self.ad("snapshot -i --json")?)
            .context("agent-device's snapshot is not JSON (is agent-device installed on the Mac? npm i -g agent-device)")?;
        let nodes = v["nodes"]
            .as_array()
            .or_else(|| v["data"]["nodes"].as_array())
            .cloned()
            .unwrap_or_default();
        let mut elements = Vec::new();
        for n in nodes {
            let r = &n["rect"];
            let f = |k: &str| r[k].as_f64().unwrap_or(0.0);
            let s = |k: &str| n[k].as_str().filter(|x| !x.is_empty()).map(str::to_string);
            elements.push(Element {
                reference: format!("e{}", elements.len() + 1),
                role: s("kind").unwrap_or_else(|| "other".into()),
                label: s("label"),
                value: s("value"),
                hint: None,
                id: s("identifier"),
                states: vec![],
                frame: [f("x"), f("y"), f("width"), f("height")],
                point: None,
                owner: v["appBundleId"].as_str().unwrap_or("").to_string(),
            });
        }
        Ok(Snapshot {
            app: v["appBundleId"].as_str().map(str::to_string),
            locked: false,
            notification_center: false,
            switcher: false,
            modal: None,
            modal_not_answering: false,
            app_not_answering: false,
            orientation: None,
            elements,
        })
    }

    fn state_file(&self) -> Result<std::path::PathBuf> {
        Ok(vm::mac_dir(&self.cfg.name)?.join(format!("snapshot-{}.json", self.udid)))
    }

    /// A tap target: `x y` in points, `@e3`, or text an element shows.
    fn point(&self, target: &[String]) -> Result<(f64, f64, String)> {
        match target {
            [x, y] if x.parse::<f64>().is_ok() && y.parse::<f64>().is_ok() => {
                Ok((x.parse()?, y.parse()?, format!("({x},{y})")))
            }
            [r] if r.starts_with('@') => {
                let s: Snapshot = serde_json::from_slice(
                    &std::fs::read(self.state_file()?)
                        .context("no snapshot yet: `agent-sim snapshot` first")?,
                )?;
                let e = s
                    .elements
                    .iter()
                    .find(|e| e.reference == r[1..])
                    .with_context(|| format!("no element {r} in the last snapshot"))?;
                let (x, y) = e.center();
                Ok((x, y, format!("{r} {}", e.label.clone().unwrap_or_default())))
            }
            words => {
                let text = words.join(" ");
                let s = self.snapshot()?;
                let e = crate::ax::find(&s, &text)
                    .with_context(|| format!("nothing on screen matches \"{text}\""))?;
                let (x, y) = e.center();
                Ok((x, y, format!("\"{text}\"")))
            }
        }
    }
}

fn require_xcode(cfg: &Config) -> Result<()> {
    let out = guest::run(cfg, "xcrun simctl help >/dev/null 2>&1", b"")?;
    if !out.status.success() {
        bail!(
            "{} has no Xcode yet: download Xcode's .xip from developer.apple.com (with your Apple Account), then \
             `agent-sim mac -m {} xcode Xcode.xip`",
            cfg.name,
            cfg.name
        );
    }
    Ok(())
}

fn q(s: &str) -> String {
    guest::shell_quote(s)
}

/// Copies a host path (a file or an .app directory) into the Mac and returns its path there.
fn push_path(t: &Target, path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .context("a file name")?
        .to_string_lossy()
        .to_string();
    let dir = "agent-sim/incoming";
    guest::run_ok(&t.cfg, &format!("mkdir -p ~/{dir}"), b"")?;
    if path.is_dir() {
        // a directory (an .app) goes over as a tar stream
        let tar = std::process::Command::new("tar")
            .arg("-C")
            .arg(path.parent().unwrap_or(Path::new(".")))
            .args(["-cf", "-"])
            .arg(&name)
            .output()?;
        if !tar.status.success() {
            bail!("tar of {} failed", path.display());
        }
        guest::run_ok(
            &t.cfg,
            &format!("rm -rf ~/{dir}/{0} && tar -C ~/{dir} -xf -", q(&name)),
            &tar.stdout,
        )?;
    } else {
        guest::copy_to(&t.cfg, path, &format!("{dir}/{name}"))?;
    }
    Ok(format!("$HOME/{dir}/{name}"))
}

/// Runs a phone command against a simulator in a Mac. None when the command is not a phone command for a device.
pub fn phone_command(device: &str, command: &Command) -> Result<String> {
    let t = Target::find(device)?;
    let u = t.udid.clone();
    Ok(match command {
        Command::Up { .. } => {
            let _ = t.simctl(&format!("boot {u}"));
            t.simctl(&format!("bootstatus {u} -b"))?;
            format!("{} is booted", t.name)
        }
        Command::Down => {
            t.simctl(&format!("shutdown {u}"))?;
            format!("{} is shut down", t.name)
        }
        Command::Status => t.simctl("list devices booted")?,
        Command::Screenshot {
            out, compare: None, ..
        } => {
            let out = out.clone().unwrap_or_else(|| "screenshot.png".into());
            std::fs::write(&out, t.screenshot_png()?)?;
            out.display().to_string()
        }
        Command::Snapshot { json, .. } => {
            let s = t.snapshot()?;
            std::fs::write(t.state_file()?, serde_json::to_vec(&s)?)?;
            if *json {
                serde_json::to_string_pretty(&s)?
            } else {
                crate::ax::format(&s).trim_end().to_string()
            }
        }
        Command::Tap { target, hold_ms } => {
            let (x, y, what) = t.point(target)?;
            if *hold_ms > 400 {
                t.ad(&format!("longpress {x:.0} {y:.0} {hold_ms}"))?;
            } else {
                t.ad(&format!("press {x:.0} {y:.0}"))?;
            }
            format!("tapped {what}")
        }
        Command::Type { text, into, .. } => {
            if into.is_some() {
                bail!(
                    "--into is for x86Sim phones; on a Mac's Simulator, tap the field, then type"
                );
            }
            t.ad(&format!("type {}", q(&text.replace("\\n", "\n"))))?;
            format!("typed {} characters", text.chars().count())
        }
        Command::Swipe { x1, y1, x2, y2, ms } => {
            t.ad(&format!("swipe {x1:.0} {y1:.0} {x2:.0} {y2:.0} {ms}"))?;
            "swiped".into()
        }
        Command::Scroll { direction, .. } => {
            t.ad(&format!("scroll {direction}"))?;
            format!("scrolled {direction}")
        }
        Command::Press { button, .. } => match button.as_str() {
            "home" => {
                t.ad("home")?;
                "pressed home".into()
            }
            "lock" => {
                t.ad("lock")?;
                "pressed lock".into()
            }
            b => bail!("{b} is not a button a Mac simulator presses here (home, lock)"),
        },
        Command::Install { path } => {
            let remote = push_path(&t, path)?;
            let app = if remote.ends_with(".ipa") || remote.ends_with(".zip") {
                format!(
                    "d=$(mktemp -d) && ditto -x -k \"{remote}\" \"$d\" && a=$(find \"$d\" -maxdepth 3 -name '*.app' -print -quit) && xcrun simctl install {u} \"$a\""
                )
            } else {
                format!("xcrun simctl install {u} \"{remote}\"")
            };
            guest::run_ok(&t.cfg, &app, b"")?;
            format!("installed {}", path.display())
        }
        Command::Uninstall { bundle_id } => {
            t.simctl(&format!("uninstall {u} {}", q(bundle_id)))?;
            format!("uninstalled {bundle_id}")
        }
        Command::Launch {
            bundle_id, args, ..
        } => {
            let a: Vec<String> = args.iter().map(|x| q(x)).collect();
            t.simctl(&format!(
                "launch --terminate-running-process {u} {} {}",
                q(bundle_id),
                a.join(" ")
            ))?
            .trim()
            .to_string()
        }
        Command::Terminate { bundle_id } => {
            t.simctl(&format!("terminate {u} {}", q(bundle_id)))?;
            format!("terminated {bundle_id}")
        }
        Command::Open { url } => {
            t.simctl(&format!("openurl {u} {}", q(url)))?;
            format!("opened {url}")
        }
        Command::Apps { .. } => t.simctl(&format!(
            "listapps {u} | plutil -convert json -o - - 2>/dev/null || xcrun simctl listapps {u}"
        ))?,
        Command::Appearance { mode } => {
            t.simctl(&format!("ui {u} appearance {}", q(mode)))?;
            format!("appearance {mode}")
        }
        Command::Erase => {
            let _ = t.simctl(&format!("shutdown {u}"));
            t.simctl(&format!("erase {u}"))?;
            format!("erased {}", t.name)
        }
        Command::Clipboard { text: None } => t.simctl(&format!("pbpaste {u}"))?,
        Command::Clipboard { text: Some(s) } => {
            guest::run_ok(&t.cfg, &format!("xcrun simctl pbcopy {u}"), s.as_bytes())?;
            "clipboard set".into()
        }
        Command::Location { action } => match action {
            crate::LocationAction::Set { coords } => {
                let (lat, lon) = crate::cmd::parse_lat_lon(coords)?;
                t.simctl(&format!("location {u} set {lat},{lon}"))?;
                format!("location {lat},{lon}")
            }
            crate::LocationAction::Clear => {
                t.simctl(&format!("location {u} clear"))?;
                "location cleared".into()
            }
        },
        Command::Privacy {
            action,
            service,
            bundle_id,
        } => {
            let b = bundle_id.as_deref().map(q).unwrap_or_default();
            t.simctl(&format!("privacy {u} {} {} {b}", q(action), q(service)))?;
            format!("{action} {service}")
        }
        Command::StatusBar {
            time,
            battery,
            clear,
            ..
        } => {
            if *clear {
                t.simctl(&format!("status_bar {u} clear"))?;
            } else {
                let mut a = String::new();
                if let Some(tm) = time {
                    a.push_str(&format!(" --time {}", q(tm)));
                }
                if let Some(b) = battery {
                    a.push_str(&format!(" --batteryLevel {b}"));
                }
                t.simctl(&format!("status_bar {u} override{a}"))?;
            }
            "status bar set".into()
        }
        Command::Push { args } => {
            let (bundle, payload) = match args.as_slice() {
                [p] => (None, p),
                [b, p] => (Some(b.as_str()), p),
                _ => bail!("push [BUNDLE_ID] PAYLOAD.json"),
            };
            let bytes = if payload == "-" {
                let mut v = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut v)?;
                v
            } else {
                std::fs::read(payload)?
            };
            guest::run_ok(
                &t.cfg,
                &format!(
                    "xcrun simctl push {u} {} -",
                    bundle.map(q).unwrap_or_default()
                ),
                &bytes,
            )?;
            "pushed".into()
        }
        Command::Addmedia { paths } => {
            for p in paths {
                let r = push_path(&t, p)?;
                guest::run_ok(&t.cfg, &format!("xcrun simctl addmedia {u} \"{r}\""), b"")?;
            }
            format!("added {} file(s)", paths.len())
        }
        Command::Record { out, secs, .. } => {
            let script = format!(
                "f=$(mktemp -t agent-sim).mp4; xcrun simctl io {u} recordVideo --codec=h264 --force \"$f\" >/dev/null 2>&1 & p=$!; sleep {secs}; kill -INT $p; wait $p; cat \"$f\"; rm -f \"$f\""
            );
            let o = guest::run(&t.cfg, &script, b"")?;
            if o.stdout.len() < 100 {
                bail!("the recording came back empty");
            }
            std::fs::write(out, &o.stdout)?;
            out.display().to_string()
        }
        Command::Test {
            xctestrun: Some(x),
            only_testing,
            skip_testing,
            ..
        } => {
            // the .xctestrun and its products next to it
            let dir = Path::new(x).parent().unwrap_or(Path::new("."));
            let remote_dir = push_path(&t, dir)?;
            let name = Path::new(x)
                .file_name()
                .context("an .xctestrun")?
                .to_string_lossy()
                .to_string();
            let mut a = String::new();
            for o in only_testing {
                a.push_str(&format!(" -only-testing:{}", q(o)));
            }
            for s in skip_testing {
                a.push_str(&format!(" -skip-testing:{}", q(s)));
            }
            // the run's last lines, and xcodebuild's own exit status (pipefail): a failed test, or an xcodebuild
            // that cannot run, fails `agent-sim test`
            let out = guest::run(
                &t.cfg,
                &format!(
                    "xcodebuild test-without-building -xctestrun \"{remote_dir}/{name}\" -destination id={u}{a} 2>&1 | tail -40"
                ),
                b"",
            )?;
            let text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
            if !out.status.success() {
                bail!(
                    "{text}\nxcodebuild test-without-building failed (exit {})",
                    out.status.code().unwrap_or(-1)
                );
            }
            text
        }
        _ => bail!(
            "this command does not run on a Mac simulator yet; ones that do: up, down, status, screenshot, snapshot, tap, \
             type, swipe, scroll, press, install, uninstall, launch, terminate, open, apps, appearance, erase, clipboard, \
             location, privacy, status-bar, push, addmedia, record, test --xctestrun"
        ),
    })
}

/// `agent-sim mac sims pool [N] | list | down`.
pub fn pool(cfg: &Config, action: &str, count: Option<u32>) -> Result<String> {
    require_xcode(cfg)?;
    match action {
        "list" => guest::run_ok(cfg, "xcrun simctl list devices available", b""),
        "down" => guest::run_ok(
            cfg,
            "xcrun simctl shutdown all && echo 'every simulator is shut down'",
            b"",
        ),
        _ => {
            let n = count.unwrap_or(2).clamp(1, 8);
            guest::run_ok(cfg, &pool_script(n), b"")
        }
    }
}

/// Creates (if missing) and boots `n` pool simulators on the newest iOS runtime and iPhone Pro, and installs
/// agent-device for the accessibility tree and touches when npm is there.
fn pool_script(n: u32) -> String {
    format!(
        r#"set -e
rt=$(xcrun simctl list runtimes available | sed -n 's/^iOS .* - \(com\.apple\.CoreSimulator\.SimRuntime\.iOS-[0-9-]*\)$/\1/p' | tail -1)
[ -n "$rt" ] || {{ echo "no iOS runtime: xcodebuild -downloadPlatform iOS"; exit 1; }}
dt=$(xcrun simctl list devicetypes | sed -n 's/^iPhone [0-9]* Pro (\(com\.apple\.CoreSimulator\.SimDeviceType\.[^)]*\))$/\1/p' | tail -1)
[ -n "$dt" ] || dt=$(xcrun simctl list devicetypes | sed -n 's/^iPhone.*(\(com\.apple\.CoreSimulator\.SimDeviceType\.[^)]*\))$/\1/p' | tail -1)
for i in $(seq 1 {n}); do
  name="{POOL_PREFIX}$i"
  udid=$(xcrun simctl list devices available | sed -n "s/^ *$name (\([0-9A-F-]*\)).*/\1/p" | awk 'NR == 1')
  [ -n "$udid" ] || udid=$(xcrun simctl create "$name" "$dt" "$rt")
  xcrun simctl boot "$udid" 2>/dev/null || true
  echo "$name $udid (agent-sim -d 'mac:$name' ...)"
done
xcrun simctl bootstatus "$udid" -b >/dev/null 2>&1 || true
if command -v npm >/dev/null && ! command -v agent-device >/dev/null; then
  npm install -g --prefix "$HOME/.npm-global" agent-device >/dev/null 2>&1 && echo "agent-device installed" || echo "agent-device: npm install failed"
fi
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_device_names_parse() {
        assert_eq!(
            parse("mac:m1/agent-sim 1"),
            Some(("m1".into(), "agent-sim 1".into()))
        );
        assert_eq!(parse("p"), None);
        let (_, s) = parse("mac:ABC-123").unwrap();
        assert_eq!(s, "ABC-123");
    }
}
