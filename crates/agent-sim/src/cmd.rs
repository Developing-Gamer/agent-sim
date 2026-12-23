//! The commands an agent uses: boot, look, touch, type, apps.

use crate::ax;
use crate::device::Device;
use crate::hook::Answers;
use crate::input::{BUTTONS, Hid};
use crate::job;
use crate::last::{self, Action, Kind};
use crate::mp4::Mp4;
use crate::phone::{self, Screen};
use crate::refs;
use crate::ring::{KeepDrawing, Ring};
use crate::wide::wide;
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn up(name: &str) -> Result<()> {
    phone::script("phone.sh", &["start", name], &[])?;
    phone::script("phone.sh", &["wait", name], &[])
}

pub fn down(name: &str) -> Result<()> {
    phone::script("phone.sh", &["stop", name], &[])
}

/// What `status` says of a phone nobody uses (`agent-sim watch`).
const PAUSED: &str = "running (paused while nobody uses it; the next command wakes it)";

/// And of one that is booting: parts of it are missing or silent, as when it broke, until its home screen is up.
const STARTING: &str =
    "starting (ready within half a minute or so; `agent-sim up` would start it over)";

pub fn status() -> Result<()> {
    let var = crate::device::data_dir()?.join("var");
    let mut found = false;
    for e in std::fs::read_dir(&var)
        .with_context(|| format!("reading {}", var.display()))?
        .flatten()
    {
        let n = e.file_name().to_string_lossy().into_owned();
        let Some(name) = n.strip_prefix("device-a64-") else {
            continue;
        };
        // looked at only: a paused phone stays paused
        let Ok(dev) = Device::peek(name) else {
            continue;
        };
        found = true;
        let model = phone::sim_env(&dev)
            .ok()
            .and_then(|m| m.get("SIMULATOR_MODEL_IDENTIFIER").cloned())
            .unwrap_or_default();
        let state = match phone::health(&dev) {
            // a phone kept by `agent-sim snapshot-phone save`, never booted itself
            phone::Health::Stopped if name.starts_with("snap-") => "saved (snapshot-phone)",
            // it would not answer: its processes are stopped
            phone::Health::Running if dev.paused() => PAUSED,
            phone::Health::Running => match phone::springboard_answers(&dev) {
                // (paused while it was asked)
                Some(false) if dev.paused() => PAUSED,
                Some(false) | None if phone::starting(&dev) => STARTING,
                Some(false) => "hung (SpringBoard does not answer; `agent-sim up` restarts it)",
                _ if dev.healing_marker().exists() => {
                    "recovering (its touch input stopped; the watchdog is bringing it back)"
                }
                _ if phone::touch_answers(&dev) => "running",
                _ if phone::starting(&dev) => STARTING,
                _ => "touch input down (backboardd stopped; `agent-sim up` restarts it)",
            },
            phone::Health::Stopped => "stopped",
            phone::Health::Starting | phone::Health::Crashed if dev.healing_marker().exists() => {
                "recovering (Darling's server exited; the watchdog is restarting the phone)"
            }
            phone::Health::Starting => STARTING,
            phone::Health::Crashed => {
                "crashed (Darling's server exited; `agent-sim up` restarts it)"
            }
        };
        println!("{name}\t{state}\t{model}");
    }
    if !found {
        println!("no phones yet: run scripts/setup-vm.sh");
    }
    Ok(())
}

/// Valid device orientations (as simhid names them).
pub const ORIENTATIONS: &[&str] = &[
    "portrait",
    "portraitUpsideDown",
    "landscapeLeft",
    "landscapeRight",
    "faceUp",
    "faceDown",
];

/// How the phone is turned (x86Sim's names): portrait, landscapeLeft, landscapeRight, portraitUpsideDown.
pub(crate) fn current_orientation(dev: &Device) -> String {
    phone::orientation(dev, "orientation").unwrap_or_else(|_| "portrait".into())
}

/// Gives simhid an orientation command; a phone that is not running is named as the reason it failed.
fn orientation_command(dev: &Device, command: &str) -> Result<String> {
    phone::orientation(dev, command).map_err(|e| {
        if phone::is_running(dev) {
            e
        } else {
            phone::not_running(dev)
        }
    })
}

/// Gets or sets the phone's orientation (`portrait`, `portraitUpsideDown`, `landscapeLeft`,
/// `landscapeRight`, `faceUp`, `faceDown`).
pub fn set_orientation(dev: &Device, name: Option<&str>) -> Result<String> {
    let out = match name {
        Some(n) => {
            if !ORIENTATIONS.contains(&n) {
                bail!(
                    "unknown orientation {n:?} (expected one of: {})",
                    ORIENTATIONS.join(", ")
                );
            }
            let action = last::begin(dev);
            let out = orientation_command(dev, &format!("orientation {n}"))?;
            action.done(Kind::Touch);
            out
        }
        None => orientation_command(dev, "orientation")?,
    };
    // a phone nobody has turned yet reports `unknown`; it is upright, as `screenshot` treats it
    Ok(match out.as_str() {
        "unknown" | "" => "portrait".to_string(),
        _ => out,
    })
}

/// Turns the phone 90 degrees left (counterclockwise) or right (clockwise) and returns the new orientation.
pub fn rotate_device(dev: &Device, direction: &str) -> Result<String> {
    if !matches!(direction, "left" | "right") {
        bail!("rotate direction must be left or right (got {direction:?})");
    }
    let action = last::begin(dev);
    let now = orientation_command(dev, &format!("rotate {direction}"))?;
    action.done(Kind::Touch);
    Ok(format!("rotated {direction} ({now})"))
}

/// Maps upright screen points `(x, y)` into physical panel normalized `(0..1, 0..1)` coordinates
/// matching `rotate()` and `x86sim`'s `unrotate()`.
fn upright_to_panel(scr: Screen, x: f64, y: f64, orientation: &str) -> (f64, f64) {
    match orientation {
        "landscapeLeft" => {
            let (u, v) = (x / scr.height, y / scr.width);
            (1.0 - v, u)
        }
        "landscapeRight" => {
            let (u, v) = (x / scr.height, y / scr.width);
            (v, 1.0 - u)
        }
        "portraitUpsideDown" => {
            let (u, v) = (x / scr.width, y / scr.height);
            (1.0 - u, 1.0 - v)
        }
        _ => scr.unit(x, y),
    }
}

pub(crate) fn upright_bounds(scr: Screen, orientation: &str) -> (f64, f64) {
    match orientation {
        "landscapeLeft" | "landscapeRight" => (scr.height, scr.width),
        _ => (scr.width, scr.height),
    }
}

/// Refuses a point outside the screen, such as one in a screenshot's pixels: the edge nearest to it would be touched.
fn on_screen((x, y): (f64, f64), (w, h): (f64, f64)) -> Result<()> {
    if !(0.0..=w).contains(&x) || !(0.0..=h).contains(&y) {
        bail!("({x:.0},{y:.0}) is outside the screen, which is {w:.0}x{h:.0} points");
    }
    Ok(())
}

/// The screen as a PNG, upright as the user sees it: turned with the phone, as Apple's Simulator turns its window.
pub fn screenshot_png(dev: &Device) -> Result<Vec<u8>> {
    Ok(screenshot_image(dev, Shot::default())?.bytes)
}

/// How to take a screenshot: full size as PNG by default.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shot {
    /// JPEG of this quality (1-100) instead of PNG.
    pub jpeg: Option<u8>,
    /// Image pixels per screen point (1: the image's coordinates are the points `tap` takes). At most the
    /// framebuffer's own scale; None keeps it.
    pub scale: Option<f64>,
    /// Only this rectangle, as x, y, width, height in screen points.
    pub region: Option<[f64; 4]>,
}

pub struct Image {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: usize,
    pub height: usize,
}

