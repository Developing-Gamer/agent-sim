//! `agent-sim mac install`: macOS 26 from Apple's recovery image to a provisioned golden disk, with no clicks.
//!
//! 1. **Make.** reims-ctl downloads Apple's recovery image (reims-util) and makes the VM's OpenCore image (with Reims
//!    vGPU's kexts) and OVMF; agent-sim takes those files into a Mac of its own, its disk on SATA (the installer finds
//!    no disk on NVMe), and a small FAT volume, the seed, with agent-sim's scripts.
//! 2. **Recovery.** Boot, read the screen until Recovery's window shows, open Terminal (the menu, by keyboard) and type
//!    one line: `bash /Volumes/AGENTSIM/recovery.sh`. It erases the disk, leaves a first-boot LaunchDaemon on it, and
//!    runs Apple's `startosinstall`, logging to the seed, which agent-sim reads from the host.
//! 3. **Install.** The installer restarts the VM a few times. agent-sim watches the screen (an OpenCore menu that
//!    waits gets a Return) and waits for SSH: the first-boot job makes the user, turns on Remote Login with
//!    agent-sim's key and passwordless sudo, sets Metal's error mode for Reims, marks Setup Assistant done, turns on
//!    automatic login, and restarts once.
//! 4. **Desktop.** Over SSH, wait for the user's Dock; any first-login screen left is clicked through by its text.
//! 5. **Provision** (guest.rs), shut down, and keep the disk, OpenCore image and OVMF variables as the golden image.
//!
//! Each step is recorded in `install.json`; `--resume` picks up from the last one reached.

use super::qmp::Qmp;
use super::screen;
use super::vm::{self, Config, Display};
use super::{grab, guest};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub struct Options {
    pub name: String,
    pub user: String,
    pub password: Option<String>,
    pub macos: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_gb: u64,
    pub display: Display,
    pub resume: bool,
}

/// The golden image's record, `golden.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Golden {
    /// sw_vers: "26.1 (25B78)"
    pub macos: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics_rom: Option<String>,
    /// Seconds the install took, start to golden.
    #[serde(default)]
    pub install_secs: u64,
}

impl Golden {
    pub fn load(dir: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(
            dir.join("golden.json"),
        )?)?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Step {
    Made,
    Recovery,
    Installing,
    Ssh,
    Desktop,
    Provisioned,
    Golden,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    step: Step,
    started: u64,
    /// When each step was reached, seconds since the start.
    #[serde(default)]
    times: Vec<(Step, u64)>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl State {
    fn load(dir: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(dir.join("install.json")).ok()?).ok()
    }
    fn reach(&mut self, dir: &Path, step: Step) -> Result<()> {
        self.step = step;
        let t = now().saturating_sub(self.started);
        self.times.push((step, t));
        std::fs::write(dir.join("install.json"), serde_json::to_vec_pretty(self)?)?;
        say(&format!("reached {step:?} after {}", hms(t)));
        Ok(())
    }
}

fn hms(s: u64) -> String {
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn say(s: &str) {
    println!("install: {s}");
}

/// reims-ctl: on PATH, else where cargo installs it.
pub fn reims_ctl() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(c) = std::env::var_os("CARGO_HOME") {
        dirs.push(PathBuf::from(c).join("bin"));
    }
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(h).join(".cargo/bin"));
    }
    dirs.into_iter()
        .map(|d| d.join("reims-ctl"))
        .find(|p| p.is_file())
}

/// A random password: 20 letters and digits.
fn random_password() -> Result<String> {
    use std::io::Read;
    let mut b = [0u8; 20];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    const A: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    Ok(b.iter().map(|x| A[*x as usize % A.len()] as char).collect())
}

