//! `agent-sim mac`: a real macOS 26 VM on this Linux host, for Xcode and Apple's own iOS Simulator next to the
//! x86Sim phones. QEMU with Reims vGPU's paravirtual Apple GPU gives macOS Metal on the host's Vulkan (a GPU, or Mesa's
//! lavapipe on the CPU); agent-sim drives the screen through QMP and reads it with OCR, installs macOS unattended,
//! keeps one installed golden disk and gives each Mac a copy-on-write overlay of it. docs/MAC.md has the whole story.

pub mod doctor;
pub mod golden;
pub mod guest;
pub mod install;
pub mod keys;
pub mod qmp;
pub mod screen;
pub mod sim;
pub mod vm;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use qmp::Qmp;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vm::{Config, Display};

#[derive(Subcommand)]
pub enum MacCmd {
    /// Check what a macOS VM needs on this host (KVM, the CPU, Vulkan, the kernel, the builds) and say what is missing.
    Doctor,
    /// Set up the host side: Reims vGPU's own release of its QEMU, reims-ctl and reims-util, and the OCR tools
    /// (scripts/mac-host.sh). `source` builds Reims from source instead.
    Build {
        #[arg(value_parser = ["all", "deps", "reims", "source"], default_value = "all")]
        what: String,
    },
    /// Install macOS 26 from Apple's recovery image with no clicks, provision it, and keep it as the golden image
    /// Macs are made from. Takes one to three hours, mostly the installer.
    Install {
        /// The guest's user (an administrator, passwordless sudo).
        #[arg(long, default_value = "agent")]
        user: String,
        /// Its password (also the login password); random when not given, saved in the golden image's directory.
        #[arg(long)]
        password: Option<String>,
        /// The macOS to download: a name (tahoe) or a version reims-util knows.
        #[arg(long, default_value = "tahoe")]
        macos: String,
        #[arg(long, default_value_t = 4)]
        cpus: u32,
        #[arg(long, default_value_t = 8192)]
        memory: u64,
        /// The disk's size in GB (sparse: it takes what macOS writes).
        #[arg(long, default_value_t = 100)]
        disk_gb: u64,
        /// The screen during the install: svga (cheap to read back, what the first-login screens need on a host
        /// without a GPU) or reims. Macs made from the golden image run on Reims either way.
        #[arg(long, default_value = "svga")]
        display: Display,
        /// Pick up an install that stopped at the step it reached.
        #[arg(long)]
        resume: bool,
        /// Say you have read Apple's licenses for macOS and Xcode and that your use complies (asked once; see
        /// `agent-sim mac install` without it).
        #[arg(long, env = "AGENT_SIM_MAC_ACCEPT_APPLE_LICENSES", value_parser = clap::builder::BoolishValueParser::new())]
        accept_apple_licenses: bool,
    },
    /// Make a Mac from the golden image: a copy-on-write overlay (instant, a few MB until it writes).
    Create {
        name: String,
        #[arg(long, default_value_t = 4)]
        cpus: u32,
        #[arg(long, default_value_t = 8192)]
        memory: u64,
        /// reims (Metal, what the Simulator needs) or svga (a plain framebuffer).
        #[arg(long, default_value = "reims")]
        display: Display,
        #[arg(long, default_value = "1920x1080")]
        resolution: String,
        /// Allow memory checkpoints (`mac checkpoint save`): VMware SVGA and no invariant TSC, which QEMU's savevm
        /// refuses (Reims's device blocks it as well).
        #[arg(long)]
        checkpoints: bool,
    },
    /// Delete a Mac (its overlay; the golden image stays).
    Delete { name: String },
    /// The golden images: `golden list` (each generation, the current one, the Macs made from it), `golden delete
    /// NAME` (refused for the current one and for one a Mac stands on).
    Golden {
        #[arg(value_parser = ["list", "delete"], default_value = "list")]
        action: String,
        name: Option<String>,
    },
    /// Start a Mac and wait for SSH.
    Up {
        /// Start with this display instead of the Mac's own (reims or svga).
        #[arg(long)]
        display: Option<Display>,
        /// Don't wait for SSH.
        #[arg(long)]
        no_wait: bool,
        /// Seconds to wait for SSH.
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Shut a Mac down (macOS's own shutdown; powered off after --timeout seconds).
    Down {
        #[arg(long, default_value_t = 90)]
        timeout: u64,
        /// Power off at once.
        #[arg(long)]
        force: bool,
    },
    /// The Macs, whether they run, their SSH ports and disk use.
    Status,
    /// A shell on the Mac, or run a command there.
    Ssh {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Save the screen as a PNG.
    Screenshot {
        #[arg(short, long, default_value = "mac.png")]
        out: PathBuf,
    },
    /// Read the screen: one line per piece of text, with references (@e3) that `mac click` accepts (OCR).
    Snapshot {
        #[arg(long)]
        json: bool,
    },
    /// Click a point (x y, in screen pixels), a reference from the last snapshot (@e3), or the text on screen.
    Click {
        #[arg(required = true, num_args = 1..)]
        target: Vec<String>,
        #[arg(long)]
        right: bool,
        #[arg(long)]
        double: bool,
    },
    /// Type text (- reads it from stdin, so a password stays out of the process list).
    Type { text: String },
    /// Press keys or chords: `key cmd+space`, `key ret`, `key cmd+shift+t esc`.
    Key {
        #[arg(required = true)]
        chords: Vec<String>,
    },
    /// Scroll the mouse wheel at the pointer: down shows what is below.
    Scroll {
        #[arg(value_parser = ["up", "down"])]
        direction: String,
        #[arg(default_value_t = 5)]
        clicks: u32,
    },
    /// Wait until text is on screen (or, with --gone, no longer is).
    Wait {
        text: String,
        #[arg(long, default_value_t = 60.0)]
        timeout: f64,
        #[arg(long)]
        gone: bool,
    },
    /// Memory checkpoints of a running Mac (QEMU's savevm/loadvm): save NAME, load NAME, list, delete NAME.
    Checkpoint {
        #[arg(value_parser = ["save", "load", "list", "delete"])]
        action: String,
        name: Option<String>,
    },
    /// Set macOS up for agents (no sleep, Spotlight off, passwordless sudo, the developer tools' prerequisites).
    /// The install runs it; run it again after changing a Mac by hand. Idempotent.
    Provision,
    /// Install Xcode from a .xip you downloaded from Apple (developer.apple.com, with your Apple Account), accept its
    /// license, run its first launch and add the iOS Simulator runtime.
    Xcode {
        xip: PathBuf,
        /// As for `install`.
        #[arg(long, env = "AGENT_SIM_MAC_ACCEPT_APPLE_LICENSES", value_parser = clap::builder::BoolishValueParser::new())]
        accept_apple_licenses: bool,
    },
    /// Simulators on the Mac: `sims pool [N]` makes and boots N (default 2), `sims list`, `sims down`.
    Sims {
        #[arg(value_parser = ["pool", "list", "down"])]
        action: String,
        count: Option<u32>,
    },
}

/// What `mac install` and `mac xcode` show before they install Apple's software and accept its licenses for you.
const APPLE_LICENSES: &str = "\
agent-sim mac installs Apple's software on this machine for you: macOS, downloaded from Apple's servers, accepting
its license (`startosinstall --agreetolicense`), and with `mac xcode` the Xcode you downloaded, accepting its license
(`xcodebuild -license accept`). agent-sim ships no Apple software and is not affiliated with or endorsed by Apple.

Those licenses are between you and Apple: https://www.apple.com/legal/sla/
Apple's macOS license allows macOS in a virtual machine only on Apple-branded hardware. Read the licenses and make
sure your use complies before you go on.";

/// The file that records the acknowledgement, in the Mac home.
fn apple_licenses_mark() -> Result<PathBuf> {
    Ok(vm::home()?.join("apple-licenses-acknowledged"))
}

pub fn apple_licenses_accepted() -> bool {
    apple_licenses_mark().is_ok_and(|p| p.exists())
}

/// Shows Apple's terms and asks for an acknowledgement once per Mac home: `--accept-apple-licenses`
/// (`AGENT_SIM_MAC_ACCEPT_APPLE_LICENSES=1`), or `yes` typed at a terminal.
fn acknowledge_apple_licenses(accept: bool) -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if apple_licenses_accepted() {
        return Ok(());
    }
    eprintln!("{APPLE_LICENSES}\n");
    let how = if accept {
        "--accept-apple-licenses"
    } else if std::io::stdin().is_terminal() {
        eprint!("Type yes to confirm you have read them and your use complies: ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        if line.trim() != "yes" {
            bail!("not confirmed; nothing was installed");
        }
        "typed yes"
    } else {
        bail!(
            "confirm you have read Apple's licenses and your use complies: --accept-apple-licenses \
             (or AGENT_SIM_MAC_ACCEPT_APPLE_LICENSES=1)"
        );
    };
    let mark = apple_licenses_mark()?;
    std::fs::create_dir_all(mark.parent().context("the Mac home")?)?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    std::fs::write(
        &mark,
        format!("acknowledged at unix time {secs} ({how})\n\n{APPLE_LICENSES}\n"),
    )?;
    Ok(())
}

/// Runs `agent-sim mac ...` against the Mac named `name`.
pub fn run(name: &str, cmd: MacCmd) -> Result<()> {
    match cmd {
        MacCmd::Doctor => {
            let checks = doctor::run();
            println!(
                "{}",
                crate::doctor::format(&checks).replace("a phone", "a Mac")
            );
            if checks.iter().any(|c| c.level == crate::doctor::Level::Fail) {
                std::process::exit(1);
            }
            Ok(())
        }
        MacCmd::Build { what } => {
            let a: Vec<&str> = if what == "all" { vec![] } else { vec![&what] };
            crate::phone::script("mac-host.sh", &a, &[])
        }
        MacCmd::Install {
            user,
            password,
            macos,
            cpus,
            memory,
            disk_gb,
            display,
            resume,
            accept_apple_licenses,
        } => {
            acknowledge_apple_licenses(accept_apple_licenses)?;
            install::run(&install::Options {
                name: name.to_string(),
                user,
                password,
                macos,
                cpus,
                memory_mib: memory,
                disk_gb,
                display,
                resume,
            })
        }
        MacCmd::Create {
            name: n,
            cpus,
            memory,
            display,
            resolution,
            checkpoints,
        } => {
            let (w, h) = parse_resolution(&resolution)?;
            let display = if checkpoints { Display::Svga } else { display };
            println!("{}", create(&n, cpus, memory, display, w, h, checkpoints)?);
            Ok(())
        }
        MacCmd::Delete { name: n } => {
            let dir = vm::mac_dir(&n)?;
            if vm::is_running(&dir) {
                bail!("{n} runs: `agent-sim mac down` first");
            }
            std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
            println!("deleted {n}");
            Ok(())
        }
        MacCmd::Golden { action, name: n } => {
            println!(
                "{}",
                match action.as_str() {
                    "delete" => golden::delete(n.as_deref().context("golden delete NAME")?)?,
                    _ => golden::list()?,
                }
            );
            Ok(())
        }
        MacCmd::Up {
            display,
            no_wait,
            timeout,
        } => up(name, display, !no_wait, Duration::from_secs(timeout)),
        MacCmd::Down { timeout, force } => {
            let dir = vm::mac_dir(name)?;
            // macOS's own shutdown over SSH: the power button only asks, with a dialog, while a user is logged in
            if !force
                && vm::is_running(&dir)
                && let Ok(cfg) = Config::load(&dir)
                && guest::probe(&cfg)
            {
                let _ = guest::run(&cfg, "sudo -n shutdown -h now", b"");
            }
            vm::stop(&dir, Duration::from_secs(timeout), force)?;
            println!("{name} is off");
            Ok(())
        }
        MacCmd::Status => status(),
        MacCmd::Ssh { command } => {
            let dir = vm::mac_dir(name)?;
            let cfg = Config::load(&dir)?;
            let code = guest::ssh_interactive(&cfg, &command)?;
            std::process::exit(code);
        }
        MacCmd::Screenshot { out } => {
            let dir = running(name)?;
            let img = grab(&dir)?;
            std::fs::write(&out, screen::encode_png(&img)?)?;
            println!("{} ({}x{})", out.display(), img.width, img.height);
            Ok(())
        }
        MacCmd::Snapshot { json } => {
            let dir = running(name)?;
            let lines = read_screen(&dir)?;
            // for `click @e3`: the references printed here, which no later look at the screen replaces
            std::fs::write(dir.join("snapshot.json"), serde_json::to_vec(&lines)?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&lines)?);
            } else {
                print!("{}", screen::format(&lines));
            }
            Ok(())
        }
        MacCmd::Click {
            target,
            right,
            double,
        } => {
            let dir = running(name)?;
            let (x, y, what) = locate(&dir, &target)?;
            let img = grab(&dir)?;
            let mut q = Qmp::connect(&dir.join("qmp.sock"))?;
            q.click(
                x,
                y,
                img.width,
                img.height,
                if right { "right" } else { "left" },
                if double { 2 } else { 1 },
            )?;
            println!("clicked {what}");
            Ok(())
        }
        MacCmd::Type { text } => {
            let dir = running(name)?;
            let text = if text == "-" {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s)?;
                s
            } else {
                text.replace("\\n", "\n")
            };
            type_text(&dir, &text)?;
            println!("typed {} characters", text.chars().count());
            Ok(())
        }
        MacCmd::Key { chords } => {
            let dir = running(name)?;
            let mut q = Qmp::connect(&dir.join("qmp.sock"))?;
            for c in &chords {
                let codes = keys::chord(c)?;
                let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
                q.chord(&refs)?;
            }
            println!("pressed {}", chords.join(" "));
            Ok(())
        }
        MacCmd::Scroll { direction, clicks } => {
            let dir = running(name)?;
            let mut q = Qmp::connect(&dir.join("qmp.sock"))?;
            let n = clicks.min(200) as i32;
            q.wheel(if direction == "down" { n } else { -n })?;
            println!("scrolled {direction}");
            Ok(())
        }
        MacCmd::Wait {
            text,
            timeout,
            gone,
        } => {
            let dir = running(name)?;
            let t = Instant::now();
            loop {
                let lines = read_screen(&dir)?;
                let found = screen::find(&lines, &text).is_some();
                if found != gone {
                    println!("{} \"{text}\"", if gone { "gone:" } else { "found:" });
                    return Ok(());
                }
                if t.elapsed().as_secs_f64() > timeout {
                    bail!(
                        "\"{text}\" {} after {timeout}s",
                        if gone {
                            "is still on screen"
                        } else {
                            "did not appear"
                        }
                    );
                }
                std::thread::sleep(Duration::from_millis(700));
            }
        }
        MacCmd::Checkpoint { action, name: snap } => {
            let dir = vm::mac_dir(name)?;
            println!("{}", checkpoint(&dir, &action, snap.as_deref())?);
            Ok(())
        }
        MacCmd::Provision => {
            let dir = vm::mac_dir(name)?;
            let cfg = Config::load(&dir)?;
            guest::provision(&cfg)?;
            println!("{name} is provisioned");
            Ok(())
        }
        MacCmd::Xcode {
            xip,
            accept_apple_licenses,
        } => {
            acknowledge_apple_licenses(accept_apple_licenses)?;
            let dir = vm::mac_dir(name)?;
            let cfg = Config::load(&dir)?;
            guest::xcode(&cfg, &xip)
        }
        MacCmd::Sims { action, count } => {
            let dir = vm::mac_dir(name)?;
            let cfg = Config::load(&dir)?;
            println!("{}", sim::pool(&cfg, &action, count)?);
            Ok(())
        }
    }
}