/// The screen, upright, as `shot` asks.
pub fn screenshot_image(dev: &Device, shot: Shot) -> Result<Image> {
    last::settle(dev);
    let mut ring = Ring::new(&dev.ring_path()?);
    dev.catch_up();
    let frame = ring
        .latest()
        .context("no frame yet: is the phone running?")?;
    let orientation = current_orientation(dev);
    let (mut bgra, mut w, mut h) = rotate(frame.bgra, frame.width, frame.height, &orientation);
    if shot.scale.is_some() || shot.region.is_some() {
        // the framebuffer's pixels per point (2 on agent-sim's phones, which draw at 2x)
        let (bw, _) = upright_bounds(Screen::of(dev)?, &orientation);
        let fs = w as f64 / bw;
        if let Some([x, y, rw, rh]) = shot.region {
            let x0 = ((x * fs).round().max(0.0) as usize).min(w);
            let y0 = ((y * fs).round().max(0.0) as usize).min(h);
            let x1 = (((x + rw) * fs).round().max(0.0) as usize).min(w);
            let y1 = (((y + rh) * fs).round().max(0.0) as usize).min(h);
            if x1 <= x0 || y1 <= y0 {
                bail!("the region {x},{y} {rw}x{rh} is outside the screen");
            }
            bgra = crop(&bgra, w, x0, y0, x1, y1);
            (w, h) = (x1 - x0, y1 - y0);
        }
        if let Some(s) = shot.scale {
            let k = (s / fs).clamp(0.05, 1.0);
            let (ow, oh) = (
                ((w as f64 * k).round() as usize).max(1),
                ((h as f64 * k).round() as usize).max(1),
            );
            if (ow, oh) != (w, h) {
                bgra = shrink(&bgra, w, h, ow, oh);
                (w, h) = (ow, oh);
            }
        }
    }
    let (bytes, mime) = match shot.jpeg {
        Some(q) => (crate::jpeg::encode(&bgra, w, h, q), "image/jpeg"),
        None => {
            let mut rgb = Vec::with_capacity(w * h * 3);
            for [b, g, r, _] in bgra.as_chunks().0 {
                rgb.extend_from_slice(&[*r, *g, *b]);
            }
            let mut png_bytes = Vec::new();
            let mut enc = png::Encoder::new(&mut png_bytes, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.write_header()?.write_image_data(&rgb)?;
            (png_bytes, "image/png")
        }
    };
    Ok(Image {
        bytes,
        mime,
        width: w,
        height: h,
    })
}

/// The rows y0..y1 and columns x0..x1 of a BGRA image `w` pixels wide.
fn crop(src: &[u8], w: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
    for y in y0..y1 {
        out.extend_from_slice(&src[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    out
}

/// A BGRA image made smaller by averaging the source pixels each output pixel covers (text stays legible, where
/// picking one pixel in N would break thin strokes).
fn shrink(src: &[u8], w: usize, h: usize, ow: usize, oh: usize) -> Vec<u8> {
    if (w, h) == (2 * ow, 2 * oh) {
        return halve_wide(src, w);
    }
    let mut out = Vec::with_capacity(ow * oh * 4);
    for oy in 0..oh {
        let (y0, y1) = (oy * h / oh, ((oy + 1) * h / oh).max(oy * h / oh + 1));
        for ox in 0..ow {
            let (x0, x1) = (ox * w / ow, ((ox + 1) * w / ow).max(ox * w / ow + 1));
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = (y * w + x) * 4;
                    for c in 0..4 {
                        sum[c] += src[p + c] as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    out
}

/// `shrink` to half the width and height, which is a 2x screen at one pixel per point: what agents ask for, so worth
/// a loop the compiler can turn into vector instructions.
#[inline(always)]
fn halve(src: &[u8], w: usize) -> Vec<u8> {
    let mut out = vec![0; src.len() / 4];
    let rows = src.chunks_exact(2 * w * 4);
    for (out, rows) in out.chunks_exact_mut(w / 2 * 4).zip(rows) {
        let (top, bottom) = rows.split_at(w * 4);
        let pairs = (top.as_chunks::<8>().0.iter()).zip(bottom.as_chunks::<8>().0);
        for (px, (t, b)) in out.as_chunks_mut::<4>().0.iter_mut().zip(pairs) {
            let at = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
            let four = [at(t), at(&t[4..]), at(b), at(&b[4..])];
            // two channels at a time, each with room for the sum of four; the 2 rounds the average
            let two = |shift: u32| {
                let sum = (four.iter()).fold(0x0002_0002, |s, p| s + (p >> shift & 0x00ff_00ff));
                sum >> 2 & 0x00ff_00ff
            };
            *px = (two(0) | two(8) << 8).to_le_bytes();
        }
    }
    out
}

wide! {
    fn halve_wide = halve(src: &[u8], w: usize) -> Vec<u8>
}

/// Turns a BGRA image so a landscape or upside-down screen reads upright.
fn rotate(src: Vec<u8>, w: usize, h: usize, orientation: &str) -> (Vec<u8>, usize, usize) {
    let px = |x: usize, y: usize| &src[(y * w + x) * 4..(y * w + x) * 4 + 4];
    match orientation {
        // the content's top is at the framebuffer's right edge: turn it a quarter to the left
        "landscapeLeft" => {
            let mut out = Vec::with_capacity(src.len());
            for y in 0..w {
                for x in 0..h {
                    out.extend_from_slice(px(w - 1 - y, x));
                }
            }
            (out, h, w)
        }
        "landscapeRight" => {
            let mut out = Vec::with_capacity(src.len());
            for y in 0..w {
                for x in 0..h {
                    out.extend_from_slice(px(y, h - 1 - x));
                }
            }
            (out, h, w)
        }
        "portraitUpsideDown" => {
            let mut out = Vec::with_capacity(src.len());
            for y in 0..h {
                for x in 0..w {
                    out.extend_from_slice(px(w - 1 - x, h - 1 - y));
                }
            }
            (out, w, h)
        }
        _ => (src, w, h),
    }
}

pub fn screenshot(
    dev: &Device,
    out: Option<PathBuf>,
    scale: Option<f64>,
    region: Option<[f64; 4]>,
    quality: u8,
) -> Result<String> {
    let out = out.unwrap_or_else(|| PathBuf::from("screenshot.png"));
    let jpeg = out
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
        .then_some(quality.clamp(1, 100));
    let img = screenshot_image(
        dev,
        Shot {
            jpeg,
            scale,
            region,
        },
    )?;
    std::fs::write(&out, img.bytes).with_context(|| format!("writing {}", out.display()))?;
    Ok(format!("{} ({}x{})", out.display(), img.width, img.height))
}

/// `X,Y,W,H` in screen points.
pub fn parse_region(s: &str) -> Result<[f64; 4]> {
    let v: Vec<f64> = s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f64>())
        .collect::<Result<_, _>>()
        .with_context(|| format!("a region is X,Y,W,H in screen points (got {s:?})"))?;
    match v[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Ok([x, y, w, h]),
        _ => bail!("a region is X,Y,W,H in screen points, with W and H above 0 (got {s:?})"),
    }
}

/// Waits until the screen stops changing, up to `timeout`.
pub fn wait_still(dev: &Device, timeout: Duration) -> Result<String> {
    let mut ring = Ring::new(&dev.ring_path()?);
    let before = ring.mark();
    let s = ring.settle(
        before.as_deref(),
        crate::ring::Settle {
            quiet: Duration::from_millis(400),
            cap: timeout,
            ..crate::ring::Settle::ACTION
        },
    );
    if !s.seen {
        bail!("the phone is not drawing (no frames to read): is it running?");
    }
    Ok(if s.quiet {
        match s.first_move {
            Some(m) => format!(
                "the screen is still (it moved after {:.1} s, and stopped by {:.1} s)",
                m.as_secs_f64(),
                s.waited.as_secs_f64()
            ),
            None => format!(
                "the screen is still (after {:.1} s)",
                s.waited.as_secs_f64()
            ),
        }
    } else {
        bail!(
            "the screen was still changing after {:.0} s (an animation or a video?)",
            timeout.as_secs_f64()
        )
    })
}

/// The screen, once what the last command set off is over.
pub fn settled(dev: &Device, how: ax::Options) -> Result<ax::Snapshot> {
    last::settle_reading(dev, || ax::snapshot_with_options(dev, how)).1
}

/// What `agent-sim snapshot` prints. With `diff`, references stay with their elements and only what changed since the
/// last one it printed is told; without it they begin at e1, whatever was on the screen before.
pub fn snapshot(dev: &Device, json: bool, no_occlusion: bool, diff: bool) -> Result<String> {
    let s = settled(
        dev,
        ax::Options {
            no_occlusion,
            renumber: !diff,
        },
    )?;
    let out = if json {
        serde_json::to_string_pretty(&s)?
    } else if diff {
        refs::since(&s, ax::last_shown(dev).as_ref())
    } else {
        ax::format(&s).trim_end().to_string()
    };
    ax::set_shown(dev, s)?;
    Ok(out)
}

/// Effective UI orientation for mapping input coordinates: matches the physical orientation when the
/// foreground app rotates with the phone, and stays `"portrait"` for portrait-locked apps (and the
/// iPhone Home Screen) even while the device is rotated sideways.
pub(crate) fn input_orientation(dev: &Device) -> String {
    let device = current_orientation(dev);
    if matches!(device.as_str(), "portrait" | "unknown" | "") {
        return "portrait".into();
    }
    ax::snapshot(dev)
        .ok()
        .and_then(|s| s.orientation)
        .unwrap_or(device)
}

/// Where a tap target is: `@e3`, `x y` in screen points, or text an element's label, value or id contains.
/// Returns `(x, y, description, role, optional snapshot orientation)`. `typing` says that it is to get text.
fn point_role(
    dev: &Device,
    target: &[String],
    typing: bool,
) -> Result<(f64, f64, String, String, Option<String>)> {
    let point = matches!(target, [x, y] if x.parse::<f64>().is_ok() && y.parse::<f64>().is_ok());
    if !point {
        // an element is found, and then touched, where it is once the last action is over
        last::settle(dev);
    }
    match target {
        [x, y] if point => {
            let at = (x.parse()?, y.parse()?);
            let orient = input_orientation(dev);
            on_screen(at, upright_bounds(Screen::of(dev)?, &orient))?;
            let what = format!("({x},{y})");
            Ok((at.0, at.1, what, String::new(), Some(orient)))
        }
        [r] if r.starts_with('@') => {
            uncovered(dev, typing, || ax::resolve_with_orientation(dev, r))
        }
        [] => bail!("tap what? an element (@e3), a point (x y) or text"),
        words => {
            let text = words.join(" ");
            let find = || look_for(dev, &text, |s, _| ax::find(s, &text));
            uncovered(dev, typing, find)
        }
    }
}

/// How long something that lies over an element is given to go away.
const COVERED: Duration = Duration::from_millis(2500);

/// How long a list that takes no touches yet is given to do so. It is touched all the same after that: it may be one that
/// never does, on a button.
const ASLEEP: Duration = Duration::from_millis(1500);

/// Where a touch gets to the element that `find` looks for, as point_role answers. A page goes on behind the bars of its
/// app and behind the keyboard, and what lies there is on the screen like the rest of it, but a touch there is the bar's
/// or the keyboard's. So the element is touched where it is free or scrolled out from there. The bar of the page before
/// goes by itself: it stays for up to a second after the next page has come.
fn uncovered(
    dev: &Device,
    typing: bool,
    find: impl Fn() -> Result<(ax::Element, Option<String>)>,
) -> Result<(f64, f64, String, String, Option<String>)> {
    let mut start = None;
    loop {
        let (e, orient) = find()?;
        let start = *start.get_or_insert_with(Instant::now);
        let end = start + COVERED;
        let over = match reach(dev, &e, typing)? {
            Reach::At(x, y) => return Ok((x, y, describe(&e), e.role, orient)),
            Reach::Asleep if start.elapsed() >= ASLEEP => {
                let (x, y) = e.tap_point();
                return Ok((x, y, describe(&e), e.role, orient));
            }
            Reach::Moved if Instant::now() < end => continue,
            Reach::Moved | Reach::Asleep => "something",
            Reach::Behind(over) => over,
        };
        if Instant::now() >= end {
            let (what, (x, y)) = (describe(&e), e.tap_point());
            let not = if typing { "typed" } else { "tapped" };
            let why = format!(
                "{what} is behind {over}, which would get the touch: nothing was {not}. Scroll it out from there (or tap {x:.0} {y:.0} to touch what is over it)"
            );
            return Err(ax::NotThere(why).into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What a touch in an element's place does.
#[derive(Debug, PartialEq)]
enum Reach {
    /// Gets to it here.
    At(f64, f64),
    /// Does not, so what the element is in was scrolled: it is elsewhere by now.
    Moved,
    /// Does not yet: the list that it is in lets none through, as SwiftUI has only just brought it back.
    Asleep,
    /// Goes to this, which lies over it.
    Behind(&'static str),
}

/// Asks the app in front whether a touch gets to the element, which is the app's or a web page's in it, and where
/// (hooks/ax.c: reach). `typing`: text gets into a field that is behind the keyboard, unless it is a web page's, which is
/// tapped for that.
fn reach(dev: &Device, e: &ax::Element, typing: bool) -> Result<Reach> {
    let (x, y) = e.tap_point();
    let at = Reach::At(x, y);
    // (nothing lies over the keyboard, nor over what SpringBoard draws)
    if e.role == "key" || e.owner == "SpringBoard" {
        return Ok(at);
    }
    let answers = Answers::open(dev)?;
    // what draws over the app for another process does so in points of its own
    let Ok((Some(pid), None)) = answers.front_and_over() else {
        return Ok(at);
    };
    let its = |inner, exe: &str| inner == pid && (e.is_web() || exe == e.owner);
    let Some(&(linux, _)) = phone::process_ids(dev, its)?.first() else {
        return Ok(at);
    };
    let app = App {
        answers,
        pid,
        linux,
    };
    let (kx, ky) = ax::app_points(dev);
    let [left, top, width, height] = e.frame;
    let said = app.ask(&format!(
        "reach\n{:.1} {:.1} {:.1} {:.1} {:.1} {:.1} {} {}",
        x / kx,
        y / ky,
        left / kx,
        top / ky,
        width / kx,
        height / ky,
        u8::from(e.is_web()),
        u8::from(e.is_web() || !typing),
    ))?;
    // (an older hook answers something else, a busy app nothing)
    Ok(said
        .and_then(|s| reached(&s, (kx, ky), (x, y)))
        .unwrap_or(at))
}

/// The hook's answer: "ok 201.0 640.5", "moved", "asleep", "bar" or "keyboard". A point is in the app's points, which are
/// `k` of the screen's; the one asked about, `at`, comes back as it was.
fn reached(said: &str, k: (f64, f64), at: (f64, f64)) -> Option<Reach> {
    match said {
        "moved" => Some(Reach::Moved),
        "asleep" => Some(Reach::Asleep),
        "bar" => Some(Reach::Behind("a bar of the app")),
        "keyboard" => Some(Reach::Behind("the keyboard")),
        _ => {
            let (x, y) = said.strip_prefix("ok ")?.split_once(' ')?;
            let there = (x.parse::<f64>().ok()? * k.0, y.parse::<f64>().ok()? * k.1);
            let same = (there.0 - at.0).abs() < 0.2 && (there.1 - at.1).abs() < 0.2;
            let (x, y) = if same { at } else { there };
            Some(Reach::At(x, y))
        }
    }
}

/// The element that `find` takes from the screen, and how the screen is turned. It may still be changing (an app opening, a
/// page sliding in): it is looked at again for 3 s from the first look on, which an app that is at work on something long
/// answers when that is done. `find` is told which look is the last.
fn look_for(
    dev: &Device,
    text: &str,
    find: impl Fn(&ax::Snapshot, bool) -> Option<&ax::Element>,
) -> Result<(ax::Element, Option<String>)> {
    let mut watch = ax::Watch::new(dev)?;
    let mut s = watch.look()?;
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if let Some(e) = find(&s, left.is_zero()) {
            return Ok((e.clone(), s.orientation));
        }
        if left.is_zero() {
            return Err(nothing_matches(text));
        }
        watch.sleep(left);
        s = watch.look()?;
    }
}

fn nothing_matches(text: &str) -> anyhow::Error {
    ax::NotThere(format!("nothing on screen matches \"{text}\"")).into()
}

fn describe(e: &ax::Element) -> String {
    match &e.label {
        Some(l) => format!("@{} {} \"{l}\"", e.reference, e.role),
        None => format!("@{} {}", e.reference, e.role),
    }
}

fn hid(dev: &Device) -> Hid {
    phone::hid(dev)
}

pub fn tap(dev: &Device, target: &[String], hold_ms: u64) -> Result<String> {
    let (x, y, what, role, orient) = point_role(dev, target, false)?;
    tap_at(dev, (x, y), &role, orient, hold_ms)?;
    Ok(format!("tapped {what}"))
}

/// Taps a point; `role` and `orient` are what the snapshot said of the element there, if it is known.
pub(crate) fn tap_at(
    dev: &Device,
    (x, y): (f64, f64),
    role: &str,
    orient: Option<String>,
    hold_ms: u64,
) -> Result<()> {
    let scr = Screen::of(dev)?;
    let orient = orient.unwrap_or_else(|| input_orientation(dev));
    let (u, v) = upright_to_panel(scr, x, y, &orient);
    press_at(dev, &mut hid(dev), (u, v), hold_ms, || last::begin(dev))?.done(Kind::Touch);
    if role == "textfield" {
        last::field_tapped(dev, (x, y));
    }
    Ok(())
}

/// How long a finger rests on the screen for a tap, and at most when the app is busy: half a second is a long press.
const TAP: Duration = Duration::from_millis(80);
const LONGEST_TAP: Duration = Duration::from_millis(400);
/// How long the app was free before the finger goes up again: it has seen it then (a switch wants it for 10 ms).
const SEEN: Duration = Duration::from_millis(40);
/// How long an app that is in the middle of something is waited for before it is touched.
const BUSY: Duration = Duration::from_secs(1);

/// Taps a point of the panel, `hold_ms` long or longer; `begin` runs right before. An app that is busy (one that still
/// fills the page that just came in) takes "down" and "up" together when it is done, and a switch that was not held for
/// a moment does not turn. So the finger goes down when the app in front is free, and up once it had time for it. (Not
/// so the second tap of a double tap: it would come too late, and iOS takes one that is held for something else.)
fn press_at<T>(
    dev: &Device,
    h: &mut Hid,
    (u, v): (f64, f64),
    hold_ms: u64,
    begin: impl FnOnce() -> T,
) -> Result<T> {
    let hold = TAP.max(Duration::from_millis(hold_ms));
    let answers = Answers::open(dev)?;
    let app = answers.front().ok().flatten();
    let app = app.filter(|_| !last::just_touched(dev));
    if let Some(pid) = app {
        answers.free_for(pid, Duration::ZERO, BUSY);
    }
    let begun = begin();
    // a tap is never a system gesture, even on an element at the screen's edge (a tab bar, a bottom button)
    h.touch_edge("down", u, v, "none")?;
    std::thread::sleep(hold - SEEN);
    match app {
        Some(pid) => answers.free_for(pid, SEEN, SEEN + LONGEST_TAP.saturating_sub(hold)),
        None => std::thread::sleep(SEEN),
    }
    h.touch("up", u, v)?;
    Ok(begun)
}

fn drag_progress(t: f64, ease_out: bool) -> f64 {
    if ease_out { 1.0 - (1.0 - t).powi(3) } else { t }
}

fn drag_oriented(
    dev: &Device,
    from: (f64, f64),
    to: (f64, f64),
    ms: u64,
    hold_ms: u64,
    orient: &str,
) -> Result<()> {
    let scr = Screen::of(dev)?;
    let mut h = hid(dev);
    let steps = (ms / 16).clamp(4, 120);
    let ease_out = hold_ms > 0;
    let (a, b) = upright_to_panel(scr, from.0, from.1, orient);
    h.touch("down", a, b)?;
    for i in 1..=steps {
        let t = drag_progress(i as f64 / steps as f64, ease_out);
        let (x, y) = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        let (u, v) = upright_to_panel(scr, x, y, orient);
        std::thread::sleep(Duration::from_millis(ms / steps));
        h.touch("move", u, v)?;
    }
    let (u, v) = upright_to_panel(scr, to.0, to.1, orient);
    if hold_ms > 0 {
        // Hold stationary at the endpoint while continuing to send move samples so UIKit and Flutter
        // velocity trackers see near-zero release velocity and do not start inertial deceleration.
        let until = Instant::now() + Duration::from_millis(hold_ms);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(16));
            h.touch("move", u, v)?;
        }
    }
    h.touch("up", u, v)?;
    Ok(())
}

pub fn swipe(dev: &Device, from: (f64, f64), to: (f64, f64), ms: u64) -> Result<String> {
    let orient = input_orientation(dev);
    let action = last::begin(dev);
    drag_oriented(dev, from, to, ms, 0, &orient)?;
    action.done(Kind::Touch);
    Ok(format!(
        "swiped ({:.0},{:.0}) to ({:.0},{:.0})",
        from.0, from.1, to.0, to.1
    ))
}

fn validate_pinch(cx: f64, cy: f64, r1: f64, r2: f64, bounds: (f64, f64)) -> Result<()> {
    if ![cx, cy, r1, r2].iter().all(|v| v.is_finite()) {
        bail!("pinch coordinates and radii must be finite numbers");
    }
    if r1 < 0.0 || r2 < 0.0 {
        bail!("pinch radii must be non-negative (got r1={r1}, r2={r2})");
    }
    let (w, h) = bounds;
    let rmax = r1.max(r2);
    if cy < 0.0 || cy > h || cx - rmax < 0.0 || cx + rmax > w {
        bail!(
            "pinch endpoints ({:.0}±{:.0}, {:.0}) exceed screen bounds ({:.0}x{:.0})",
            cx,
            rmax,
            cy,
            w,
            h
        );
    }
    Ok(())
}

/// Two-finger pinch centered at `(cx, cy)` in upright screen points: finger half-spacing moves from `r1` to `r2`
/// (`r2 > r1` zooms in, `r2 < r1` zooms out).
pub fn pinch(dev: &Device, cx: f64, cy: f64, r1: f64, r2: f64, ms: u64) -> Result<String> {
    let scr = Screen::of(dev)?;
    let orient = input_orientation(dev);
    validate_pinch(cx, cy, r1, r2, upright_bounds(scr, &orient))?;
    let mut h = hid(dev);
    let steps = (ms / 16).clamp(4, 120);
    let fingers = |r: f64| {
        (
            upright_to_panel(scr, cx - r, cy, &orient),
            upright_to_panel(scr, cx + r, cy, &orient),
        )
    };
    let action = last::begin(dev);
    let (p1, p2) = fingers(r1);
    h.touch2("down", p1, p2)?;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let r = r1 + (r2 - r1) * t;
        let (p1, p2) = fingers(r);
        std::thread::sleep(Duration::from_millis(ms / steps));
        h.touch2("move", p1, p2)?;
    }
    std::thread::sleep(Duration::from_millis(50));
    let (p1, p2) = fingers(r2);
    h.touch2("up", p1, p2)?;
    action.done(Kind::Touch);
    Ok(format!(
        "pinched at ({cx:.0},{cy:.0}) radius {r1:.0} to {r2:.0}"
    ))
}

fn scroll_segment(bounds: (f64, f64), dir: &str, amount: f64) -> Result<((f64, f64), (f64, f64))> {
    let (w, h) = bounds;
    let (cx, cy) = (w / 2.0, h / 2.0);
    let frac = 0.35 * amount.clamp(0.1, 2.0);
    let (dx, dy) = (w * frac, h * frac);
    Ok(match dir {
        "down" => ((cx, cy + dy / 2.0), (cx, cy - dy / 2.0)),
        "up" => ((cx, cy - dy / 2.0), (cx, cy + dy / 2.0)),
        "left" => ((cx - dx / 2.0, cy), (cx + dx / 2.0, cy)),
        "right" => ((cx + dx / 2.0, cy), (cx - dx / 2.0, cy)),
        _ => bail!("scroll up, down, left or right"),
    })
}

/// Scrolls the content: `down` shows what is below (the finger moves up), as on a phone.
/// Slows into the endpoint and holds briefly before lifting so the next tap is not eaten by scroll deceleration.
/// Unlocks the phone (it has no passcode): Home wakes a dark screen, then a swipe up from the bottom edge opens it, as
/// on a phone. Answers once the Lock Screen is gone.
pub fn unlock(dev: &Device) -> Result<String> {
    if !ax::snapshot(dev)?.locked {
        return Ok("the phone is not locked".into());
    }
    press(dev, "home", 100)?;
    std::thread::sleep(Duration::from_millis(400));
    let scr = Screen::of(dev)?;
    let orient = input_orientation(dev);
    let (w, h) = upright_bounds(scr, &orient);
    let start = Instant::now();
    for _ in 0..3 {
        // from the bottom edge (a system gesture there), a third of the screen up, quickly as a flick
        let action = last::begin(dev);
        drag_oriented(
            dev,
            (w / 2.0, h - 1.0),
            (w / 2.0, h * 0.45),
            180,
            0,
            &orient,
        )?;
        action.done(Kind::Button);
        let until = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(150));
            if !ax::snapshot(dev)?.locked {
                return Ok(format!("unlocked ({:.1} s)", start.elapsed().as_secs_f64()));
            }
        }
    }
    bail!("the phone is still locked after three swipes up")
}

pub fn scroll(dev: &Device, dir: &str, amount: f64) -> Result<String> {
    let scr = Screen::of(dev)?;
    // a page still sliding in takes no scroll
    last::settle(dev);
    let orient = input_orientation(dev);
    let (from, to) = scroll_segment(upright_bounds(scr, &orient), dir, amount)?;
    let action = last::begin(dev);
    drag_oriented(dev, from, to, 300, 120, &orient)?;
    action.done(Kind::Touch);
    Ok(format!("scrolled {dir}"))
}

#[derive(Debug, PartialEq, Eq)]
enum TypeStep<'a> {
    Text(&'a str),
    Return,
}

/// Splits text on newlines so single-line iOS fields (which turn `\n` passed to `insertText:` into a space instead of
/// submitting) receive Return as an actual HID key press.
fn type_steps(text: &str) -> Vec<TypeStep<'_>> {
    let mut steps = Vec::new();
    for (i, part) in text.split('\n').enumerate() {
        if i > 0 {
            steps.push(TypeStep::Return);
        }
        if !part.is_empty() {
            steps.push(TypeStep::Text(part));
        }
    }
    steps
}

fn validate_key_text(text: &str) -> Result<()> {
    if let Some(bad) = text.chars().find(|&c| crate::input::key_usage(c).is_none()) {
        bail!(
            "cannot send {bad:?} (U+{:04X}) as a hardware key press: HID keys only support US ASCII; omit --keys and focus a text field to insert Unicode text",
            bad as u32
        );
    }
    Ok(())
}

fn type_keys(dev: &Device, text: &str) -> Result<()> {
    validate_key_text(text)?;
    hid(dev).text(text)
}

/// "1 character", "9 characters".
fn characters(text: &str) -> String {
    match text.chars().count() {
        1 => "1 character".into(),
        n => format!("{n} characters"),
    }
}

pub fn type_text(dev: &Device, text: &str, keys: bool) -> Result<String> {
    last::before_typing(dev);
    let action = last::begin(dev);
    let typed = type_into_focus(dev, text, keys)?;
    action.done(typing(text));
    Ok(typed)
}

/// Text stays in its field; a Return can lead to another page.
fn typing(text: &str) -> Kind {
    if text.contains('\n') {
        Kind::Typing
    } else {
        Kind::Text
    }
}

/// How long an app takes at most to be done with a Return, when it has nothing else to do.
const RETURN: Duration = Duration::from_secs(5);

/// Types into the field that has focus. The app inserts the text as the software keyboard does, which every field
/// takes (web fields lost most hardware key events), and sends `\n` as a HID Return key so single-line fields submit;
/// with no field in focus, or `keys`, it goes as key presses.
fn type_into_focus(dev: &Device, text: &str, keys: bool) -> Result<String> {
    if !keys {
        let steps = type_steps(text);
        if steps.iter().any(|s| matches!(s, TypeStep::Text(_))) {
            // text comes to the app by a shorter way than a Return before it, and waits until that is done
            let app = match text.trim_end_matches('\n').contains('\n') {
                true => App::in_front(dev)?,
                false => None,
            };
            let mut done = app.as_ref().and_then(|a| a.answers.count_keys(a.pid));
            let mut returns = 0;
            let mut sent_any = false;
            let mut fallback = false;
            for step in &steps {
                match step {
                    TypeStep::Text(part) => {
                        // (an app that does not say when it is done with one is not asked again)
                        done = done.filter(|&n| {
                            app.as_ref()
                                .is_some_and(|a| a.answers.keys_done(a.pid, n, returns, RETURN))
                        });
                        if insert_text(dev, part)? {
                            sent_any = true;
                        } else if !sent_any {
                            fallback = true;
                            break;
                        } else {
                            type_keys(dev, part)?;
                        }
                    }
                    TypeStep::Return => {
                        hid(dev).text("\n")?;
                        returns += 1;
                        sent_any = true;
                    }
                }
            }
            if !fallback {
                return Ok(format!("typed {}", characters(text)));
            }
        }
    }
    type_keys(dev, text)?;
    Ok(format!("typed {} as key presses", characters(text)))
}

/// Asks the app in front to insert `text` into its focused field; false when it has none (or does not answer).
fn insert_text(dev: &Device, text: &str) -> Result<bool> {
    Ok(ask_front_app(dev, &format!("insert\n{text}"))?.as_deref() == Some("ok"))
}

/// Types `text` into the field `target` names (`@e3`, text, or `x y`), focusing it in the app itself: no tap, no wait
/// for the focus to arrive. `replace` replaces what the field holds. A web page's field, or one the app does not
/// answer for, is tapped and typed into as before.
pub fn fill(dev: &Device, target: &[String], text: &str, replace: bool) -> Result<String> {
    if let [_] = target {
        last::before_field(dev);
    }
    let (x, y, what, role, _) = match target {
        [t] if !t.starts_with('@') => uncovered(dev, true, || field_named(dev, t))?,
        _ => point_role(dev, target, true)?,
    };
    fill_at(dev, (x, y), &what, &role, text, replace)
}

/// What an app says of the field it put `text` into ("UITextField 20.0 80.0 240.0 34.0 5", without the "ok"): its class,
/// and what of the text it left: from the first Return on, which is a key.
fn filled<'a, 't>(answer: &'a str, text: &'t str) -> (&'a str, &'t str) {
    let mut words = answer.split_whitespace();
    let class = words.next().unwrap_or("field");
    // an older hook does not say how much it took: that was all of it
    let taken = words.nth(4).and_then(|n| n.parse::<usize>().ok());
    let rest = taken.and_then(|n| text.get(n..)).unwrap_or_default();
    (class, rest)
}

/// Types into the field at a point, which `what` and `role` describe as the snapshot has it.
pub(crate) fn fill_at(
    dev: &Device,
    (x, y): (f64, f64),
    what: &str,
    role: &str,
    text: &str,
    replace: bool,
) -> Result<String> {
    // the app hit-tests in its own points (a zoomed app's differ from the screen's); the tap below uses the screen's
    let (kx, ky) = ax::app_points(dev);
    let action = last::begin(dev);
    let app = App::in_front(dev)?;
    let ask = |req: String| app.as_ref().map_or(Ok(None), |app| app.ask(&req));
    let answer = ask(format!(
        "fill\n{:.1} {:.1} {} 1\n{text}",
        x / kx,
        y / ky,
        u8::from(replace)
    ))?;
    if let Some(a) = answer.as_deref().and_then(|a| a.strip_prefix("ok ")) {
        let (class, rest) = filled(a, text);
        if !rest.is_empty() {
            type_into_focus(dev, rest, false)?;
        }
        action.done(typing(text));
        return Ok(format!("typed {} into {what} ({class})", characters(text)));
    }
    // a web page's field, or a field the app does not answer for (SpringBoard's, an app that is busy): tap it, then
    // type; anything else is not a field
    let web = answer.as_deref() == Some("web");
    if !web && role != "textfield" {
        bail!(
            "{what} is not a text field ({}); give the field itself",
            answer.as_deref().unwrap_or("the app did not answer")
        );
    }
    let (u, v) = upright_to_panel(Screen::of(dev)?, x, y, &input_orientation(dev));
    let mut h = hid(dev);
    let mut tap = || {
        press_at(dev, &mut h, (u, v), 0, || ())?;
        // focus reaches a web field a moment after the tap; typing before it lands elsewhere
        last::field_tapped(dev, (x, y));
        last::focus(dev).context(
            "the text field that was tapped did not get the cursor, another one still has it: nothing was typed",
        )
    };
    let mut page = tap()?;
    if web && role == "textfield" && page.nowhere {
        // a page that still slides in takes no taps
        page = tap()?;
        if page.nowhere {
            bail!("the text field that was tapped did not get the cursor: nothing was typed");
        }
    }
    if web {
        // the text up to its first Return, in place of what the field holds or after it, in one go
        let (first, rest) = text.split_at(text.find('\n').unwrap_or(text.len()));
        let (replace, key) = (u8::from(replace), u8::from(!rest.is_empty()));
        let said = ask(format!("web {replace} {key}\n{first}"))?
            .context("the app is busy and did not take the text: nothing was typed")?;
        if said == "ok" {
            if !rest.is_empty() {
                type_into_focus(dev, rest, false)?;
            }
            action.done(typing(text));
            return Ok(match text {
                "" => format!("tapped {what}, emptied it"),
                _ => format!("tapped {what}, typed {}", characters(text)),
            });
        }
        // an older hook, or the page has gone
    }
    page.rests();
    if replace {
        // select what the field holds (⌘A), so the text replaces it
        page.press(|| {
            h.key(crate::input::KEY_COMMAND, true)?;
            h.press(4, Duration::from_millis(40))?;
            h.key(crate::input::KEY_COMMAND, false)
        })?;
    }
    let typed = match last_alone(text) {
        // nothing in place of what is selected
        (_, "") if replace => {
            if !insert_text(dev, "")? {
                type_keys(dev, "\u{8}")?;
            }
            "emptied it".into()
        }
        // An empty field of a web page (one that shows a placeholder is empty, too) has nothing for ⌘A to select. The
        // text that comes next then opens the edit menu, over what is next to the field, and more text closes it
        // again: the last character goes in by itself.
        (start, last) if replace && !start.is_empty() => {
            let said = type_into_focus(dev, start, false)?;
            type_into_focus(dev, last, false)?;
            said.replace(&characters(start), &characters(text))
        }
        _ => type_into_focus(dev, text, false)?,
    };
    action.done(typing(text));
    Ok(format!("tapped {what}, {typed}"))
}

/// `text` in two: what is in front of its last character, and that one, with the Returns after it (they are key
/// presses, not text).
fn last_alone(text: &str) -> (&str, &str) {
    let last = text.trim_end_matches('\n').char_indices().last();
    text.split_at(last.map_or(0, |(at, _)| at))
}

/// The text field `text` names, as look_for answers. What else it names while the screen still changes (the heading of
/// the page before) is not what is meant. Any element it names when no field comes: a container the app fills from,
/// a web field read without its role.
fn field_named(dev: &Device, text: &str) -> Result<(ax::Element, Option<String>)> {
    look_for(dev, text, |s, last| {
        let any = || last.then(|| ax::find(s, text)).flatten();
        ax::find_field(s, text).or_else(any)
    })
}

/// Sends `req` to the hook in the app in front and returns its answer; None when no app is in front (the home screen,
/// the lock screen) or it does not take the request (`App::ask`).
fn ask_front_app(dev: &Device, req: &str) -> Result<Option<String>> {
    App::in_front(dev)?.map_or(Ok(None), |app| app.ask(req))
}

/// An app that was in front.
struct App {
    answers: Answers,
    /// its number in the phone, and to Linux
    pid: u32,
    linux: u32,
}

impl App {
    fn in_front(dev: &Device) -> Result<Option<Self>> {
        springboard(dev, "front")?;
        let answers = Answers::open(dev)?;
        let Some(pid) = answers.front()? else {
            return Ok(None);
        };
        let linux = phone::processes(dev, |inner, _| inner == pid)?
            .first()
            .copied();
        Ok(linux.map(|linux| Self {
            answers,
            pid,
            linux,
        }))
    }

    /// Sends `req` to its hook and returns the answer; None when it does not take the request within 10 s. (An app that
    /// brings up its first keyboard takes nothing for seconds.) One it took is waited for: what is typed after giving up
    /// on it would be typed twice.
    fn ask(&self, req: &str) -> Result<Option<String>> {
        let (dir, pid, linux) = (self.answers.dir(), self.pid, self.linux);
        let (cmd, answer) = (format!("cmd-{pid}.txt"), format!("answer-{pid}.txt"));
        let _ = std::fs::remove_file(dir.join(&answer));
        std::fs::write(dir.join(&cmd), req)?;
        if phone::ask_hook(dir, linux, pid).is_err() {
            return Ok(None);
        }
        let times = (Duration::from_secs(10), Duration::from_secs(20));
        let alive = || Path::new(&format!("/proc/{linux}")).exists();
        self.answers.reply(&cmd, &answer, times, alive)
    }
}

pub fn press(dev: &Device, button: &str, ms: u64) -> Result<String> {
    if button == "unlock" {
        return unlock(dev);
    }
    if !BUTTONS.contains(&button) {
        bail!("no button {button:?}: {}, or unlock", BUTTONS.join(", "));
    }
    let action = last::begin(dev);
    let mut h = hid(dev);
    h.button(button, true)?;
    std::thread::sleep(Duration::from_millis(ms.clamp(20, 30_000)));
    h.button(button, false)?;
    action.done(Kind::Button);
    Ok(if ms >= 500 {
        format!("held {button} for {ms} ms")
    } else {
        format!("pressed {button}")
    })
}

/// A tap target as words: `x y` as two numbers, anything else as one piece of text or a reference.
pub fn target_words(t: &str) -> Vec<String> {
    let w: Vec<String> = t.split_whitespace().map(str::to_string).collect();
    if w.len() == 2 && w.iter().all(|p| p.parse::<f64>().is_ok()) {
        w
    } else {
        vec![t.trim().to_string()]
    }
}

pub enum KeyAction {
    Press(u64),
    Down,
    Up,
}

/// The HID usage (keyboard page) of a key name or a character.
pub fn key_usage_named(name: &str) -> Option<u8> {
    Some(match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0x28,
        "escape" | "esc" => 0x29,
        "backspace" | "delete" => 0x2a,
        "tab" => 0x2b,
        "space" => 0x2c,
        "right" => 0x4f,
        "left" => 0x50,
        "down" => 0x51,
        "up" => 0x52,
        "control" | "ctrl" => 224,
        "shift" => 225,
        "option" | "alt" => 226,
        "command" | "cmd" => 227,
        _ => {
            let mut c = name.chars();
            let (Some(ch), None) = (c.next(), c.next()) else {
                return None;
            };
            return crate::input::key_usage(ch.to_ascii_lowercase()).map(|(u, _)| u);
        }
    })
}

/// Presses, holds or releases one hardware keyboard key.
pub fn key(dev: &Device, name: &str, action: KeyAction) -> Result<String> {
    let usage = key_usage_named(name).with_context(|| {
        format!("no key {name:?}: a character, or return, escape, backspace, tab, space, up, down, left, right, shift, control, option, command")
    })?;
    if !matches!(action, KeyAction::Up) {
        last::before_typing(dev);
    }
    let mut h = hid(dev);
    let mark = last::begin(dev);
    let done = match action {
        KeyAction::Down => {
            h.key(usage, true)?;
            format!("{name} down")
        }
        KeyAction::Up => {
            h.key(usage, false)?;
            format!("{name} up")
        }
        KeyAction::Press(ms) => {
            h.press(usage, Duration::from_millis(ms.clamp(20, 30_000)))?;
            format!("pressed {name}")
        }
    };
    mark.done(Kind::Typing);
    Ok(done)
}

/// The request that starts `bundle` with `app_args` and with `env` (KEY=VALUE each) in its environment.
fn launch_request(
    dev: &Device,
    bundle: &str,
    logs: bool,
    env: &[String],
    app_args: &[String],
) -> Result<serde_json::Value> {
    let mut vars = serde_json::Map::new();
    // as simctl: SIMCTL_CHILD_X=v in the caller's environment is X=v in the app's
    for (k, v) in std::env::vars() {
        if let Some(k) = k.strip_prefix("SIMCTL_CHILD_") {
            vars.insert(k.into(), v.into());
        }
    }
    for entry in env {
        let Some((key, value)) = entry.split_once('=') else {
            bail!("--env expects KEY=VALUE, got {entry:?}");
        };
        if key.is_empty() {
            bail!("--env expects a non-empty key, got {entry:?}");
        }
        vars.insert(key.into(), value.into());
    }
    if logs {
        // x86Sim's os_log formatter writes to oslog.<executable>.<pid>.log there; the app sees the machine's files
        // under /Volumes/SystemRoot
        let dir = phone::data_dir(dev).join("var/log");
        vars.insert("X86SIM_OSLOG".into(), "all".into());
        vars.insert(
            "X86SIM_OSLOG_DIR".into(),
            format!("/Volumes/SystemRoot{}", dir.display()).into(),
        );
    }
    Ok(json!({"bundle": bundle, "args": app_args, "env": vars}))
}

/// Asks the phone to start `bundle` (to bring it to the front when it runs) and returns its process, as
/// phone::app_process gives it; None when the process has ended already.
fn start_app(
    dev: &Device,
    bundle: &str,
    request: &serde_json::Value,
) -> Result<Option<(u32, u32)>> {
    let answer =
        job::ask_within(dev, "launch", request.clone(), Duration::from_secs(50)).map_err(|e| {
            if format!("{e:#}").contains("returned nil for") {
                anyhow::anyhow!("{bundle} is not installed (`agent-sim apps --all` lists what is)")
            } else {
                e
            }
        })?;
    if let Some(inner) = answer["pid"].as_u64().filter(|p| *p > 0) {
        record_launched_pid(dev, bundle, inner as u32);
        let mut all = phone::app_processes(dev, bundle).into_iter();
        return Ok(all.find(|p| u64::from(p.1) == inner));
    }
    // the phone opened the app without naming its process
    let Some(app) = process_coming(dev, bundle) else {
        bail!("{bundle} did not start (is it installed? `agent-sim apps`)");
    };
    record_launched_pid(dev, bundle, app.1);
    Ok(Some(app))
}

/// The process of an app that was asked for, which the phone may still be starting; None when there is none after 5 s.
fn process_coming(dev: &Device, bundle: &str) -> Option<(u32, u32)> {
    let start = Instant::now();
    loop {
        let app = phone::app_process(dev, bundle);
        if app.is_some() || start.elapsed() > Duration::from_secs(5) {
            return app;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What SpringBoard says is in front; None on the lock screen.
fn front(dev: &Device) -> Result<Option<serde_json::Value>> {
    springboard(dev, "front")?;
    let file = phone::data_dir(dev).join("tmp/agent-sim/front.json");
    let front: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file)?)?;
    Ok((front["locked"].as_bool() != Some(true)).then_some(front))
}

/// Whether what `front` gave names the app with this process (with an alert or another app's sheet over it or not).
fn shows(front: &serde_json::Value, (_, inner): (u32, u32)) -> bool {
    front["pid"].as_u64() == Some(inner.into())
}

fn in_front(dev: &Device, app: (u32, u32)) -> Result<bool> {
    Ok(front(dev)?.is_some_and(|f| shows(&f, app)))
}

/// Whether an app answers agent-sim's hook within `timeout`: it does so on its main thread, once it has started. False
/// as soon as it ends.
fn responds(dev: &Device, (linux, inner): (u32, u32), timeout: Duration) -> Result<bool> {
    let answers = Answers::open(dev)?;
    let dir = answers.dir();
    let [request, answer] = ["cmd", "answer"].map(|f| dir.join(format!("{f}-{inner}.txt")));
    let _ = std::fs::remove_file(&answer);
    std::fs::write(&request, "ping")?;
    let start = Instant::now();
    let mut asked = false;
    while !answer.exists() {
        if start.elapsed() > timeout || !phone::runs(linux) {
            let _ = std::fs::remove_file(&request);
            return Ok(false);
        }
        // one that is still loading cannot be asked yet
        asked = asked || phone::ask_hook(dir, linux, inner).is_ok();
        std::thread::sleep(phone::poll_pause(start.elapsed()));
    }
    Ok(true)
}

/// What became of an app that was asked to the front.
#[derive(Debug, PartialEq, Eq)]
enum Start {
    /// It is in front, answers, and the screen has settled
    Up,
    /// It runs, but this was not so in time
    Slow(&'static str),
    /// It came up and went away again: the phone was still on its way home, or to the lock screen, when asked for it
    Left,
    /// Its process ended
    Ended,
}

/// How long an app gets to start before a command goes on without it, how long from then on to be in front, and how
/// long to show something that can be read (a game or a video never does).
const LAUNCH_WAIT: Duration = Duration::from_secs(20);
const FRONT_WAIT: Duration = Duration::from_secs(5);
const READ_WAIT: Duration = Duration::from_secs(5);

/// Waits until an app that was started, or given a URL, is up. `opening` is that action, begun right before, and
/// `ran` whether the app ran already.
fn come_up(dev: &Device, app: (u32, u32), ran: bool, opening: Action) -> Result<Start> {
    // SpringBoard shows an app before the app has started: it is up once its main thread takes requests
    if !responds(dev, app, LAUNCH_WAIT)? && phone::runs(app.0) {
        return Ok(Start::Slow("it does not answer yet"));
    }
    let answered = Instant::now();
    loop {
        if !phone::runs(app.0) {
            return Ok(Start::Ended);
        }
        let front = front(dev)?;
        if front.as_ref().is_some_and(|f| shows(f, app)) {
            break;
        }
        if answered.elapsed() > FRONT_WAIT {
            return Ok(Start::Slow(match front {
                Some(_) => "it is not in front",
                None => "the phone is locked",
            }));
        }
        // not in a hurry: SpringBoard answers on the thread that brings the app up
        std::thread::sleep(Duration::from_millis(30));
    }
    let page = match ran {
        true => Some(opening),
        // an app that starts takes requests, and its empty window is still, before its first page is there
        false => until_read(dev, READ_WAIT, |s| {
            shows_something(s) || !phone::runs(app.0)
        })?,
    };
    let read = page.is_some();
    let kind = if ran { Kind::Return } else { Kind::Load };
    let settled = page.and_then(|p| p.settle(kind));
    if !phone::runs(app.0) {
        return Ok(Start::Ended);
    }
    Ok(match front(dev)? {
        Some(f) if shows(&f, app) => match settled {
            _ if !read => Start::Slow("nothing on its screen can be read so far: see a screenshot"),
            Some(s) if s.seen && !s.quiet => Start::Slow("the screen is still changing"),
            _ => Start::Up,
        },
        // it may have opened that one itself
        Some(f) if f["pid"].as_u64() > Some(0) => Start::Slow("another app is in front now"),
        _ => Start::Left,
    })
}

/// Whether anything of an app, of a sheet or of an alert over it can be read (the status bar is not enough).
fn shows_something(s: &ax::Snapshot) -> bool {
    let theirs = |e: &ax::Element| e.owner != "SpringBoard" || e.role == "button";
    s.modal.is_some() || s.elements.iter().any(theirs)
}

/// Reads the screen until it is as `shows` wants it, for up to `timeout`. The action it returns begins right before the
/// look that found it so: what came is still being drawn, and settles with it.
fn until_read(
    dev: &Device,
    timeout: Duration,
    shows: impl Fn(&ax::Snapshot) -> bool,
) -> Result<Option<Action<'_>>> {
    let end = Instant::now() + timeout;
    let mut watch = ax::Watch::new(dev)?;
    loop {
        let coming = last::begin(dev);
        match watch.look() {
            Ok(s) if shows(&s) => return Ok(Some(coming)),
            Err(e) if !phone::is_running(dev) => return Err(e),
            // not there yet, or a phone too busy to answer
            _ => {}
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        watch.sleep(left);
    }
}

/// Starts `bundle`, or brings it to the front when it runs, and waits until it is up.
pub fn launch(
    dev: &Device,
    bundle: &str,
    logs: bool,
    env: &[String],
    app_args: &[String],
) -> Result<String> {
    let request = launch_request(dev, bundle, logs, env, app_args)?;
    // a phone still on its way home, or to another app, goes there, and not to the app asked for meanwhile
    last::settle(dev);
    let mut ran = phone::app_process(dev, bundle);
    // os_log capture starts with the process, so a running app is stopped first
    if logs && ran.is_some() {
        terminate(dev, bundle)?;
        ran = None;
    }
    let mut end = Start::Ended;
    for attempt in 0..2 {
        if attempt > 0 && end == Start::Ended {
            std::thread::sleep(RELAUNCH_PAUSE);
        }
        let opening = last::begin(dev);
        let Some(app) = start_app(dev, bundle, &request)? else {
            continue;
        };
        let started = format!("launched {bundle} (pid {})", app.1);
        end = come_up(dev, app, ran == Some(app), opening)?;
        match end {
            Start::Up => return Ok(started),
            Start::Slow(why) => return Ok(format!("{started}; {why}")),
            Start::Left | Start::Ended => {}
        }
    }
    if end == Start::Left {
        bail!("{bundle} started and went to the background at once, twice");
    }
    bail!(
        "{bundle} started and ended at once, twice (`agent-sim logs {bundle}` shows its last run)"
    )
}

/// How long the phone gets after an app ended during its start, before the app is started once more: one started
/// while the phone was still clearing away the process before it died like that (issue #6).
const RELAUNCH_PAUSE: Duration = Duration::from_millis(1500);

pub fn safe_bundle_key(bundle: &str) -> String {
    bundle
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Guest PIDs launched for `bundle` (newest first, up to 16), used to disambiguate `logs` when multiple
/// installed apps share the same `CFBundleExecutable` (for example Flutter/DartNative `Runner` apps).
fn launched_pids_file(dev: &Device, bundle: &str) -> Result<PathBuf> {
    Ok(phone::state_dir(dev)?.join(format!("launched-{}", safe_bundle_key(bundle))))
}

fn read_launched_pids(path: &Path) -> Vec<u32> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .collect()
}

fn write_launched_pid(path: &Path, pid: u32) {
    let mut pids = vec![pid];
    for p in read_launched_pids(path) {
        if p != pid && pids.len() < 16 {
            pids.push(p);
        }
    }
    let body: String = pids.iter().map(|p| format!("{p}\n")).collect();
    let _ = std::fs::write(path, body);
}

fn record_launched_pid(dev: &Device, bundle: &str, pid: u32) {
    if let Ok(path) = launched_pids_file(dev, bundle) {
        write_launched_pid(&path, pid);
    }
}

/// Stops `bundle`. The phone answers once it has cleared the app away (its process, and what SpringBoard kept of it),
/// so that it can be started again at once.
pub fn terminate(dev: &Device, bundle: &str) -> Result<String> {
    let app = phone::app_process(dev, bundle);
    // the home screen comes up in place of an app that was in front; one that was not leaves the screen as it is
    let shown = app.is_some_and(|a| in_front(dev, a).unwrap_or(false));
    let action = shown.then(|| last::begin(dev));
    if let Err(e) = job::ask(dev, "terminate", json!({ "bundle": bundle })) {
        if format!("{e:#}").contains("not running") {
            return Ok(format!("{bundle} was not running"));
        }
        return Err(e);
    }
    let start = Instant::now();
    while app.is_some_and(|(linux, _)| phone::runs(linux)) {
        if start.elapsed() > Duration::from_secs(10) {
            bail!("{bundle} still runs 10 s after the phone stopped it");
        }
        std::thread::sleep(phone::poll_pause(start.elapsed()));
    }
    if let Some(a) = action {
        a.done(Kind::Button);
    }
    Ok(format!("terminated {bundle}"))
}

const SAFARI: &str = "com.apple.mobilesafari";

/// Waits until Safari shows the page it was given: until it has loaded, or some of it can be read. False when neither
/// is so after PAGE_WAIT.
fn page_shows(dev: &Device) -> Result<bool> {
    const PAGE_WAIT: Duration = Duration::from_secs(10);
    let shown = |s: &ax::Snapshot| {
        let any = |is: fn(&ax::Element) -> bool| s.elements.iter().any(is);
        !any(|e| e.id.as_deref() == Some("StopButton")) || any(|e| e.owner == "WebContent")
    };
    // there when Safari came up: it has settled with it
    if ax::snapshot(dev).is_ok_and(|s| shown(&s)) {
        return Ok(true);
    }
    let page = until_read(dev, PAGE_WAIT, shown)?;
    Ok(page.map(|p| p.settle(Kind::Load)).is_some())
}

/// Opens `url` in the app it belongs to, and waits until that app is up and, in Safari, shows the page.
pub fn open_url(dev: &Device, url: &str) -> Result<String> {
    last::settle(dev);
    let mut taker = String::new();
    let mut end = Start::Ended;
    for attempt in 0..2 {
        if attempt > 0 && end == Start::Ended {
            std::thread::sleep(RELAUNCH_PAUSE);
        }
        let opening = last::begin(dev);
        taker = job::open_url(dev, url)?;
        let Some(app) = process_coming(dev, &taker) else {
            continue;
        };
        end = come_up(dev, app, false, opening)?;
        if end == Start::Up && taker == SAFARI && !page_shows(dev)? {
            end = Start::Slow("the page is still loading");
        }
        match end {
            Start::Up => return Ok(format!("opened {url}")),
            Start::Slow(why) => return Ok(format!("opened {url} in {taker}; {why}")),
            Start::Left | Start::Ended => {}
        }
    }
    bail!("{taker} did not stay in front with {url}")
}

/// Every installed app by its bundle id, as LaunchServices knows it: name, version, executable, containers.
fn installed_apps(dev: &Device) -> Result<serde_json::Map<String, serde_json::Value>> {
    match job::ask(dev, "listapps", json!({}))?["apps"].take() {
        serde_json::Value::Object(apps) => Ok(apps),
        _ => bail!("the phone did not list its apps"),
    }
}

pub fn apps(dev: &Device, all: bool) -> Result<String> {
    let installed = installed_apps(dev)?;
    let mut rows: Vec<(String, String, String)> = installed
        .iter()
        .filter_map(|(id, a)| {
            let kind = a.get("ApplicationType")?.as_str()?.to_string();
            let name = a
                .get("CFBundleDisplayName")
                .or_else(|| a.get("CFBundleName"))
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            (all || kind == "User").then(|| (id.clone(), name, kind))
        })
        .collect();
    rows.sort();
    if rows.is_empty() {
        return Ok(
            "no apps installed yet (`agent-sim install App.app|App.ipa`; --all lists the system's)"
                .into(),
        );
    }
    Ok(rows
        .into_iter()
        .map(|(id, name, kind)| format!("{id}\t{name}\t{}", kind.to_lowercase()))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub fn install(dev: &Device, path: &Path) -> Result<String> {
    let src = crate::ipa::open(path)?;
    let translate = phone::translates_installs();
    if !translate && let Some(done) = crate::reinstall::update(dev, &src)? {
        return Ok(done);
    }
    let app = src.prepare()?;
    if translate {
        phone::x86sim_ok(dev, &["install", &app.path.to_string_lossy()])?;
    } else {
        crate::ipa::into_phone(dev, &app)?;
    }
    crate::reinstall::installed(dev, &app, translate);
    phone::refresh_penv(dev);
    Ok(format!("installed {}", app.bundle_id))
}

pub fn uninstall(dev: &Device, bundle: &str) -> Result<String> {
    if phone::translates_installs() {
        phone::x86sim_ok(dev, &["uninstall", bundle])?;
    } else {
        job::uninstall(dev, bundle)?;
    }
    Ok(format!("uninstalled {bundle}"))
}

/// Waits until an element whose label, value or id contains `text` is on screen (or, with `gone`, is not).
pub fn wait(dev: &Device, text: &str, timeout: Duration, gone: bool) -> Result<String> {
    wait_seeing(dev, text, timeout, gone)?.0
}

/// The same (an error inside is that `timeout` passed), and the screen as it was read last.
pub fn wait_seeing(
    dev: &Device,
    text: &str,
    timeout: Duration,
    gone: bool,
) -> Result<(Result<String>, ax::Snapshot)> {
    let start = Instant::now();
    let mut watch = ax::Watch::new(dev)?;
    loop {
        // a phone that is up but busy (SpringBoard still starting, or slow to answer) is asked again until the timeout;
        // one that is not running fails at once
        let s = match watch.look() {
            Ok(s) => s,
            Err(_) if phone::is_running(dev) && start.elapsed() <= timeout => {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            Err(e) => return Err(e),
        };
        // an app that does not answer lists nothing: what it shows is not gone for that
        let unread = s.app_not_answering || s.modal_not_answering;
        let found = match (ax::find(&s, text), gone) {
            (Some(e), false) => Some(format!("found {}", describe(e))),
            (None, true) if !unread => Some(format!("\"{text}\" is gone")),
            _ => None,
        };
        if let Some(found) = found {
            return Ok((Ok(found), s));
        }
        if start.elapsed() > timeout {
            let late = anyhow::anyhow!(
                "{text:?} {} after {:.0} s",
                match gone {
                    true if unread => "may still be there: the app does not answer",
                    true => "is still on screen",
                    false => "did not appear",
                },
                timeout.as_secs_f64()
            );
            return Ok((Err(late), s));
        }
        watch.sleep(timeout.saturating_sub(start.elapsed()));
    }
}

struct AppLogMeta {
    exe: String,
    bundle_path: Option<String>,
    /// True when more than one installed app uses the same `CFBundleExecutable` (e.g. multiple `Runner` apps).
    exe_shared: bool,
}

/// Metadata needed to locate an installed app's log files without confusing apps that share an executable name.
fn app_log_meta(
    apps: &serde_json::Map<String, serde_json::Value>,
    bundle: &str,
) -> Result<AppLogMeta> {
    let entry = apps
        .get(bundle)
        .with_context(|| format!("{bundle} is not installed"))?;
    let exe = entry
        .get("CFBundleExecutable")
        .and_then(|e| e.as_str())
        .map(str::to_string)
        .with_context(|| format!("{bundle} is not installed"))?;
    let bundle_path = entry
        .get("Path")
        .and_then(|p| p.as_str())
        .map(str::to_string);
    let shared_count = apps
        .values()
        .filter(|a| a.get("CFBundleExecutable").and_then(|e| e.as_str()) == Some(exe.as_str()))
        .count();
    Ok(AppLogMeta {
        exe,
        bundle_path,
        exe_shared: shared_count > 1,
    })
}

fn sorted_by_mtime_desc(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    entries.sort_by_key(|a| std::cmp::Reverse(a.0));
    entries.into_iter().map(|(_, p)| p).collect()
}

fn parse_pid_from_log(path: &Path, prefix: &str) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix(prefix)?;
    let pid_str = rest.strip_suffix(".log").unwrap_or(rest);
    pid_str.parse::<u32>().ok()
}

#[derive(Debug, PartialEq, Eq)]
enum OslogOwner {
    Matches,
    Other,
    Unknown,
}

fn read_prefix(path: &Path, max_bytes: usize) -> String {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut buf = vec![0u8; max_bytes];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Checks whether an `oslog.<exe>.<pid>.log` header identifies `bundle` (or explicitly belongs to a different app).
fn oslog_owner(path: &Path, bundle: &str, bundle_path: Option<&str>) -> OslogOwner {
    let head = read_prefix(path, 64 * 1024);
    if let Some(bp) = bundle_path
        && head.contains(bp)
    {
        return OslogOwner::Matches;
    }
    let domain_tag = format!("(Domain: {bundle},");
    let app_tag = format!("app<{bundle}");
    let scene_tag = format!("sceneID:{bundle}");
    if head.contains(&domain_tag) || head.contains(&app_tag) || head.contains(&scene_tag) {
        return OslogOwner::Matches;
    }
    // If the file explicitly logs a `main bundle CFBundle ... </.../Other.app>` that does not match our bundle path,
    // reject it so PID reuse or shared executable names never surface another app's log.
    for line in head.lines() {
        if let Some(idx) = line.find("main bundle CFBundle ") {
            let rest = &line[idx..];
            if let (Some(lt), Some(gt)) = (rest.find('<'), rest.find('>'))
                && gt > lt
            {
                let logged_path = &rest[lt + 1..gt];
                if bundle_path == Some(logged_path) {
                    return OslogOwner::Matches;
                }
                return OslogOwner::Other;
            }
        }
    }
    OslogOwner::Unknown
}

fn pick_oslog(
    log_dir: &Path,
    bundle: &str,
    meta: &AppLogMeta,
    candidate_pids: &[u32],
) -> Option<PathBuf> {
    let prefix = format!("oslog.{}.", meta.exe);
    for &pid in candidate_pids {
        let p = log_dir.join(format!("{prefix}{pid}.log"));
        if p.is_file() && oslog_owner(&p, bundle, meta.bundle_path.as_deref()) != OslogOwner::Other
        {
            return Some(p);
        }
    }
    let files = sorted_by_mtime_desc(log_dir, &prefix);
    if let Some(p) = files
        .iter()
        .find(|p| oslog_owner(p, bundle, meta.bundle_path.as_deref()) == OslogOwner::Matches)
    {
        return Some(p.clone());
    }
    if !meta.exe_shared {
        return files
            .into_iter()
            .find(|p| oslog_owner(p, bundle, meta.bundle_path.as_deref()) != OslogOwner::Other);
    }
    None
}

fn pick_last_run(
    run_dir: &Path,
    meta: &AppLogMeta,
    candidate_pids: &[u32],
    oslog_pid: Option<u32>,
) -> Option<PathBuf> {
    let prefix = format!("{}.", meta.exe);
    for &pid in candidate_pids.iter().chain(oslog_pid.iter()) {
        let p = run_dir.join(format!("{prefix}{pid}.log"));
        if p.is_file() {
            return Some(p);
        }
    }
    if !meta.exe_shared {
        return sorted_by_mtime_desc(run_dir, &prefix).into_iter().next();
    }
    None
}

fn report_crashed(report: &str) -> bool {
    [
        "guest exception",
        "killing pid",
        "SIGABRT",
        "SIGSEGV",
        "SIGBUS",
        "SIGTRAP",
        "SIGILL",
        "SIGSYS",
    ]
    .iter()
    .any(|needle| report.contains(needle))
}

fn tail(path: &Path, lines: usize, matching: Option<&str>) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text
        .lines()
        .filter(|l| !l.contains("is implemented in both"))
        .filter(|l| matching.is_none_or(|m| l.contains(m)))
        .collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// An app's os_log messages (when it was launched with logs on) and the translator's report of its last run, which
/// names a crash's cause and guest backtrace.
pub fn logs(dev: &Device, bundle: &str, lines: usize, matching: Option<&str>) -> Result<String> {
    let meta = app_log_meta(&installed_apps(dev)?, bundle)?;
    let mut candidate_pids: Vec<u32> = phone::app_process(dev, bundle)
        .map(|(_, inner)| inner)
        .into_iter()
        .collect();
    if let Ok(path) = launched_pids_file(dev, bundle) {
        for p in read_launched_pids(&path) {
            if !candidate_pids.contains(&p) {
                candidate_pids.push(p);
            }
        }
    }
    let mut out = String::new();
    let log_dir = phone::data_dir(dev).join("var/log");
    let oslog = pick_oslog(&log_dir, bundle, &meta, &candidate_pids);
    let oslog_pid = oslog
        .as_deref()
        .and_then(|p| parse_pid_from_log(p, &format!("oslog.{}.", meta.exe)));
    match oslog {
        Some(p) => {
            out.push_str(&format!("== os_log ({})\n", p.display()));
            out.push_str(&tail(&p, lines, matching));
        }
        None => out.push_str(&format!(
            "== os_log: none yet (`agent-sim launch {bundle} --logs` starts the app with its os_log captured)"
        )),
    }
    let name = dev
        .dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let short = name.strip_prefix("device-a64-").unwrap_or(&name);
    let run =
        crate::device::cache_dir()?.join(format!("a64prefix-{short}/private/var/tmp/x86sim-a64"));
    if let Some(p) = pick_last_run(&run, &meta, &candidate_pids, oslog_pid) {
        let report = tail(&p, lines.min(60), None);
        let crashed = report_crashed(&report);
        out.push_str(&format!(
            "\n\n== last run ({}){}\n{report}",
            p.display(),
            if crashed { ": crashed" } else { "" }
        ));
    }
    Ok(out)
}

/// The root of the iOS runtime the phone boots (its /usr/bin tools run inside the phone through `x86sim spawn`).
/// `<device>/runtime` names its directory under `runtimes/` (x86Sim's `device create` writes it); x86Sim links
/// `RuntimeRoot` there once the runtime is unpacked. A phone without one boots x86Sim's default runtime: the first
/// one installed is taken.
fn runtime_root(dev: &Device) -> Result<PathBuf> {
    let base = crate::device::data_dir()?.join("runtimes");
    let named = std::fs::read_to_string(dev.dir.join("runtime"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(name) = named {
        let root = base.join(&name).join("RuntimeRoot");
        if !root.join("usr/bin/defaults").is_file() {
            bail!(
                "the phone's runtime {name} is not installed under {}",
                base.display()
            );
        }
        return Ok(root);
    }
    for rt in std::fs::read_dir(&base)?.flatten() {
        let root = rt.path().join("RuntimeRoot");
        if root.join("usr/bin/defaults").is_file() {
            return Ok(root);
        }
    }
    bail!("no iOS runtime under {}", base.display())
}

/// Light or dark mode, as `simctl ui appearance` sets it: every running app changes at once.
pub fn appearance(dev: &Device, mode: &str) -> Result<String> {
    if !matches!(mode, "light" | "dark") {
        bail!("appearance light or dark");
    }
    let action = last::begin(dev);
    job::ask(dev, "ui", json!({"what": "appearance", "value": mode}))?;
    action.done(Kind::Touch);
    Ok(format!("appearance {mode}"))
}

/// A request to agent-sim's hook in SpringBoard (hooks/ax.c), and its answer.
fn springboard(dev: &Device, req: &str) -> Result<String> {
    let answers = Answers::open(dev)?;
    let dir = answers.dir();
    let cmd_path = dir.join("cmd.txt");
    let answer = dir.join("answer.txt");
    let _ = std::fs::remove_file(&answer);
    std::fs::write(&cmd_path, req)?;
    let sb = phone::process_ids(dev, |_, exe| exe == "SpringBoard")?;
    let Some(&(linux, inner)) = sb.first() else {
        return Err(phone::not_running(dev));
    };
    phone::ask_hook(dir, linux, inner).context("SpringBoard is still starting")?;
    let start = Instant::now();
    loop {
        // the first pasteboard read after a boot waits for the pasteboard service to start
        let left = Duration::from_secs(15).saturating_sub(start.elapsed());
        let text = answers.until(left.min(Duration::from_millis(500)), || {
            std::fs::read_to_string(&answer).ok()
        });
        if let Some(t) = text {
            return Ok(t);
        }
        if left.is_zero() {
            // not left for the next signal to act on
            let _ = std::fs::remove_file(&cmd_path);
            bail!("no answer from SpringBoard (are agent-sim's hooks loaded?)");
        }
        // If SIGUSR2 landed while a previous dump() was still finishing on SpringBoard's main queue,
        // cmd.txt remains unconsumed; re-signal until the hook unlinks it.
        if cmd_path.exists() {
            let _ = phone::ask_hook(dir, linux, inner);
        }
    }
}

/// Visual effects on or off (Reduce Transparency and Reduce Motion), restarting a running phone so every app
/// draws with the new setting.
pub fn effects(name: &str, mode: &str) -> Result<String> {
    let dev = Device::find(name)?;
    let reduce = match mode {
        "full" => "false",
        "reduced" => "true",
        _ => bail!("effects full or reduced"),
    };
    let defaults = runtime_root(&dev)?.join("usr/bin/defaults");
    for key in ["ReduceMotionEnabled", "EnhancedBackgroundContrastEnabled"] {
        phone::x86sim_ok(
            &dev,
            &[
                "spawn",
                &defaults.to_string_lossy(),
                "write",
                "com.apple.Accessibility",
                key,
                "-bool",
                reduce,
            ],
        )?;
    }
    if phone::is_running(&dev) {
        up(name)?;
        return Ok(format!("effects {mode}; phone restarted"));
    }
    Ok(format!("effects {mode}"))
}

/// The general pasteboard: set through SpringBoard, read through x86Sim's job in the phone (0.6 and later). Reading it
/// from SpringBoard's main queue deadlocks iOS's paste-permission flow and hangs the phone, so that is never done.
pub fn clipboard(dev: &Device, set: Option<&str>) -> Result<String> {
    let get = json!({"action": "get"});
    match set {
        Some(t) => {
            let r = springboard(dev, &format!("pasteboard-set\n{t}"))?;
            if r != "ok" {
                bail!("clipboard set failed: {r}");
            }
            // SpringBoard answers when it has handed the text over; the pasteboard's own process takes it a moment later.
            // Who reads it right away, an app or `clipboard`, would find it empty, so this waits until it is there.
            let end = Instant::now() + Duration::from_secs(2);
            while let Some(left) = end.checked_duration_since(Instant::now())
                && job::ask_within(dev, "pasteboard", get.clone(), left)
                    .is_ok_and(|v| v["string"].as_str().unwrap_or_default() != t)
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok("clipboard set".into())
        }
        None => match job::ask(dev, "pasteboard", get) {
            Ok(v) => Ok(v["string"].as_str().unwrap_or_default().to_string()),
            Err(e) if is_unknown_command(&format!("{e:#}")) => bail!(
                "reading the clipboard needs x86Sim 0.6 or later (`agent-sim setup` installs a current release); \
                 `agent-sim clipboard TEXT` still sets it"
            ),
            Err(e) => Err(e),
        },
    }
}

/// What to test, as `x86sim test` takes it (x86Sim's docs/TESTING.md).
#[derive(Default, Clone)]
pub struct TestRun {
    /// an .xctestrun from `xcodebuild build-for-testing`, its products next to it
    pub xctestrun: Option<String>,
    /// the app: hosts unit tests (its PlugIns/*.xctest), or is the app under test of a UI test runner
    pub app: Option<String>,
    /// a test bundle (.xctest): logic tests, or one of the app's
    pub test_bundle: Option<String>,
    /// an XCUITest runner (<Name>UITests-Runner.app); needs `app`
    pub ui_test_runner: Option<String>,
    /// a Swift package directory: its tests built here and run
    pub spm: Option<String>,
    pub only_testing: Vec<String>,
    pub skip_testing: Vec<String>,
    /// where to write a JUnit report too
    pub junit: Option<String>,
}

/// The `x86sim test` command line for a run.
pub fn test_args(t: &TestRun) -> Result<Vec<String>> {
    if t.ui_test_runner.is_some() && t.app.is_none() {
        bail!("a UI test runner needs the app it tests (--app)");
    }
    if t.xctestrun.is_none() && t.app.is_none() && t.test_bundle.is_none() && t.spm.is_none() {
        bail!(
            "nothing to test: give an .xctestrun, an app, a test bundle, a UI test runner with its app, or a Swift package"
        );
    }
    let mut a = vec!["test".to_string()];
    // x86Sim runs from its data directory: paths are made absolute here, from where agent-sim was started
    let mut opt = |flag: &str, v: &Option<String>| {
        if let Some(v) = v {
            a.push(flag.into());
            a.push(
                std::path::absolute(v)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| v.clone()),
            );
        }
    };
    opt("--xctestrun", &t.xctestrun);
    opt("--ui-test-runner", &t.ui_test_runner);
    opt("--app", &t.app);
    opt("--test-bundle", &t.test_bundle);
    opt("--spm", &t.spm);
    opt("--junit", &t.junit);
    for o in &t.only_testing {
        a.extend(["--only-testing".into(), o.clone()]);
    }
    for s in &t.skip_testing {
        a.extend(["--skip-testing".into(), s.clone()]);
    }
    Ok(a)
}

const TEST_NEEDS: &str =
    "running tests needs x86Sim 0.7 or later (`agent-sim setup` installs a current release)";

/// Runs XCTest and XCUITest bundles on the phone with x86Sim's `x86sim test`, its output passed through as it comes.
/// Returns x86Sim's exit status: 0 when every test passed, 1 when one failed, 2 when nothing could run.
pub fn test_streamed(dev: &Device, args: &[String]) -> Result<i32> {
    phone::is_running(dev)
        .then_some(())
        .ok_or_else(|| phone::not_running(dev))?;
    let _drawing = KeepDrawing::on(dev);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut child = phone::x86sim_command(dev, &a)?
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running x86sim test")?;
    // stderr is read line by line so an x86Sim without `test` can be told apart; everything else goes through
    let mut unknown = false;
    if let Some(err) = child.stderr.take() {
        use std::io::BufRead;
        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
            if is_unknown_command(&line) {
                unknown = true;
            }
            eprintln!("{line}");
        }
    }
    let code = child.wait()?.code().unwrap_or(2);
    if unknown {
        bail!("{TEST_NEEDS}");
    }
    phone::after_tests(dev);
    Ok(code)
}

/// The same, with the output kept (for the MCP server): the status line, then the run's output (its tail when long).
pub fn test_captured(dev: &Device, args: &[String]) -> Result<String> {
    if !phone::is_running(dev) {
        return Err(phone::not_running(dev));
    }
    let _drawing = KeepDrawing::on(dev);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = phone::x86sim_run(dev, &a)?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if is_unknown_command(&text) {
        bail!("{TEST_NEEDS}");
    }
    phone::after_tests(dev);
    let code = out.status.code().unwrap_or(2);
    let status = match code {
        0 => "every test passed",
        1 => "a test failed",
        _ => "nothing could run",
    };
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(200)..].join("\n");
    Ok(format!("x86sim test exit {code}: {status}\n{tail}"))
}

/// The phone's answer to a request an older x86Sim does not have.
fn is_unknown_command(msg: &str) -> bool {
    msg.contains("unknown cmd")
}

/// Overrides status bar items for clean screenshots, as `simctl status_bar override`; `clear` puts them back.
pub fn status_bar(
    dev: &Device,
    time: Option<&str>,
    battery: Option<u8>,
    charging: bool,
    clear: bool,
) -> Result<String> {
    if clear {
        let r = springboard(dev, "statusbar-clear")?;
        if r != "ok" {
            bail!("status bar: {r}");
        }
        return Ok("status bar back to normal".into());
    }
    let mut req = String::from("statusbar\n");
    if let Some(t) = time {
        req.push_str(&format!("time={t}\n"));
    }
    if let Some(b) = battery {
        req.push_str(&format!(
            "battery={}\ncharging={}\n",
            b.min(100),
            charging as u8
        ));
    }
    let r = springboard(dev, &req)?;
    if r != "ok" {
        bail!("status bar: {r}");
    }
    Ok("status bar overridden".into())
}

/// Services accepted by `x86sim privacy` / `simctl privacy`.
pub const PRIVACY_SERVICES: &[&str] = &[
    "all",
    "location",
    "location-always",
    "calendar",
    "contacts",
    "contacts-limited",
    "photos",
    "photos-add",
    "media-library",
    "microphone",
    "motion",
    "reminders",
    "siri",
    "camera",
    "homekit",
];

fn resolve_host_file(path: &Path) -> Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    if !abs.is_file() {
        bail!("{}: no such file", path.display());
    }
    Ok(abs)
}

fn validate_coords(lat: f64, lon: f64) -> Result<(f64, f64)> {
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        bail!("latitude must be between -90 and 90 (got {lat})");
    }
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        bail!("longitude must be between -180 and 180 (got {lon})");
    }
    Ok((lat, lon))
}

pub fn parse_lat_lon(coords: &str) -> Result<(f64, f64)> {
    let mut parts = coords.trim().split(',');
    let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
        bail!("expected LAT,LON (e.g. 51.5074,-0.1278), got {coords:?}");
    };
    let lat: f64 = a
        .trim()
        .parse()
        .with_context(|| format!("invalid latitude in {coords:?}"))?;
    let lon: f64 = b
        .trim()
        .parse()
        .with_context(|| format!("invalid longitude in {coords:?}"))?;
    validate_coords(lat, lon)
}

pub fn location_set(dev: &Device, lat: f64, lon: f64) -> Result<String> {
    let (lat, lon) = validate_coords(lat, lon)?;
    job::ask(dev, "location", json!({"lat": lat, "lon": lon}))?;
    Ok(format!("location set to {lat},{lon}"))
}

pub fn location_clear(dev: &Device) -> Result<String> {
    job::ask(dev, "location", json!({"clear": true}))?;
    Ok("location cleared".into())
}

pub fn addmedia(dev: &Device, paths: &[PathBuf]) -> Result<String> {
    if paths.is_empty() {
        bail!("addmedia requires at least one image or video file");
    }
    let resolved: Vec<PathBuf> = paths
        .iter()
        .map(|p| resolve_host_file(p))
        .collect::<Result<_>>()?;
    // the phone reads the files from its own tmp and moves them into the photo library
    let place = "tmp/x86sim-media";
    let dir = phone::data_dir(dev).join(place);
    std::fs::create_dir_all(&dir)?;
    let mut inside = Vec::new();
    for (i, p) in resolved.iter().enumerate() {
        let name = format!(
            "{}-{i}-{}",
            std::process::id(),
            p.file_name().unwrap_or_default().to_string_lossy()
        );
        std::fs::copy(p, dir.join(&name)).with_context(|| format!("copying {}", p.display()))?;
        inside.push(format!("{place}/{name}"));
    }
    let v = job::ask_within(
        dev,
        "addmedia",
        json!({ "paths": inside }),
        Duration::from_secs(120),
    )?;
    Ok(format!(
        "added {}",
        v["added"].as_u64().unwrap_or(resolved.len() as u64)
    ))
}

fn validate_privacy<'a>(
    action: &'a str,
    service: &'a str,
    bundle_id: Option<&'a str>,
) -> Result<Option<&'a str>> {
    if !matches!(action, "grant" | "revoke" | "reset") {
        bail!("privacy action must be grant, revoke or reset (got {action:?})");
    }
    if !PRIVACY_SERVICES.contains(&service) {
        bail!(
            "unknown privacy service {service:?} (expected one of: {})",
            PRIVACY_SERVICES.join(", ")
        );
    }
    let bundle = bundle_id.map(str::trim).filter(|b| !b.is_empty());
    if action != "reset" && bundle.is_none() {
        bail!("privacy {action} requires a bundle id");
    }
    if action == "reset" && matches!(service, "location" | "location-always") && bundle.is_none() {
        bail!("privacy reset {service} requires a bundle id");
    }
    Ok(bundle)
}

pub fn privacy(
    dev: &Device,
    action: &str,
    service: &str,
    bundle_id: Option<&str>,
) -> Result<String> {
    let bundle = validate_privacy(action, service, bundle_id)?;
    let mut args = json!({"action": action, "service": service});
    if let Some(b) = bundle {
        args["bundle"] = json!(b);
    }
    job::ask(dev, "privacy", args)?;
    Ok(match bundle {
        Some(b) => format!("privacy {action} {service} for {b}"),
        None => format!("privacy {action} {service}"),
    })
}

/// The app a push goes to, and its payload.
fn validate_push_payload(
    bundle_id: Option<&str>,
    bytes: &[u8],
) -> Result<(String, serde_json::Value)> {
    let payload: serde_json::Value =
        serde_json::from_slice(bytes).context("parsing push notification JSON payload")?;
    let Some(obj) = payload.as_object() else {
        bail!("push payload must be a JSON object");
    };
    if !obj.get("aps").is_some_and(serde_json::Value::is_object) {
        bail!("push payload must contain an \"aps\" JSON object");
    }
    let target = bundle_id
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .or_else(|| {
            obj.get("Simulator Target Bundle")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|b| !b.is_empty())
        })
        .context(
            "push requires a bundle id (argument or \"Simulator Target Bundle\" in the payload)",
        )?
        .to_string();
    Ok((target, payload))
}