pub fn run(o: &Options) -> Result<()> {
    vm::check_name(&o.name)?;
    if !o
        .user
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        || o.user.is_empty()
        || o.user.len() > 20
    {
        bail!("the user is lowercase letters and digits, e.g. agent");
    }
    let dir = vm::mac_dir(&o.name)?;
    let mut st = match State::load(&dir) {
        Some(s) if o.resume => {
            say(&format!("resuming at {:?}", s.step));
            s
        }
        Some(_) => bail!(
            "{} has an install already ({}): --resume to go on with it, or `agent-sim mac delete {}`",
            o.name,
            dir.display(),
            o.name
        ),
        None => {
            if dir.join("mac.json").exists() {
                bail!("{} exists; install into a new name", o.name);
            }
            make(o, &dir)?;
            let mut s = State {
                step: Step::Made,
                started: now(),
                times: vec![],
            };
            s.reach(&dir, Step::Made)?;
            s
        }
    };
    let mut cfg = Config::load(&dir)?;
    let ctx = vm::HostCtx::detect();
    let shots = dir.join("install-screens");
    std::fs::create_dir_all(&shots)?;
    if st.step < Step::Ssh {
        vm::start(&dir, &cfg, &ctx)?;
    }
    if st.step < Step::Recovery {
        // a resumed install whose recovery.sh already ran goes on from there
        if seed_log(&dir).contains("start") {
            say("recovery.sh ran already");
        } else {
            recovery(&dir, &shots)?;
        }
        st.reach(&dir, Step::Recovery)?;
    }
    if st.step < Step::Installing {
        wait_install_started(&dir, &shots)?;
        st.reach(&dir, Step::Installing)?;
    }
    if st.step < Step::Ssh {
        wait_ssh_through_install(&dir, &cfg, &shots)?;
        st.reach(&dir, Step::Ssh)?;
    }
    vm::start(&dir, &cfg, &ctx)?;
    guest::wait_ssh(&cfg, Duration::from_secs(1800))?;
    if st.step < Step::Desktop {
        desktop(&dir, &cfg, &shots)?;
        st.reach(&dir, Step::Desktop)?;
    }
    if st.step < Step::Provisioned {
        guest::provision(&cfg)?;
        st.reach(&dir, Step::Provisioned)?;
    }
    if st.step < Step::Golden {
        let macos = guest::run_ok(
            &cfg,
            "echo \"$(sw_vers -productVersion) ($(sw_vers -buildVersion))\"",
            b"",
        )?
        .trim()
        .to_string();
        say(&format!(
            "macOS {macos}; shutting down to keep the disk as the golden image"
        ));
        // the installer is no longer needed: the next boots go straight to the disk
        vm::stop(&dir, Duration::from_secs(180), false)?;
        cfg.installer = None;
        cfg.save(&dir)?;
        make_golden(&dir, &cfg, &macos, now().saturating_sub(st.started))?;
        st.reach(&dir, Step::Golden)?;
    }
    say(&format!(
        "done in {}: `agent-sim mac create NAME` makes a Mac from it",
        hms(now().saturating_sub(st.started))
    ));
    Ok(())
}

