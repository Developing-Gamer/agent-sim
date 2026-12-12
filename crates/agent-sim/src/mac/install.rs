//! `agent-sim mac install`: macOS 26 from Apple's recovery image to a provisioned golden disk, with no clicks.
//!
//! 1. **Make.** reims-ctl downloads Apple's recovery image (reims-util) and makes the VM's OpenCore image (with Reims
//!    vGPU's kexts) and OVMF; agent-sim takes those files into a Mac of its own, its disk on SATA (the installer finds
//!    no disk on NVMe), OpenCore's menu on, and a small FAT volume, the seed, with agent-sim's scripts.
//! 2. **Recovery.** Boot, read the screen until Recovery's window shows, open Terminal from the menu and type one line:
//!    `bash /Volumes/AGENTSIM/recovery.sh`. It erases the disk and runs Apple's `startosinstall`, logging to the seed,
//!    which agent-sim reads from the host.
//! 3. **Install.** The installer restarts the VM a few times; agent-sim waits for Setup Assistant's first screen.
//! 4. **Recovery again.** The installer moved whatever was on the volume into "Previous Content", so the first-boot
//!    job goes in now: Recovery from OpenCore's menu, `recovery2.sh` puts a LaunchDaemon on the Data volume.
//! 5. **First boot.** The job makes the user, turns on Remote Login with agent-sim's key and passwordless sudo, marks
//!    Setup Assistant done, turns on automatic login and restarts; agent-sim waits for SSH.
//! 6. **Desktop.** The user's first-login screens: their keys written over SSH and one restart, then what is left
//!    clicked through by text or by place, until the user's Dock runs with no Setup Assistant.
//! 7. **Provision** (guest.rs), shut down, and keep the disk, OpenCore image and OVMF variables as a new golden
//!    generation (golden.rs).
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
    /// The installer finished: Setup Assistant is on screen.
    Installed,
    /// The second Recovery pass put the first-boot job on the Data volume.
    Seeded,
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
    if st.step < Step::Installed {
        let ssh = wait_installed(&dir, &cfg, &shots)?;
        st.reach(&dir, Step::Installed)?;
        if ssh {
            // the first-boot job ran from where recovery.sh left it
            st.reach(&dir, Step::Seeded)?;
        }
    }
    if st.step < Step::Seeded {
        second_recovery(&dir, &cfg, &shots)?;
        st.reach(&dir, Step::Seeded)?;
    }
    if st.step < Step::Ssh {
        wait_first_boot(&dir, &cfg, &shots)?;
        st.reach(&dir, Step::Ssh)?;
    }
    vm::start(&dir, &cfg, &ctx)?;
    // through OpenCore's menu, if it waits
    wait_first_boot(&dir, &cfg, &shots)?;
    // a display that sleeps shows black screendumps to the desktop step's reading
    let _ = guest::run(
        &cfg,
        "sudo -n pmset -a displaysleep 0 sleep 0 disksleep 0",
        b"",
    );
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
    // OpenCore's menu on, for five seconds a boot: the second Recovery pass picks its entry there
    opencore_picker(&rdir.join("opencore.qcow2"), true, 5)?;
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
        checkpoints: false,
        golden: None,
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
const RECOVERY2: &str = include_str!("recovery2.sh");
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
    put("recovery2.sh", RECOVERY2)?;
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
    seed_file(dir, "recovery.log")
}

/// A file on the seed, read from the host (empty when it is not there).
fn seed_file(dir: &Path, name: &str) -> String {
    Command::new("mtype")
        // macOS leaves the volume's geometry fields as mtools' checks don't expect
        .env("MTOOLS_SKIP_CHECK", "1")
        .args(["-i"])
        .arg(dir.join("seed.img"))
        .arg(format!("::{name}"))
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
    match screen::find(lines, text) {
        Some(l) => click_line(dir, l),
        None => Ok(false),
    }
}