pub fn push_json(dev: &Device, bundle_id: Option<&str>, payload_bytes: &[u8]) -> Result<String> {
    let (target, payload) = validate_push_payload(bundle_id, payload_bytes)?;
    job::ask(dev, "push", json!({"bundle": target, "payload": payload}))?;
    Ok(format!("Notification sent to '{target}'"))
}

pub fn push_cli(dev: &Device, args: &[String]) -> Result<String> {
    use std::io::Read;
    let (bundle, src) = match args {
        [src] => (None, src.as_str()),
        [bundle, src] => (Some(bundle.as_str()), src.as_str()),
        _ => bail!("usage: agent-sim push [BUNDLE_ID] PAYLOAD.json|-"),
    };
    let bytes = if src == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .context("reading push payload from stdin")?;
        buf
    } else {
        let path = resolve_host_file(Path::new(src))?;
        std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?
    };
    push_json(dev, bundle, &bytes)
}

/// A fresh phone under the same name: its apps, data and settings gone, as `simctl erase`.
pub fn erase(name: &str) -> Result<()> {
    let dir = crate::device::data_dir()?
        .join("var")
        .join(format!("device-a64-{name}"));
    if !dir.is_dir() {
        bail!("no phone named {name}");
    }
    let _ = phone::script("phone.sh", &["stop", name], &[]);
    std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    phone::script("setup-vm.sh", &[], &[("DEVICE", name)])
}