/// Step 1: reims-ctl makes the VM's files; agent-sim's Mac takes them, plus the seed volume.
fn make(o: &Options, dir: &Path) -> Result<()> {
    let ctl = reims_ctl().context("reims-ctl is not installed: `agent-sim mac build`")?;
    let rdir = dir.join("reims");
    std::fs::create_dir_all(dir)?;
    let vmname = format!("agent-sim-{}", o.name);
    say(
        "making the VM's OpenCore image and downloading macOS Recovery from Apple (reims-ctl, reims-util)",
    );
    let st = Command::new(&ctl)
        .args(["create", &vmname, "--macos", &o.macos, "--dir"])
        .arg(&rdir)
        .args([
            "--disk-size",
            &format!("{}G", o.disk_gb),
            "--cpus",
            &o.cpus.to_string(),
            "--memory",
            &format!("{}M", o.memory_mib),
            "--audio",
            "false",
        ])
        .status()
        .context("running reims-ctl create")?;
    if !st.success() {
        bail!("reims-ctl create failed (its message is above)");
    }
    for f in [
        "disk.qcow2",
        "opencore.qcow2",
        "OVMF_CODE.fd",
        "OVMF_VARS.fd",
    ] {
        if !rdir.join(f).exists() {
            bail!("reims-ctl made no {f} in {}", rdir.display());
        }
    }
    let installer = std::fs::read_dir(&rdir)?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            n.starts_with("installer")
        })
        .context("reims-ctl made no installer image")?;
    // OVMF's variables as qcow2, so the Mac's checkpoints (savevm) can include them
    let img = vm::qemu_img()?;
    let st = Command::new(&img)
        .args(["convert", "-q", "-f", "raw", "-O", "qcow2"])
        .arg(rdir.join("OVMF_VARS.fd"))
        .arg(dir.join("vars.qcow2"))
        .status()?;
    if !st.success() {
        bail!("qemu-img could not convert OVMF's variables");
    }
    let password = match &o.password {
        Some(p) => p.clone(),
        None => random_password()?,
    };
    if password.contains(['\'', '"', '\\', '$', '`', '\n']) {
        bail!("the password may not hold quotes, backslashes, $ or backticks");
    }
    write_private(&dir.join("password"), &format!("{password}\n"))?;
    let rel = |p: &Path| {
        p.strip_prefix(dir)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    };
    let cfg = Config {
        name: o.name.clone(),
        cpus: o.cpus,
        memory_mib: o.memory_mib,
        ssh_port: vm::free_ssh_port()?,
        width: 1920,
        height: 1080,
        display: o.display,
        mac_address: vm::random_mac()?,
        disk: rel(&rdir.join("disk.qcow2")),
        opencore: rel(&rdir.join("opencore.qcow2")),
        ovmf_code: rel(&rdir.join("OVMF_CODE.fd")),
        ovmf_vars: "vars.qcow2".into(),
        installer: Some(rel(&installer)),
        disk_bus: "sata".into(),
        user: o.user.clone(),
        graphics_rom: graphics_rom().map(|p| p.to_string_lossy().into_owned()),
        seed: Some("seed.img".into()),
    };
    cfg.save(dir)?;
    make_seed(dir, &o.user, &password)?;
    // reims-ctl keeps a registry entry; the files are agent-sim's now
    let _ = Command::new(&ctl)
        .args(["delete", &vmname, "--keep-files", "--yes"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    say(&format!(
        "made {} (ssh port {})",
        dir.display(),
        cfg.ssh_port
    ));
    Ok(())
}

fn write_private(p: &Path, s: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(p)?;
    use std::io::Write;
    f.write_all(s.as_bytes())?;
    Ok(())
}

/// Reims vGPU's option ROM, which reims-ctl keeps with its prebuilt firmware.
pub fn graphics_rom() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var_os("HOME")?).join(".local/share/reims-ctl/prebuilt");
    let mut roms: Vec<PathBuf> = std::fs::read_dir(d)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            n.starts_with("ReimsGraphics") && n.ends_with(".rom")
        })
        .collect();
    roms.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    roms.pop()
}

const RECOVERY: &str = include_str!("recovery.sh");
const FIRSTBOOT: &str = include_str!("firstboot.sh");
const PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key><string>com.agent-sim.firstboot</string>
	<key>ProgramArguments</key><array><string>/bin/bash</string><string>/Library/AgentSim/firstboot.sh</string></array>
	<key>RunAtLoad</key><true/>
</dict>
</plist>
"#;

/// The seed: a FAT volume named AGENTSIM with the scripts, the user, its password and agent-sim's public key.
fn make_seed(dir: &Path, user: &str, password: &str) -> Result<()> {
    let seed = dir.join("seed.img");
    let _ = std::fs::remove_file(&seed);
    let mkfs = ["mkfs.vfat", "/usr/sbin/mkfs.vfat", "/sbin/mkfs.vfat"]
        .iter()
        .find(|p| Command::new(p).arg("--help").output().is_ok())
        .context("mkfs.vfat is missing: sudo apt-get install dosfstools mtools")?;
    let st = Command::new(mkfs)
        .args(["-n", "AGENTSIM", "-C"])
        .arg(&seed)
        .arg("32768")
        .stdout(std::process::Stdio::null())
        .status()?;
    if !st.success() {
        bail!("mkfs.vfat failed");
    }
    let files = dir.join("seed-files");
    std::fs::create_dir_all(&files)?;
    let kc: String = guest::kcpassword(password)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let put = |n: &str, s: &str| -> Result<()> {
        write_private(&files.join(n), s)?;
        let st = Command::new("mcopy")
            .args(["-o", "-i"])
            .arg(&seed)
            .arg(files.join(n))
            .arg(format!("::{n}"))
            .status()
            .context("mcopy is missing: sudo apt-get install mtools")?;
        if !st.success() {
            bail!("mcopy {n} failed");
        }
        Ok(())
    };
    put("recovery.sh", RECOVERY)?;
    put("firstboot.sh", FIRSTBOOT)?;
    put("com.agent-sim.firstboot.plist", PLIST)?;
    put("authorized_keys", &(guest::public_key()? + "\n"))?;
    put(
        "user.env",
        &format!("U='{user}'\nPW='{password}'\nKC='{kc}'\n"),
    )?;
    std::fs::remove_dir_all(&files)?;
    Ok(())
}