fn click_line(dir: &Path, l: &screen::TextLine) -> Result<bool> {
    let img = grab(dir)?;
    let (x, y) = l.center();
    qmp(dir)?.click(x, y, img.width, img.height, "left", 1)?;
    Ok(true)
}

/// What OpenCore's boot menu shows: its entries, and no app's menu bar (Terminal's own text can name the installer).
fn is_picker(lines: &[screen::TextLine]) -> bool {
    let menu_bar = lines.iter().any(|l| {
        l.frame[1] < 30
            && ["File", "Edit", "Window", "Shell", "Help"].iter().any(|w| {
                screen::norm(&l.text)
                    .split(' ')
                    .any(|x| x == screen::norm(w))
            })
    });
    !menu_bar
        && screen::contains_any(
            lines,
            &[
                "OpenCore",
                "macOS Base System",
                "Reset NVRAM",
                "Toggle SIP",
                "macOS Installer",
                "Macintosh HD",
            ],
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

/// Step 3: the installer's restarts, up to Setup Assistant (or SSH, if the first-boot job survived the installer).
/// Returns whether SSH answers.
fn wait_installed(dir: &Path, cfg: &Config, shots: &Path) -> Result<bool> {
    let t = Instant::now();
    let mut last_log = String::new();
    let mut last_shot = Instant::now() - Duration::from_secs(3600);
    loop {
        if t.elapsed() > Duration::from_secs(4 * 3600) {
            bail!(
                "the installer did not finish in 4 hours; screens are in {}",
                shots.display()
            );
        }
        let log = seed_log(dir);
        for l in log.lines().skip(last_log.lines().count()) {
            if l.contains("installer:") || l.contains("FAIL") {
                say(l);
            }
        }
        last_log = log;
        if guest::probe(cfg) {
            return Ok(true);
        }
        if last_shot.elapsed() > Duration::from_secs(60) && vm::is_running(dir) {
            last_shot = Instant::now();
            if let Ok(lines) = look(dir, shots, "installing")
                && screen::contains_any(&lines, SETUP_ASSISTANT)
            {
                say(&format!(
                    "macOS is installed ({} in); Setup Assistant is up",
                    hms(t.elapsed().as_secs())
                ));
                return Ok(false);
            }
        }
        if !vm::is_running(dir) {
            say("the VM stopped; starting it again");
            vm::start(dir, cfg, &vm::HostCtx::detect())?;
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}

/// Text of the system Setup Assistant's first screens.
const SETUP_ASSISTANT: &[&str] = &[
    "Select Your Country or Region",
    "Country or Region",
    "Select Your Language",
];

/// Step 3b: the installer moves whatever was on the volume into "Previous Content", so the first-boot job goes in
/// now: restart into Recovery (the installer's, from OpenCore's menu), run recovery2.sh, and restart into macOS.
fn second_recovery(dir: &Path, cfg: &Config, shots: &Path) -> Result<()> {
    let ctx = vm::HostCtx::detect();
    for attempt in 1..=3 {
        // a log from an earlier pass would read as this one's
        let _ = Command::new("mdel")
            .env("MTOOLS_SKIP_CHECK", "1")
            .arg("-i")
            .arg(dir.join("seed.img"))
            .arg("::recovery2.log")
            .stderr(std::process::Stdio::null())
            .status();
        say("restarting into Recovery to put the first-boot job on the installed system");
        vm::stop(dir, Duration::from_secs(5), true)?;
        vm::start(dir, cfg, &ctx)?;
        boot_entry(dir, shots, "macOS Base System")?;
        let t = Instant::now();
        let mut lines = Vec::new();
        while t.elapsed() < Duration::from_secs(600) {
            std::thread::sleep(Duration::from_secs(5));
            lines = look(dir, shots, "recovery2")?;
            if screen::contains_any(&lines, &["Reinstall macOS", "Disk Utility"]) {
                break;
            }
        }
        if !(click_text(dir, &lines, "Utilities")? && {
            std::thread::sleep(Duration::from_secs(2));
            let m = look(dir, shots, "utilities-menu")?;
            click_text(dir, &m, "Terminal")?
        }) {
            say(&format!(
                "Recovery's menu did not answer (attempt {attempt})"
            ));
            continue;
        }
        std::thread::sleep(Duration::from_secs(6));
        super::type_text(dir, "bash /Volumes/AGENTSIM/recovery2.sh\n")?;
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(500));
            let log = seed_file(dir, "recovery2.log");
            if let Some(l) = log.lines().find(|l| l.contains("FAIL")) {
                bail!("recovery2.sh: {l}");
            }
            if log.contains("restarting") {
                say("first-boot job in place; restarting into macOS");
                // the menu now defaults to Recovery (the last boot): pick the installed system
                boot_entry(dir, shots, "Macintosh HD")?;
                return Ok(());
            }
        }
        say(&format!("recovery2.sh did not finish (attempt {attempt})"));
    }
    bail!(
        "the second Recovery pass failed three times; screens are in {}",
        shots.display()
    )
}

/// Step 3c: macOS's first boot with the job: it makes the user, turns SSH on and restarts once.
fn wait_first_boot(dir: &Path, cfg: &Config, shots: &Path) -> Result<()> {
    let t = Instant::now();
    let mut last_shot = Instant::now();
    loop {
        if guest::probe(cfg) {
            say(&format!(
                "SSH answers ({:.0}s after the restart)",
                t.elapsed().as_secs_f64()
            ));
            return Ok(());
        }
        if t.elapsed() > Duration::from_secs(1800) {
            bail!(
                "no SSH 30 minutes after the first boot; screens are in {}",
                shots.display()
            );
        }
        if last_shot.elapsed() > Duration::from_secs(30) {
            last_shot = Instant::now();
            if let Ok(lines) = look(dir, shots, "first-boot")
                && is_picker(&lines)
            {
                boot_entry(dir, shots, "Macintosh HD")?;
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// Waits for OpenCore's menu and boots the entry whose label reads `want`, moving the highlight with the arrow keys
/// (the first key also stops the menu's countdown).
fn boot_entry(dir: &Path, shots: &Path, want: &str) -> Result<()> {
    let t = Instant::now();
    loop {
        if t.elapsed() > Duration::from_secs(120) {
            let _ = look(dir, shots, "no-menu");
            bail!("OpenCore's menu did not show \"{want}\" in 2 minutes");
        }
        // the VM restarting closes QMP for a moment
        let Ok(img) = grab(dir) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let lines = screen::ocr(&img, dir)?;
        let Some(target) = screen::find(&lines, want) else {
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };
        let row = target.frame[1] as i64;
        let mut entries: Vec<&screen::TextLine> = lines
            .iter()
            .filter(|l| (l.frame[1] as i64 - row).abs() <= 12)
            .collect();
        entries.sort_by_key(|l| l.frame[0]);
        let want_at = entries
            .iter()
            .position(|l| l.reference == target.reference)
            .unwrap_or(0);
        let selected = entries.iter().position(|l| highlighted(&img, l));
        match selected {
            Some(i) if i == want_at => {
                key(dir, "ret")?;
                say(&format!("booting \"{want}\" from OpenCore's menu"));
                return Ok(());
            }
            Some(i) if i > want_at => key(dir, "left")?,
            Some(_) => key(dir, "right")?,
            // nothing highlighted read: a key shows the highlight and stops the countdown
            None => key(dir, "left")?,
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Whether OpenCore's menu highlights the entry labelled by `l`: its tile (about 144 pixels square, above the label)
/// is drawn grey where the others are black.
fn highlighted(img: &screen::Image, l: &screen::TextLine) -> bool {
    let (cx, _) = l.center();
    let y = l.frame[1] as f64;
    let px = |x: f64, y: f64| -> u32 {
        let (x, y) = (
            x.clamp(0.0, img.width as f64 - 1.0) as usize,
            y.clamp(0.0, img.height as f64 - 1.0) as usize,
        );
        let p = (y * img.width as usize + x) * 3;
        (img.rgb[p] as u32 + img.rgb[p + 1] as u32 + img.rgb[p + 2] as u32) / 3
    };
    // the tile's corners, which hold no icon
    let corners = [
        (cx - 64.0, y - 146.0),
        (cx + 64.0, y - 146.0),
        (cx - 64.0, y - 14.0),
        (cx + 64.0, y - 14.0),
    ];
    corners.iter().filter(|(x, y)| px(*x, *y) > 40).count() >= 3
}

/// Turns OpenCore's menu on or off in an OpenCore image (qcow2): `Misc > Boot > ShowPicker` and `Timeout` in
/// `EFI/OC/config.plist`, edited with mtools in a raw copy of the image.
pub fn opencore_picker(image: &Path, show: bool, timeout: u32) -> Result<()> {
    let img = vm::qemu_img()?;
    let raw = image.with_extension("raw");
    let st = Command::new(&img)
        .args(["convert", "-q", "-O", "raw"])
        .arg(image)
        .arg(&raw)
        .status()?;
    if !st.success() {
        bail!("qemu-img could not read {}", image.display());
    }
    let result = (|| -> Result<()> {
        // the first partition's start, from the GPT's first entry (LBA 2)
        let mut f = std::fs::File::open(&raw)?;
        let mut b = [0u8; 8];
        use std::io::{Read, Seek, SeekFrom};
        f.seek(SeekFrom::Start(1024 + 32))?;
        f.read_exact(&mut b)?;
        let start = u64::from_le_bytes(b) * 512;
        let vol = format!("{}@@{start}", raw.display());
        let out = Command::new("mtype")
            .env("MTOOLS_SKIP_CHECK", "1")
            .args(["-i", &vol, "::/EFI/OC/config.plist"])
            .output()?;
        if !out.status.success() {
            bail!("no EFI/OC/config.plist in {}", image.display());
        }
        let mut v: plist::Value = plist::from_bytes(&out.stdout)?;
        let boot = v
            .as_dictionary_mut()
            .and_then(|d| d.get_mut("Misc"))
            .and_then(|m| m.as_dictionary_mut())
            .and_then(|m| m.get_mut("Boot"))
            .and_then(|b| b.as_dictionary_mut())
            .context("config.plist has no Misc > Boot")?;
        boot.insert("ShowPicker".into(), plist::Value::Boolean(show));
        boot.insert("Timeout".into(), plist::Value::Integer(timeout.into()));
        let edited = raw.with_extension("plist");
        plist::to_file_xml(&edited, &v)?;
        let st = Command::new("mcopy")
            .env("MTOOLS_SKIP_CHECK", "1")
            .args(["-o", "-i", &vol])
            .arg(&edited)
            .arg("::/EFI/OC/config.plist")
            .status()?;
        let _ = std::fs::remove_file(&edited);
        if !st.success() {
            bail!("mcopy could not write config.plist");
        }
        let st = Command::new(&img)
            .args(["convert", "-q", "-O", "qcow2"])
            .arg(&raw)
            .arg(image)
            .status()?;
        if !st.success() {
            bail!("qemu-img could not write {}", image.display());
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&raw);
    result
}

/// Words on the buttons that move first-login screens on, in the order to try them.
const ONWARD: &[&str] = &[
    "Sign in Later in Settings",
    "Not Now",
    "Set Up Later",
    "Skip",
    "Don't Use",
    // the Apple Account screen: Set Up Later is in this menu, and its Continue stays greyed
    "Other Sign-In Options",
    "Continue",
    "Agree",
    "Get Started",
    "Done",
    "OK",
];

const SKIP_SETUP: &str = include_str!("skip-setup.sh");

/// Step 4: the user's desktop, with nothing left in front of it. The user's first-login screens are marked seen over
/// SSH and macOS restarts once (automatic login then lands on the desktop); anything still shown after that is
/// clicked through by its button's text.
fn desktop(dir: &Path, cfg: &Config, shots: &Path) -> Result<()> {
    let marker = dir.join("setup-skipped");
    if !marker.exists() {
        guest::run_ok(
            cfg,
            &format!("sudo -n env AGENT_SIM_USER={} bash -s", cfg.user),
            SKIP_SETUP.as_bytes(),
        )?;
        std::fs::write(&marker, b"")?;
        say("first-login screens marked seen; restarting into the desktop");
        let _ = guest::run(cfg, "sudo -n shutdown -r now", b"");
        std::thread::sleep(Duration::from_secs(20));
        wait_first_boot(dir, cfg, shots)?;
    }
    let t = Instant::now();
    // a blank screen that does not change: Setup Assistant finished its part and left nothing up (seen after the
    // system's Terms); a restart moves on to the user's login
    let mut blank_since: Option<Instant> = None;
    let mut restarts = 0;
    loop {
        if t.elapsed() > Duration::from_secs(1800) {
            bail!(
                "no desktop 30 minutes after SSH; screens are in {}",
                shots.display()
            );
        }
        if !guest::probe(cfg) {
            std::thread::sleep(Duration::from_secs(5));
            let lines = look(dir, shots, "desktop").unwrap_or_default();
            if is_picker(&lines) {
                boot_entry(dir, shots, "Macintosh HD")?;
            }
            continue;
        }
        let probe = guest::run(
            cfg,
            "[ \"$(stat -f %Su /dev/console)\" = \"$USER\" ] && echo console; pgrep -qx Dock && echo dock; \
             pgrep -qx 'Setup Assistant' && echo setup; \
             ioreg -n Root -d1 | grep 'CGSSessionScreenIsLocked\"=Yes' >/dev/null && echo locked; \
             [ \"$(stat -f %Su /dev/console)\" = root ] && echo loginwindow",
            b"",
        )?;
        let out = String::from_utf8_lossy(&probe.stdout).to_string();
        if out.contains("console")
            && out.contains("dock")
            && !out.contains("setup")
            && !out.contains("locked")
        {
            say(&format!(
                "the desktop is up ({:.0}s after SSH)",
                t.elapsed().as_secs_f64()
            ));
            let _ = look(dir, shots, "desktop");
            return Ok(());
        }
        // a display asleep shows black: user activity wakes it (a pointer move does not always)
        let _ = guest::run(cfg, "caffeinate -u -t 2", b"");
        let Ok(lines) = look(dir, shots, "desktop") else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        if lines.is_empty() && !out.contains("locked") {
            let since = *blank_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(180) && restarts < 3 {
                restarts += 1;
                say("the screen stayed blank for 3 minutes; restarting macOS");
                let _ = guest::run(cfg, "sudo -n shutdown -r now", b"");
                std::thread::sleep(Duration::from_secs(20));
                wait_first_boot(dir, cfg, shots)?;
                blank_since = None;
                continue;
            }
        } else {
            blank_since = None;
        }
        // the screen locked while the display slept, or the login window waits (automatic login does not always
        // take after a restart): the user's password, into the field that has the keyboard's focus
        if out.contains("locked") || (out.contains("loginwindow") && !out.contains("setup")) {
            let pw = std::fs::read_to_string(dir.join("password")).unwrap_or_default();
            let _ = click_text(dir, &lines, "Enter Password");
            super::type_text(dir, &format!("{}\n", pw.trim_end()))?;
            say("typed the password at the lock screen or login window");
            std::thread::sleep(Duration::from_secs(8));
            continue;
        }
        // screens that need a choice before their forward button: the age range (an adult's Mac)
        if screen::contains_any(&lines, &["Age Range"]) && click_text(dir, &lines, "18 or older")? {
            say("chose \"18 or older\"");
            std::thread::sleep(Duration::from_secs(1));
        }
        let mut clicked = false;
        for w in ONWARD {
            // a button's label is a line of its own: "Agree" inside the licence's text is not the button
            let Some(l) = lines
                .iter()
                .find(|l| screen::norm(&l.text) == screen::norm(w))
            else {
                continue;
            };
            if click_line(dir, l)? {
                say(&format!("clicked \"{w}\""));
                clicked = true;
                break;
            }
        }
        if !clicked && out.contains("setup") {
            // a button OCR could not read (dark on light grey over a grey bar): Setup Assistant's panel is 800 by 600
            // points, centred, with its forward button (Continue, Agree) at the bottom right; on the Apple Account
            // screen the way on is the bottom-left button (Other Sign-In Options, then Set Up Later)
            let img = grab(dir)?;
            // and on FileVault's offer the left one is Not Now (its forward button turns encryption on)
            let left = screen::contains_any(&lines, &["Apple Account"])
                || (screen::contains_any(&lines, &["FileVault"])
                    && !screen::contains_any(&lines, &["Recovery Key"]));
            let dx = if left { -290.0 } else { 316.0 };
            let (x, y) = (img.width as f64 / 2.0 + dx, img.height as f64 / 2.0 + 262.0);
            qmp(dir)?.click(x, y, img.width, img.height, "left", 1)?;
            say(&format!(
                "clicked Setup Assistant's forward button at ({x:.0},{y:.0})"
            ));
        }
        std::thread::sleep(Duration::from_secs(8));
    }
}

/// Step 8: the Mac's disk, OpenCore image and OVMF variables become a new golden generation (golden.rs), and
/// `current` points at it. Generations already there are not touched: Macs stand on them.
fn make_golden(dir: &Path, cfg: &Config, macos: &str, secs: u64) -> Result<()> {
    let root = super::golden::root()?;
    let name = super::golden::generation_name(macos, now());
    let g = root.join(&name);
    if g.exists() {
        bail!("{} exists already", g.display());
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
    // no menu on the golden image: Macs boot straight into macOS
    opencore_picker(&g.join("opencore.qcow2"), false, 5)?;
    let golden = Golden {
        macos: macos.to_string(),
        user: cfg.user.clone(),
        graphics_rom: cfg.graphics_rom.clone(),
        install_secs: secs,
    };
    std::fs::write(g.join("golden.json"), serde_json::to_vec_pretty(&golden)?)?;
    super::golden::publish_in(&root, &name)?;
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
    c.golden = Some(g.to_string_lossy().into_owned());
    c.display = Display::Reims;
    c.save(dir)?;
    let _ = std::fs::remove_dir_all(dir.join("reims"));
    say(&format!("golden image: {}", g.display()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, x: u32, y: u32) -> screen::TextLine {
        screen::TextLine {
            reference: String::new(),
            text: text.into(),
            frame: [x, y, 120, 14],
            conf: 90.0,
        }
    }

    #[test]
    fn opencore_menu_is_told_from_terminal_text() {
        let menu = [
            line("macOS Base System", 680, 604),
            line("Macintosh HD", 840, 604),
            line("Reset NVRAM", 1150, 604),
        ];
        assert!(is_picker(&menu));
        // Recovery's Terminal printing the installer's name, under its menu bar
        let terminal = [
            line("Terminal", 54, 8),
            line("Shell", 130, 8),
            line("installing with /Install macOS Tahoe.app", 50, 150),
            line("Macintosh HD", 50, 170),
        ];
        assert!(!is_picker(&terminal));
    }

    #[test]
    fn the_highlighted_tile_is_the_grey_one() {
        // a black screen with a grey tile above the second label
        let (w, h) = (400u32, 300u32);
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        let label = line("Macintosh HD", 240, 200);
        let (cx, _) = label.center();
        for y in 50..195u32 {
            for x in (cx as u32 - 70)..(cx as u32 + 70) {
                let p = ((y * w + x) * 3) as usize;
                rgb[p..p + 3].copy_from_slice(&[90, 90, 90]);
            }
        }
        let img = screen::Image {
            width: w,
            height: h,
            rgb,
        };
        assert!(highlighted(&img, &label));
        assert!(!highlighted(&img, &line("macOS Base System", 60, 200)));
    }
}