/// Records the screen to an MP4 (H.264) with ffmpeg, as `simctl io recordVideo`: `secs` long, with a frame for each
/// change of the screen, at most `fps` a second.
pub fn record(dev: &Device, out: &Path, secs: f64, fps: u32) -> Result<String> {
    let mut ring = Ring::new(&dev.ring_path()?);
    let mut shown = ring
        .latest()
        .context("no frame yet: is the phone running?")?;
    let (w, h) = (shown.width, shown.height);
    let mut mp4 = Mp4::start(out, w, h, fps, &current_orientation(dev))?;
    let step = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let last = ((secs * fps as f64).ceil() as u32).max(1) - 1;
    let start = Instant::now();
    let mut at = 0;
    while mp4.frame(at.into(), &shown.bgra) && at < last {
        // on to the next step with something new, or to the last one: the video is as long as it was asked to be
        loop {
            let now = start.elapsed().div_duration_f64(step) as u32;
            at = now.max(at + 1).min(last);
            std::thread::sleep((step * at).saturating_sub(start.elapsed()));
            let new = (ring.seq() != shown.seq).then(|| ring.latest()).flatten();
            if let Some(f) = new.filter(|f| (f.width, f.height) == (w, h)) {
                shown = f;
                break;
            }
            if at == last {
                break;
            }
        }
    }
    mp4.finish()?;
    Ok(format!("{} ({secs:.1} s at {fps} fps)", out.display()))
}