/// recovery.sh's log on the seed, read from the host.
fn seed_log(dir: &Path) -> String {
    Command::new("mtype")
        // macOS leaves the volume's geometry fields as mtools' checks don't expect
        .env("MTOOLS_SKIP_CHECK", "1")
        .args(["-i"])
        .arg(dir.join("seed.img"))
        .arg("::recovery.log")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Saves the screen as install-screens/NNN-label.png and returns its text.
fn look(dir: &Path, shots: &Path, label: &str) -> Result<Vec<screen::TextLine>> {
    let img = grab(dir)?;
    let n = std::fs::read_dir(shots).map(|r| r.count()).unwrap_or(0);
    std::fs::write(
        shots.join(format!("{n:03}-{label}.png")),
        screen::encode_png(&img)?,
    )?;
    screen::ocr(&img, dir)
}

fn qmp(dir: &Path) -> Result<Qmp> {
    Qmp::connect(&dir.join("qmp.sock"))
}

fn key(dir: &Path, chord: &str) -> Result<()> {
    let codes = super::keys::chord(chord)?;
    let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
    qmp(dir)?.chord(&refs)
}

fn click_text(dir: &Path, lines: &[screen::TextLine], text: &str) -> Result<bool> {
    let Some(l) = screen::find(lines, text) else {
        return Ok(false);
    };
    let img = grab(dir)?;
    let (x, y) = l.center();
    qmp(dir)?.click(x, y, img.width, img.height, "left", 1)?;
    Ok(true)
}

/// What OpenCore's boot menu shows: its entries, and no app's menu bar (Terminal's own text can name the installer).
fn is_picker(lines: &[screen::TextLine]) -> bool {
    let menu_bar = lines
        .iter()
        .any(|l| l.frame[1] < 30 && ["File", "Edit", "Window", "Shell", "Help"].iter().any(|w| screen::norm(&l.text).split(' ').any(|x| x == screen::norm(w))));
    !menu_bar
        && screen::contains_any(
            lines,
            &["OpenCore", "macOS Base System", "Reset NVRAM", "Toggle SIP", "macOS Installer", "Macintosh HD"],
        )
}

/// Step 2: boot to Recovery, open Terminal, run recovery.sh.
fn recovery(dir: &Path, shots: &Path) -> Result<()> {
    say("booting macOS Recovery");
    let t = Instant::now();
    let mut tries = 0;
    loop {
        if t.elapsed() > Duration::from_secs(1800) {
            bail!(
                "Recovery did not come up in 30 minutes; screens are in {}",
                shots.display()
            );
        }
        std::thread::sleep(Duration::from_secs(10));
        let lines = look(dir, shots, "recovery")?;
        if screen::contains_any(
            &lines,
            &[
                "Choose a language",
                "Use English",
                "English for the main language",
            ],
        ) {
            say("language: English");
            key(dir, "ret")?;
            continue;
        }
        if is_picker(&lines) && t.elapsed() > Duration::from_secs(40) {
            key(dir, "ret")?;
            continue;
        }
        let ready = screen::contains_any(
            &lines,
            &[
                "Reinstall macOS",
                "Disk Utility",
                "Safari",
                "Recovery",
                "Utilities",
            ],
        );
        if !ready {
            continue;
        }
        say(&format!(
            "Recovery is up after {:.0}s; opening Terminal",
            t.elapsed().as_secs_f64()
        ));
        // Utilities > Terminal: the menu by its text; the keyboard shortcut as a fallback
        if !(click_text(dir, &lines, "Utilities")? && {
            std::thread::sleep(Duration::from_secs(2));
            let m = look(dir, shots, "utilities-menu")?;
            click_text(dir, &m, "Terminal")?
        }) {
            key(dir, "esc")?;
            key(dir, "cmd+shift+t")?;
        }
        std::thread::sleep(Duration::from_secs(6));
        super::type_text(dir, "bash /Volumes/AGENTSIM/recovery.sh\n")?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_secs(5));
            if seed_log(dir).contains("start") {
                say("recovery.sh runs");
                return Ok(());
            }
        }
        tries += 1;
        let _ = look(dir, shots, "terminal-failed")?;
        if tries >= 4 {
            bail!(
                "recovery.sh did not start after {tries} tries; screens are in {}",
                shots.display()
            );
        }
        say("recovery.sh did not start; trying Terminal again");
    }
}