pub fn parse_resolution(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s
        .split_once('x')
        .context("resolution is WIDTHxHEIGHT, e.g. 1920x1080")?;
    let (w, h): (u32, u32) = (w.parse()?, h.parse()?);
    if !(640..=3840).contains(&w) || !(480..=2160).contains(&h) {
        bail!("resolution {w}x{h} is outside 640x480..3840x2160");
    }
    Ok((w, h))
}

/// The Mac's directory, which must run.
fn running(name: &str) -> Result<PathBuf> {
    let dir = vm::mac_dir(name)?;
    if !vm::is_running(&dir) {
        bail!("{name} is not running (`agent-sim mac up` starts it)");
    }
    Ok(dir)
}

/// The screen now. QEMU can answer the screendump before the file is whole (a display device that reads its picture
/// back asynchronously), so the file is read until it holds the whole picture its header promises. One command at a
/// time: another one's screendump would empty the file, or it would delete it.
pub fn grab(dir: &Path) -> Result<screen::Image> {
    let _alone = lock(&dir.join("screen.lock"))?;
    let ppm = dir.join("screen.ppm");
    let _ = std::fs::remove_file(&ppm);
    Qmp::connect(&dir.join("qmp.sock"))?.screendump(&ppm)?;
    let t = Instant::now();
    loop {
        match std::fs::read(&ppm)
            .map_err(anyhow::Error::from)
            .and_then(|d| screen::decode_ppm(&d))
        {
            Ok(img) => {
                let _ = std::fs::remove_file(&ppm);
                return Ok(img);
            }
            Err(e) if t.elapsed() > Duration::from_secs(10) => {
                return Err(e.context("QEMU wrote no whole screendump in 10 s"));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Waits until no other command holds `path`, then holds it until the file returned is closed.
fn lock(path: &Path) -> Result<File> {
    use std::os::fd::AsRawFd;
    let f = File::create(path)?;
    // SAFETY: flock(2) on a descriptor that stays open through the call; no memory is shared.
    #[allow(unsafe_code)]
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
    if r != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("locking {}", path.display()));
    }
    Ok(f)
}

/// The text on screen now.
pub fn read_screen(dir: &Path) -> Result<Vec<screen::TextLine>> {
    screen::ocr(&grab(dir)?)
}

/// Where a click goes: `x y`, `@e3` from the last snapshot, or text found on screen now.
fn locate(dir: &Path, target: &[String]) -> Result<(f64, f64, String)> {
    match target {
        [x, y] if x.parse::<f64>().is_ok() && y.parse::<f64>().is_ok() => {
            Ok((x.parse()?, y.parse()?, format!("({x},{y})")))
        }
        [r] if r.starts_with('@') => {
            let lines: Vec<screen::TextLine> = serde_json::from_slice(
                &std::fs::read(dir.join("snapshot.json"))
                    .context("no snapshot yet: `agent-sim mac snapshot` first")?,
            )?;
            let l = lines
                .iter()
                .find(|l| l.reference == r[1..])
                .with_context(|| format!("{r} is not in the last snapshot"))?;
            let (x, y) = l.center();
            Ok((x, y, format!("{r} \"{}\"", l.text)))
        }
        words => {
            let text = words.join(" ");
            let t = Instant::now();
            loop {
                let lines = read_screen(dir)?;
                if let Some(l) = screen::find(&lines, &text) {
                    let (x, y) = l.center();
                    return Ok((x, y, format!("\"{}\" at ({x:.0},{y:.0})", l.text)));
                }
                if t.elapsed() > Duration::from_secs(5) {
                    bail!(
                        "nothing on screen reads \"{text}\" (`agent-sim mac snapshot` shows what does)"
                    );
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Types `text` key by key (US layout).
pub fn type_text(dir: &Path, text: &str) -> Result<()> {
    let presses = keys::text_keys(text)?;
    let mut q = Qmp::connect(&dir.join("qmp.sock"))?;
    for p in presses {
        q.chord(&p)?;
    }
    Ok(())
}

/// Makes a Mac from the golden image.
pub fn create(
    name: &str,
    cpus: u32,
    memory_mib: u64,
    display: Display,
    w: u32,
    h: u32,
    checkpoints: bool,
) -> Result<String> {
    let dir = vm::mac_dir(name)?;
    if dir.join("mac.json").exists() {
        bail!("{name} exists (`agent-sim mac delete {name}` first)");
    }
    // the generation current points at now, by its own path: the overlays keep standing on it when a newer one is
    // installed
    let golden = std::fs::canonicalize(golden::current()?)?;
    let g = install::Golden::load(&golden)
        .context("no golden image yet: `agent-sim mac install` makes it")?;
    std::fs::create_dir_all(&dir)?;
    let overlay = |base: &Path, out: &str| -> Result<()> {
        let st = std::process::Command::new(vm::qemu_img()?)
            .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
            .arg(base)
            .arg(dir.join(out))
            .status()?;
        if !st.success() {
            bail!("qemu-img could not make {out} over {}", base.display());
        }
        Ok(())
    };
    overlay(&golden.join("disk.qcow2"), "disk.qcow2")?;
    overlay(&golden.join("opencore.qcow2"), "opencore.qcow2")?;
    overlay(&golden.join("vars.qcow2"), "vars.qcow2")?;
    let cfg = Config {
        name: name.to_string(),
        cpus,
        memory_mib,
        ssh_port: vm::free_ssh_port()?,
        width: w,
        height: h,
        display,
        mac_address: vm::random_mac()?,
        disk: "disk.qcow2".into(),
        opencore: "opencore.qcow2".into(),
        ovmf_code: golden.join("OVMF_CODE.fd").to_string_lossy().into_owned(),
        ovmf_vars: "vars.qcow2".into(),
        installer: None,
        disk_bus: "nvme".into(),
        user: g.user.clone(),
        graphics_rom: g.graphics_rom.clone(),
        seed: None,
        checkpoints,
        golden: Some(golden.to_string_lossy().into_owned()),
    };
    cfg.save(&dir)?;
    Ok(format!(
        "created {name} from macOS {} (ssh port {}); `agent-sim mac up -m {name}` starts it",
        g.macos, cfg.ssh_port
    ))
}

fn up(name: &str, display: Option<Display>, wait: bool, timeout: Duration) -> Result<()> {
    let dir = vm::mac_dir(name)?;
    let mut cfg = Config::load(&dir)?;
    if let Some(d) = display {
        cfg.display = d;
    }
    let ctx = vm::HostCtx::detect();
    let t = Instant::now();
    let was = vm::is_running(&dir);
    vm::start(&dir, &cfg, &ctx)?;
    if !was {
        println!("{name}: QEMU started ({:?} display)", cfg.display);
    }
    if wait {
        guest::wait_ssh(&cfg, timeout)?;
        println!(
            "{name}: SSH answers after {:.0}s (`agent-sim mac ssh -m {name}`)",
            t.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

fn status() -> Result<()> {
    let names = vm::list()?;
    if names.is_empty() {
        println!("no Macs (`agent-sim mac create NAME`)");
    }
    for n in names {
        let dir = vm::mac_dir(&n)?;
        let cfg = Config::load(&dir)?;
        let used = std::fs::metadata(dir.join(&cfg.disk))
            .map(|m| {
                use std::os::unix::fs::MetadataExt;
                m.blocks() * 512
            })
            .unwrap_or(0);
        println!(
            "{n}\t{}\tssh 127.0.0.1:{}\t{:?}\t{} CPUs, {} MiB\tdisk {:.1} GB",
            if vm::is_running(&dir) {
                "running"
            } else {
                "off"
            },
            cfg.ssh_port,
            cfg.display,
            cfg.cpus,
            cfg.memory_mib,
            used as f64 / 1e9
        );
    }
    if let Ok(g) = golden::current()
        && let Ok(golden) = install::Golden::load(&g)
    {
        println!(
            "golden: macOS {} ({}), user {}",
            golden.macos,
            g.display(),
            golden.user
        );
    }
    Ok(())
}

/// QEMU's savevm/loadvm, which keep the guest's memory and devices in the Mac's qcow2 disk.
fn checkpoint(dir: &Path, action: &str, name: Option<&str>) -> Result<String> {
    let need = || {
        name.filter(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        })
        .context("give the checkpoint a name (letters, digits, - _ .)")
    };
    let mut q = Qmp::connect(&dir.join("qmp.sock")).context("the Mac must run for checkpoints")?;
    let t = Instant::now();
    let out = match action {
        "save" => q.hmp(&format!("savevm {}", need()?))?,
        "load" => q.hmp(&format!("loadvm {}", need()?))?,
        "delete" => q.hmp(&format!("delvm {}", need()?))?,
        _ => q.hmp("info snapshots")?,
    };
    if out.to_lowercase().contains("error")
        || out.contains("not support")
        || out.contains("blocked")
    {
        bail!("{}", out.trim());
    }
    if action == "list" {
        return Ok(out.trim().to_string());
    }
    Ok(format!(
        "{action} {}: {:.1}s",
        name.unwrap_or_default(),
        t.elapsed().as_secs_f64()
    ))
}