#[cfg(test)]
mod tests {
    use super::{
        Reach, TestRun, TypeStep, drag_progress, filled, is_unknown_command, last_alone,
        launch_request, on_screen, parse_lat_lon, reached, rotate, scroll_segment, shows_something,
        test_args, type_steps, upright_bounds, upright_to_panel, validate_key_text, validate_pinch,
        validate_privacy, validate_push_payload,
    };
    use super::{key_usage_named, parse_region, shrink, target_words};
    use crate::ax;
    use crate::device::Device;
    use serde_json::json;

    #[test]
    fn keys_by_name_and_character() {
        assert_eq!(key_usage_named("Return"), Some(0x28));
        assert_eq!(key_usage_named("left"), Some(0x50));
        assert_eq!(key_usage_named("cmd"), Some(227));
        assert_eq!(key_usage_named("A"), Some(4));
        assert_eq!(key_usage_named(" "), Some(0x2c));
        assert_eq!(key_usage_named("nope"), None);
    }

    #[test]
    fn targets_split_into_points_only_when_they_are_two_numbers() {
        assert_eq!(target_words("201 320"), vec!["201", "320"]);
        assert_eq!(target_words("@e3"), vec!["@e3"]);
        assert_eq!(target_words("Sign in"), vec!["Sign in"]);
    }