/// Step 2b: recovery.sh erased the disk and started the installer.
fn wait_install_started(dir: &Path, shots: &Path) -> Result<()> {
    let t = Instant::now();
    loop {
        let log = seed_log(dir);
        if let Some(l) = log.lines().find(|l| l.contains("FAIL")) {
            let _ = look(dir, shots, "recovery-failed");
            bail!("recovery.sh: {l}");
        }
        if log.contains("installer:") || !vm::is_running(dir) {
            say("the installer runs");
            return Ok(());
        }
        if t.elapsed() > Duration::from_secs(900) {
            let _ = look(dir, shots, "installer-not-started");
            bail!("the installer did not start in 15 minutes; recovery.sh's log:\n{log}");
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// Step 3: the installer's restarts, up to SSH (the first-boot job turns it on).
fn wait_ssh_through_install(dir: &Path, cfg: &Config, shots: &Path) -> Result<()> {
    let t = Instant::now();
    let mut last_log = String::new();
    let mut last_shot = Instant::now() - Duration::from_secs(3600);
    let mut picker_since: Option<Instant> = None;
    loop {
        if t.elapsed() > Duration::from_secs(4 * 3600) {
            bail!(
                "no SSH 4 hours into the install; screens are in {}",
                shots.display()
            );
        }
        // recovery.sh's progress, while it runs
        let log = seed_log(dir);
        for l in log.lines().skip(last_log.lines().count()) {
            if l.contains("installer:") || l.contains("FAIL") {
                say(l);
            }
        }
        last_log = log;
        if guest::probe(cfg) {
            say(&format!(
                "SSH answers {} into the install",
                hms(t.elapsed().as_secs())
            ));
            return Ok(());
        }
        if last_shot.elapsed() > Duration::from_secs(60) && vm::is_running(dir) {
            last_shot = Instant::now();
            if let Ok(lines) = look(dir, shots, "installing") {
                if is_picker(&lines) {
                    // OpenCore's menu waiting: after a minute, boot its default
                    let since = *picker_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(50) {
                        say("OpenCore's menu waits: Return");
                        key(dir, "ret")?;
                        picker_since = None;
                    }
                } else {
                    picker_since = None;
                }
                if screen::contains_any(
                    &lines,
                    &["Select Your Country or Region", "Country or Region"],
                ) {
                    say("Setup Assistant is up; waiting for the first-boot job to turn SSH on");
                }
            }
        }
        if !vm::is_running(dir) {
            // a shutdown instead of a restart: start it again
            say("the VM stopped; starting it again");
            vm::start(dir, cfg, &vm::HostCtx::detect())?;
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}

/// Words on the buttons that move first-login screens on, in the order to try them.
const ONWARD: &[&str] = &[
    "Not Now",
    "Set Up Later",
    "Skip",
    "Don't Use",
    "Continue",
    "Agree",
    "Get Started",
    "Done",
    "OK",
];

/// Step 4: the user's desktop, with nothing left in front of it.
fn desktop(dir: &Path, cfg: &Config, shots: &Path) -> Result<()> {
    let t = Instant::now();
    loop {
        if t.elapsed() > Duration::from_secs(1800) {
            bail!(
                "no desktop 30 minutes after SSH; screens are in {}",
                shots.display()
            );
        }
        let probe = guest::run(
            cfg,
            "pgrep -qx Dock && echo dock; pgrep -qf 'Setup Assistant' && echo setup; pgrep -qx loginwindow && echo login",
            b"",
        )?;
        let out = String::from_utf8_lossy(&probe.stdout).to_string();
        let lines = look(dir, shots, "desktop")?;
        if out.contains("dock") && !out.contains("setup") {
            say(&format!(
                "the desktop is up ({:.0}s after SSH)",
                t.elapsed().as_secs_f64()
            ));
            return Ok(());
        }
        // click whatever moves a first-login screen on
        let mut clicked = false;
        for w in ONWARD {
            if click_text(dir, &lines, w)? {
                say(&format!("clicked \"{w}\""));
                clicked = true;
                break;
            }
        }
        if !clicked && screen::contains_any(&lines, &["Agree", "Terms and Conditions"]) {
            key(dir, "ret")?;
        }
        std::thread::sleep(Duration::from_secs(8));
    }
}

/// Step 5: the Mac's disk, OpenCore image and OVMF variables become the golden image.
fn make_golden(dir: &Path, cfg: &Config, macos: &str, secs: u64) -> Result<()> {
    let g = vm::golden_dir()?;
    if g.join("disk.qcow2").exists() {
        let old = g.with_file_name(format!("golden-{}", now()));
        say(&format!(
            "keeping the previous golden image as {}",
            old.display()
        ));
        std::fs::rename(&g, &old)?;
    }
    std::fs::create_dir_all(&g)?;
    let src = |f: &str| -> PathBuf {
        let p = Path::new(f);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            dir.join(p)
        }
    };
    for (from, to) in [
        (cfg.disk.as_str(), "disk.qcow2"),
        (cfg.opencore.as_str(), "opencore.qcow2"),
        (cfg.ovmf_vars.as_str(), "vars.qcow2"),
        (cfg.ovmf_code.as_str(), "OVMF_CODE.fd"),
    ] {
        std::fs::rename(src(from), g.join(to))
            .or_else(|_| std::fs::copy(src(from), g.join(to)).map(drop))
            .with_context(|| format!("moving {from} into {}", g.display()))?;
    }
    std::fs::copy(dir.join("password"), g.join("password"))?;
    let golden = Golden {
        macos: macos.to_string(),
        user: cfg.user.clone(),
        graphics_rom: cfg.graphics_rom.clone(),
        install_secs: secs,
    };
    std::fs::write(g.join("golden.json"), serde_json::to_vec_pretty(&golden)?)?;
    // the install's Mac now runs on the golden disk through an overlay, like any other
    let _ = std::fs::remove_file(dir.join("seed.img"));
    let st = Command::new(vm::qemu_img()?)
        .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
        .arg(g.join("disk.qcow2"))
        .arg(dir.join("disk.qcow2"))
        .status()?;
    if !st.success() {
        bail!("qemu-img could not make the install Mac's overlay");
    }
    for (f, base) in [
        ("opencore.qcow2", "opencore.qcow2"),
        ("vars.qcow2", "vars.qcow2"),
    ] {
        let _ = std::fs::remove_file(dir.join(f));
        Command::new(vm::qemu_img()?)
            .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
            .arg(g.join(base))
            .arg(dir.join(f))
            .status()?;
    }
    let mut c = cfg.clone();
    c.disk = "disk.qcow2".into();
    c.opencore = "opencore.qcow2".into();
    c.ovmf_vars = "vars.qcow2".into();
    c.ovmf_code = g.join("OVMF_CODE.fd").to_string_lossy().into_owned();
    c.seed = None;
    c.installer = None;
    c.display = Display::Reims;
    c.save(dir)?;
    let _ = std::fs::remove_dir_all(dir.join("reims"));
    say(&format!("golden image: {}", g.display()));
    Ok(())
}