    #[test]
    fn an_element_is_touched_where_its_app_says_a_touch_gets_to_it() {
        let (at, as_is) = ((201.0, 822.25), (1.0, 1.0));
        let there = |said, k| reached(said, k, at);
        assert_eq!(
            there("ok 201.0 822.3", as_is),
            Some(Reach::At(201.0, 822.25))
        );
        assert_eq!(
            there("ok 201.0 790.0", as_is),
            Some(Reach::At(201.0, 790.0))
        );
        // an app that the phone zooms up
        assert_eq!(
            there("ok 100.0 200.0", (2.0, 1.5)),
            Some(Reach::At(200.0, 300.0))
        );
        assert_eq!(there("moved", as_is), Some(Reach::Moved));
        assert_eq!(there("asleep", as_is), Some(Reach::Asleep));
        assert_eq!(
            there("keyboard", as_is),
            Some(Reach::Behind("the keyboard"))
        );
        // an older hook
        assert_eq!(there("unknown", as_is), None);
    }

    #[test]
    fn regions_are_four_numbers_with_a_size() {
        assert_eq!(
            parse_region("10,20,30,40").unwrap(),
            [10.0, 20.0, 30.0, 40.0]
        );
        assert_eq!(
            parse_region("10 20 30 40").unwrap(),
            [10.0, 20.0, 30.0, 40.0]
        );
        assert!(parse_region("10,20,0,40").is_err());
        assert!(parse_region("10,20,30").is_err());
        assert!(parse_region("a,b,c,d").is_err());
    }

    fn phone(name: &str) -> Device {
        Device::unused(
            std::env::temp_dir().join(format!("agent-sim-cmd-{}-{name}", std::process::id())),
        )
    }

    #[test]
    fn a_launch_carries_logs_env_and_app_args() {
        let request = launch_request(
            &phone("launch"),
            "com.example.app",
            true,
            &["A=1".into(), "B=two=2".into()],
            &["-flag".into(), "YES".into()],
        )
        .unwrap();
        assert_eq!(request["bundle"], "com.example.app");
        assert_eq!(request["args"], json!(["-flag", "YES"]));
        assert_eq!(request["env"]["A"], "1");
        assert_eq!(request["env"]["B"], "two=2");
        assert_eq!(request["env"]["X86SIM_OSLOG"], "all");
        let dir = request["env"]["X86SIM_OSLOG_DIR"].as_str().unwrap();
        assert!(dir.starts_with("/Volumes/SystemRoot/") && dir.ends_with("/data/var/log"));
        let plain = launch_request(&phone("launch"), "a", false, &[], &[]).unwrap();
        assert!(plain["env"].get("X86SIM_OSLOG").is_none());
    }

    #[test]
    fn an_empty_window_under_a_status_bar_shows_nothing() {
        let screen = |owner: &str, role: &str| -> ax::Snapshot {
            let e = json!({"role": role, "frame": [0.0, 0.0, 10.0, 10.0], "owner": owner});
            serde_json::from_value(json!({"app": "a", "locked": false, "elements": [e]})).unwrap()
        };
        assert!(!shows_something(&screen("SpringBoard", "text")));
        // an alert has buttons
        assert!(shows_something(&screen("SpringBoard", "button")));
        assert!(shows_something(&screen("Example", "text")));
    }

    #[test]
    fn a_launch_refuses_malformed_env() {
        for bad in ["NOEQUALS", "=val"] {
            let env = [bad.to_string()];
            assert!(launch_request(&phone("env"), "com.example.app", false, &env, &[]).is_err());
        }
    }

    #[test]
    fn the_last_character_is_split_off() {
        assert_eq!(last_alone("hunter2"), ("hunter", "2"));
        assert_eq!(last_alone("one\ntwo\n\n"), ("one\ntw", "o\n\n"));
        assert_eq!(last_alone("né"), ("n", "é"));
        assert_eq!(last_alone("x"), ("", "x"));
        assert_eq!(last_alone("\n"), ("", "\n"));
        assert_eq!(last_alone(""), ("", ""));
    }

    #[test]
    fn what_a_field_left_of_the_text_is_typed_as_keys() {
        let said = |bytes: &str| format!("UITextField 20.0 80.0 240.0 34.0{bytes}");
        assert_eq!(filled(&said(" 4"), "wifi\n"), ("UITextField", "\n"));
        assert_eq!(filled(&said(" 6"), "Grüß\nb"), ("UITextField", "\nb"));
        assert_eq!(filled(&said(" 4"), "wifi"), ("UITextField", ""));
        assert_eq!(filled(&said(" 0"), "\n"), ("UITextField", "\n"));
        // an older hook, and what cannot be
        assert_eq!(filled(&said(""), "wifi\n"), ("UITextField", ""));
        assert_eq!(filled(&said(" 99"), "wifi\n"), ("UITextField", ""));
        assert_eq!(filled(&said(" 3"), "Grüß"), ("UITextField", ""));
    }

    #[test]
    fn type_steps_separates_return_keys() {
        assert_eq!(type_steps("hello"), vec![TypeStep::Text("hello")]);
        assert_eq!(
            type_steps("hello\n"),
            vec![TypeStep::Text("hello"), TypeStep::Return]
        );
        assert_eq!(type_steps("\n"), vec![TypeStep::Return]);
        assert_eq!(
            type_steps("a\nb\n"),
            vec![
                TypeStep::Text("a"),
                TypeStep::Return,
                TypeStep::Text("b"),
                TypeStep::Return,
            ]
        );
        assert_eq!(type_steps(""), Vec::<TypeStep>::new());
    }

    #[test]
    fn validate_key_text_accepts_ascii_and_rejects_unicode() {
        assert!(validate_key_text("O'Brien+1_test@example.com [a]{b}|\\`~<>\n\t").is_ok());
        let err = validate_key_text("Café").unwrap_err().to_string();
        assert!(err.contains("U+00E9"), "unexpected error: {err}");
        assert!(err.contains("US ASCII"), "unexpected error: {err}");
    }

    #[test]
    fn drag_progress_eases_out_at_endpoint() {
        assert_eq!(drag_progress(0.0, false), 0.0);
        assert_eq!(drag_progress(0.5, false), 0.5);
        assert_eq!(drag_progress(1.0, false), 1.0);
        assert_eq!(drag_progress(0.0, true), 0.0);
        assert_eq!(drag_progress(1.0, true), 1.0);
        // Final step delta is much smaller than initial step delta when easing out
        let first_step = drag_progress(0.1, true) - drag_progress(0.0, true);
        let last_step = drag_progress(1.0, true) - drag_progress(0.9, true);
        assert!(last_step < first_step * 0.05);
    }

    #[test]
    fn lat_lon_parsing_and_bounds() {
        assert_eq!(
            parse_lat_lon("51.5074,-0.1278").unwrap(),
            (51.5074, -0.1278)
        );
        assert_eq!(
            parse_lat_lon(" -33.8688 , 151.2093 ").unwrap(),
            (-33.8688, 151.2093)
        );
        assert!(parse_lat_lon("91,0").is_err());
        assert!(parse_lat_lon("0,181").is_err());
        assert!(parse_lat_lon("51.5").is_err());
        assert!(parse_lat_lon("1,2,3").is_err());
        assert!(parse_lat_lon("NaN,0").is_err());
    }

    #[test]
    fn privacy_validation_matches_simctl_rules() {
        assert_eq!(
            validate_privacy("grant", "location", Some("com.example.app")).unwrap(),
            Some("com.example.app")
        );
        assert_eq!(validate_privacy("reset", "photos", None).unwrap(), None);
        assert!(validate_privacy("grant", "location", None).is_err());
        assert!(validate_privacy("revoke", "camera", None).is_err());
        assert!(validate_privacy("reset", "location", None).is_err());
        assert!(validate_privacy("reset", "location-always", None).is_err());
        assert!(validate_privacy("grant", "bogus", Some("com.example.app")).is_err());
    }

    #[test]
    fn push_payload_validation_requires_aps_and_bundle() {
        let with_target = br#"{"Simulator Target Bundle":"com.example.app","aps":{"alert":"hi"}}"#;
        let (target, payload) = validate_push_payload(None, with_target).unwrap();
        assert_eq!(target, "com.example.app");
        assert_eq!(payload["aps"]["alert"], "hi");
        let no_target = br#"{"aps":{"alert":"hi"}}"#;
        let (target, _) = validate_push_payload(Some("com.other.app"), no_target).unwrap();
        assert_eq!(target, "com.other.app");
        assert!(validate_push_payload(None, no_target).is_err());
        assert!(validate_push_payload(Some("com.other.app"), br#"{"alert":"hi"}"#).is_err());
        assert!(validate_push_payload(Some("com.other.app"), b"not json").is_err());
    }

    #[test]
    fn test_runs_map_to_x86sim_test_arguments() {
        let ui = TestRun {
            ui_test_runner: Some("/b/R.app".into()),
            app: Some("/b/A.app".into()),
            only_testing: vec!["AUITests/LoginTests/testBadPassword".into()],
            junit: Some("/tmp/junit.xml".into()),
            ..Default::default()
        };
        assert_eq!(
            test_args(&ui).unwrap(),
            [
                "test",
                "--ui-test-runner",
                "/b/R.app",
                "--app",
                "/b/A.app",
                "--junit",
                "/tmp/junit.xml",
                "--only-testing",
                "AUITests/LoginTests/testBadPassword"
            ]
        );
        let runner_alone = TestRun {
            ui_test_runner: Some("/b/R.app".into()),
            ..Default::default()
        };
        assert!(test_args(&runner_alone).is_err());
        assert!(test_args(&TestRun::default()).is_err());
    }

    #[test]
    fn an_older_x86sim_is_told_from_a_failing_one() {
        assert!(is_unknown_command("pasteboard: unknown cmd pasteboard"));
        assert!(!is_unknown_command("pasteboard: no answer in 60 s"));
    }

    use crate::phone::Screen;

    #[test]
    fn upright_to_panel_matches_orientation_turns() {
        let scr = Screen {
            width: 400.0,
            height: 800.0,
        };
        let approx = |(ax, ay): (f64, f64), (bx, by): (f64, f64)| {
            assert!(
                (ax - bx).abs() < 1e-6 && (ay - by).abs() < 1e-6,
                "({ax},{ay}) != ({bx},{by})"
            );
        };
        approx(
            upright_to_panel(scr, 100.0, 200.0, "portrait"),
            (0.25, 0.25),
        );
        // landscapeLeft: upright (800x400), top-left (0,0) maps to panel (1,0)
        assert_eq!(upright_bounds(scr, "landscapeLeft"), (800.0, 400.0));
        approx(
            upright_to_panel(scr, 200.0, 100.0, "landscapeLeft"),
            (0.75, 0.25),
        );
        // landscapeRight: upright (800x400), top-left (0,0) maps to panel (0,1)
        approx(
            upright_to_panel(scr, 200.0, 100.0, "landscapeRight"),
            (0.25, 0.75),
        );
        approx(
            upright_to_panel(scr, 100.0, 200.0, "portraitUpsideDown"),
            (0.75, 0.75),
        );
    }

    #[test]
    fn a_point_outside_the_screen_is_refused() {
        let screen = (402.0, 874.0);
        for at in [(0.0, 0.0), (402.0, 874.0), (200.5, 1.0)] {
            assert!(on_screen(at, screen).is_ok(), "{at:?}");
        }
        for at in [
            (804.0, 400.0),
            (200.0, 1748.0),
            (-1.0, 5.0),
            (f64::NAN, 5.0),
        ] {
            assert!(on_screen(at, screen).is_err(), "{at:?}");
        }
    }

    #[test]
    fn pinch_validation_checks_bounds_and_radii() {
        assert!(validate_pinch(200.0, 400.0, 40.0, 140.0, (400.0, 800.0)).is_ok());
        assert!(validate_pinch(200.0, 400.0, 140.0, 40.0, (400.0, 800.0)).is_ok());
        assert!(validate_pinch(200.0, 400.0, -10.0, 40.0, (400.0, 800.0)).is_err());
        assert!(validate_pinch(50.0, 400.0, 20.0, 80.0, (400.0, 800.0)).is_err());
        assert!(validate_pinch(200.0, 900.0, 20.0, 80.0, (400.0, 800.0)).is_err());
    }

    // a 2x1 image (blue, green) turned each way
    #[test]
    fn rotation_keeps_the_content_upright() {
        let (blue, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
        let img = [blue, green].concat();
        let turned = [green, blue].concat();
        assert_eq!(rotate(img.clone(), 2, 1, "portrait"), (img.clone(), 2, 1));
        assert_eq!(
            rotate(img.clone(), 2, 1, "landscapeLeft"),
            (turned.clone(), 1, 2)
        );
        assert_eq!(
            rotate(img.clone(), 2, 1, "landscapeRight"),
            (img.clone(), 1, 2)
        );
        assert_eq!(rotate(img, 2, 1, "portraitUpsideDown"), (turned, 2, 1));
    }

    #[test]
    fn shrinking_averages_what_a_pixel_covers() {
        // 4x4 pixels whose channels are 0, 10, 20, ... and what 2x2 blocks of them come to
        let img: Vec<u8> = (0..16).flat_map(|i| [i * 10, i * 10 + 1, i, 255]).collect();
        let half = shrink(&img, 4, 4, 2, 2);
        assert_eq!(&half[..8], &[25, 26, 3, 255, 45, 46, 5, 255]);
        assert_eq!(&half[8..], &[105, 106, 11, 255, 125, 126, 13, 255]);
        // the first nine as 3x3: not half the size, so summed the long way
        assert_eq!(shrink(&img[..36], 3, 3, 1, 1), [40, 41, 4, 255]);
        let noise = crate::wide::noise(74 * 6 * 4);
        assert_eq!(super::halve_wide(&noise, 74), super::halve(&noise, 74));
    }

    #[test]
    fn logs_scoping_separates_apps_sharing_runner_executable() {
        use super::{
            OslogOwner, app_log_meta, oslog_owner, parse_pid_from_log, pick_last_run, pick_oslog,
            read_launched_pids, report_crashed, write_launched_pid,
        };

        let listapps = r#"{
            "com.example.liquid": {
                "CFBundleExecutable": "Runner",
                "Path": "/data/Containers/Bundle/Application/AAA/LiquidGlass.app"
            },
            "com.example.chat": {
                "CFBundleExecutable": "Runner",
                "Path": "/data/Containers/Bundle/Application/BBB/ChatScreen.app"
            },
            "com.example.unique": {
                "CFBundleExecutable": "UniqueApp",
                "Path": "/data/Containers/Bundle/Application/CCC/UniqueApp.app"
            }
        }"#;

        let apps = serde_json::from_str(listapps).unwrap();
        let chat = app_log_meta(&apps, "com.example.chat").unwrap();
        assert_eq!(chat.exe, "Runner");
        assert!(chat.exe_shared);
        let unique = app_log_meta(&apps, "com.example.unique").unwrap();
        assert!(!unique.exe_shared);

        let root = std::env::temp_dir().join(format!("agent-sim-logs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let log_dir = root.join("var/log");
        let run_dir = root.join("x86sim-a64");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();

        // LiquidGlass has an oslog (pid 10040) and a crashed last-run (pid 10040); Search/Other has a newer run (pid 13117);
        // ChatScreen was launched with pid 12654 without --logs.
        let liquid_oslog = log_dir.join("oslog.Runner.10040.log");
        std::fs::write(
            &liquid_oslog,
            "948.520 [1507] main bundle CFBundle 0x1 </data/Containers/Bundle/Application/AAA/LiquidGlass.app> (executable, loaded)\n\
             948.736 [1603] (Domain: com.example.liquid, User: current)\n",
        )
        .unwrap();
        std::fs::write(run_dir.join("Runner.10040.log"), "_pthread_kill(SIGABRT)\n").unwrap();
        std::fs::write(run_dir.join("Runner.12654.log"), "jitcache: chat run\n").unwrap();
        std::fs::write(
            run_dir.join("Runner.13117.log"),
            "jitcache: newer other run\n",
        )
        .unwrap();

        // Pid history persistence + deduplication
        let pid_file = root.join("launched-com.example.chat");
        write_launched_pid(&pid_file, 11111);
        write_launched_pid(&pid_file, 12654);
        write_launched_pid(&pid_file, 11111);
        assert_eq!(read_launched_pids(&pid_file), vec![11111, 12654]);

        // Chat must NEVER pick LiquidGlass's oslog or the newer Runner.13117.log.
        assert_eq!(
            oslog_owner(
                &liquid_oslog,
                "com.example.chat",
                chat.bundle_path.as_deref()
            ),
            OslogOwner::Other
        );
        assert_eq!(
            pick_oslog(&log_dir, "com.example.chat", &chat, &[12654]),
            None
        );
        // Even if PID 10040 were reused, LiquidGlass's oslog header is rejected for Chat.
        assert_eq!(
            pick_oslog(&log_dir, "com.example.chat", &chat, &[10040]),
            None
        );
        assert_eq!(
            pick_last_run(&run_dir, &chat, &[12654], None),
            Some(run_dir.join("Runner.12654.log"))
        );

        // LiquidGlass finds its own oslog and run by header match even with empty candidate PIDs.
        let liquid = app_log_meta(&apps, "com.example.liquid").unwrap();
        let picked_oslog = pick_oslog(&log_dir, "com.example.liquid", &liquid, &[]);
        assert_eq!(picked_oslog, Some(liquid_oslog.clone()));
        let oslog_pid = parse_pid_from_log(&liquid_oslog, "oslog.Runner.");
        assert_eq!(oslog_pid, Some(10040));
        assert_eq!(
            pick_last_run(&run_dir, &liquid, &[], oslog_pid),
            Some(run_dir.join("Runner.10040.log"))
        );

        // Unique executable still falls back when launched outside agent-sim.
        let unique_run = run_dir.join("UniqueApp.9999.log");
        std::fs::write(&unique_run, "jitcache: unique\n").unwrap();
        assert_eq!(
            pick_last_run(&run_dir, &unique, &[], None),
            Some(unique_run)
        );

        // Crash signal detection
        assert!(report_crashed("_pthread_kill(SIGABRT): guest backtrace"));
        assert!(report_crashed("SIGSEGV at 0x0"));
        assert!(report_crashed("guest exception 0x1"));
        assert!(!report_crashed(
            "jitcache: loaded 100 blocks\ndyld_sim prepare done"
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scroll_segment_uses_upright_bounds() {
        let scr = Screen {
            width: 400.0,
            height: 800.0,
        };
        let landscape = upright_bounds(scr, "landscapeLeft");
        assert_eq!(landscape, (800.0, 400.0));
        // Vertical scroll in landscape centers at x=400 and stays within y in 0..400
        let (from, to) = scroll_segment(landscape, "down", 1.0).unwrap();
        assert_eq!(from, (400.0, 270.0));
        assert_eq!(to, (400.0, 130.0));
        // Horizontal scroll uses width rather than height, so max amount stays on screen in portrait too
        let (from, to) = scroll_segment((400.0, 800.0), "right", 2.0).unwrap();
        assert!(from.0 > 0.0 && from.0 < 400.0);
        assert!(to.0 > 0.0 && to.0 < 400.0);
        assert!(scroll_segment(landscape, "sideways", 1.0).is_err());
    }
}
