//! A phone as the CLI drives it: its screen geometry, its processes, x86Sim's own command line, and agent-sim's
//! scripts.

use crate::device::Device;
use crate::hook::Answers;
use anyhow::{Context, Result, bail};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// The phone's settings from its sim.env (screen size, scale, name...).
pub fn sim_env(dev: &Device) -> Result<HashMap<String, String>> {
    let text = std::fs::read_to_string(dev.dir.join("sim.env"))
        .with_context(|| format!("reading {}/sim.env", dev.dir.display()))?;
    Ok(text
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect())
}

/// The screen in points (what apps and the accessibility tree use).
#[derive(Debug, Clone, Copy)]
pub struct Screen {
    pub width: f64,
    pub height: f64,
}

impl Screen {
    pub fn of(dev: &Device) -> Result<Self> {
        let env = sim_env(dev)?;
        let num = |k: &str| -> Result<f64> {
            env.get(k)
                .with_context(|| format!("sim.env has no {k}"))?
                .parse::<f64>()
                .with_context(|| format!("sim.env's {k} is not a number"))
        };
        let scale = num("SIMULATOR_MAINSCREEN_SCALE")?.max(1.0);
        Ok(Self {
            width: num("SIMULATOR_MAINSCREEN_WIDTH")? / scale,
            height: num("SIMULATOR_MAINSCREEN_HEIGHT")? / scale,
        })
    }

    /// A point in screen points as simhid's 0..1 coordinates.
    pub fn unit(&self, x: f64, y: f64) -> (f64, f64) {
        (x / self.width, y / self.height)
    }
}

/// The device's name as its processes see it (SIMULATOR_DEVICE_NAME).
pub fn device_name(dev: &Device) -> Result<String> {
    sim_env(dev)?
        .remove("SIMULATOR_DEVICE_NAME")
        .context("sim.env has no SIMULATOR_DEVICE_NAME")
}

/// The device's data directory as the host sees it.
pub fn data_dir(dev: &Device) -> PathBuf {
    dev.dir.join("data")
}

/// Linux pids of this phone's processes for which `pick` holds, given each process's Darling pid (the pid the
/// phone itself uses) and the basename of its executable.
pub fn processes(dev: &Device, pick: impl Fn(u32, &str) -> bool) -> Result<Vec<u32>> {
    Ok(process_ids(dev, pick)?
        .into_iter()
        .map(|(l, _)| l)
        .collect())
}

/// The Linux pids that can be this phone's: those in its unit's cgroup, or every process of the machine for a phone
/// that was not started by scripts/phone.sh.
fn candidates(dev: &Device) -> Result<Vec<u32>> {
    if let Ok(procs) = std::fs::read_to_string(dev.cgroup().join("cgroup.procs")) {
        return Ok(procs.lines().filter_map(|l| l.parse().ok()).collect());
    }
    Ok(std::fs::read_dir("/proc")?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect())
}

/// The pid inside the phone of a Linux process: the last of its `NSpid:` line (the Linux pid, then the pid in
/// Darling's namespace).
fn inner_pid(pid: u32) -> Option<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("NSpid:"))?
        .split_whitespace()
        .last()?
        .parse()
        .ok()
}

/// Like processes, with each one's Darling pid: (Linux pid, Darling pid).
pub fn process_ids(dev: &Device, pick: impl Fn(u32, &str) -> bool) -> Result<Vec<(u32, u32)>> {
    let name = device_name(dev)?;
    let want = format!("SIMULATOR_DEVICE_NAME={name}");
    let mut out = Vec::new();
    for pid in candidates(dev)? {
        let base = PathBuf::from(format!("/proc/{pid}"));
        let Some(inner) = inner_pid(pid) else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(base.join("cmdline")) else {
            continue;
        };
        let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
        let argv0 = String::from_utf8_lossy(argv0);
        let exe = argv0.rsplit('/').next().unwrap_or_default();
        if !pick(inner, exe) {
            continue;
        }
        let Ok(environ) = std::fs::read(base.join("environ")) else {
            continue;
        };
        if environ.split(|b| *b == 0).any(|v| v == want.as_bytes()) {
            out.push((pid, inner));
        }
    }
    Ok(out)
}

/// The processes of the app `bundle`, as process_ids gives them: one, or none when it does not run (two for a moment, when
/// it starts again while the last one is still ending). launchd calls an app's job `UIKitApplication:<bundle id>[..]` and
/// tells each process its job's name, from before the app itself is loaded.
pub fn app_processes(dev: &Device, bundle: &str) -> Vec<(u32, u32)> {
    let (Ok(name), Ok(pids)) = (device_name(dev), candidates(dev)) else {
        return Vec::new();
    };
    let phone = format!("SIMULATOR_DEVICE_NAME={name}");
    let job = format!("XPC_SERVICE_NAME=UIKitApplication:{bundle}[");
    let is_app = |pid: &u32| {
        let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let has = |what: &dyn Fn(&[u8]) -> bool| environ.split(|b| *b == 0).any(what);
        has(&|v| v.starts_with(job.as_bytes())) && has(&|v| v == phone.as_bytes())
    };
    let ids = |pid: u32| Some((pid, inner_pid(pid)?));
    pids.into_iter().filter(is_app).filter_map(ids).collect()
}

pub fn app_process(dev: &Device, bundle: &str) -> Option<(u32, u32)> {
    app_processes(dev, bundle).first().copied()
}

/// Whether a Linux process still runs (one that ended and was not reaped yet does not).
pub fn runs(pid: u32) -> bool {
    // "pid (name) state ...": the name can hold spaces and parentheses
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        s.rsplit(") ")
            .next()
            .is_some_and(|rest| !rest.starts_with(['Z', 'X']))
    })
}

/// How long to sleep before looking again for an answer that has not come after `waited`: most come within
/// milliseconds, the late ones after a second or more.
pub fn poll_pause(waited: Duration) -> Duration {
    Duration::from_millis(match waited.as_millis() {
        0..100 => 1,
        100..1000 => 5,
        _ => 20,
    })
}

/// Asks a phone process to read a request from agent-sim's hook (SIGUSR2). `inner` is its pid inside the phone. Only
/// once the hook has set up its handler, which it marks with `hooked-<inner>` in `dir`: until then SIGUSR2 would
/// end the process (an app or WebContent process still starting).
pub fn ask_hook(dir: &Path, linux: u32, inner: u32) -> Result<()> {
    if !dir.join(format!("hooked-{inner}")).exists() {
        bail!("process {inner} is still starting");
    }
    signal(linux, libc::SIGUSR2)
}

pub fn signal(pid: u32, sig: i32) -> Result<()> {
    // SAFETY: kill(2) with a pid we just read from /proc and a valid signal number; no memory is shared.
    #[allow(unsafe_code)]
    let r = unsafe { libc::kill(pid as libc::pid_t, sig) };
    if r != 0 {
        bail!("signalling pid {pid}: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Ends a process group (a test run started with its own group) and everything in it.
pub fn kill_group(pgid: u32) {
    // SAFETY: kill(2) on a process group we started; a negative pid names the group. No memory is shared.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(-(pgid as libc::pid_t), libc::SIGKILL);
    }
}

/// agent-sim's home: `$AGENT_SIM_HOME`, else `~/.local/share/agent-sim`.
pub fn home() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("AGENT_SIM_HOME") {
        return Ok(PathBuf::from(d));
    }
    let h = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(h).join(".local/share/agent-sim"))
}

/// The x86Sim release new setups install, and the newest one agent-sim can run (scripts/x86sim-version.sh says why).
const X86SIM_DEFAULT: &str = "0.8.1";

/// A release's numbers (`0.8.1`), None when it is not one agent-sim can run.
fn supported_release(ver: &str) -> Option<[u32; 3]> {
    let numbers = |v: &str| {
        let n: Option<Vec<u32>> = v.split('.').map(|n| n.parse().ok()).collect();
        <[u32; 3]>::try_from(n?).ok()
    };
    numbers(ver).filter(|v| Some(*v) <= numbers(X86SIM_DEFAULT))
}

/// x86Sim's launcher (the unpacked AppImage's AppRun): `$X86SIM_VERSION`'s, else the default release's, else the
/// newest older release installed. A machine set up before the default moved keeps working on what it has until
/// `agent-sim setup` runs again.
pub fn x86sim() -> Result<PathBuf> {
    // set but empty counts as not set, as in the scripts
    let wanted = std::env::var("X86SIM_VERSION")
        .ok()
        .filter(|v| !v.is_empty());
    find_x86sim(&home()?, wanted.as_deref())
}

fn find_x86sim(home: &Path, wanted: Option<&str>) -> Result<PathBuf> {
    let app = |ver: &str| home.join(format!("x86sim-{ver}/AppRun"));
    if let Some(ver) = wanted {
        if supported_release(ver).is_none() {
            bail!(
                "agent-sim cannot run x86Sim {ver} (set in X86SIM_VERSION). It runs {X86SIM_DEFAULT}, with fixes from \
                 later releases added; unset X86SIM_VERSION to use it."
            );
        }
        let p = app(ver);
        if !p.is_file() {
            bail!(
                "x86Sim {ver} is not installed at {} (run agent-sim setup)",
                p.display()
            );
        }
        return Ok(p);
    }
    let p = app(X86SIM_DEFAULT);
    if p.is_file() {
        return Ok(p);
    }
    let newest = std::fs::read_dir(home)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let ver = supported_release(name.strip_prefix("x86sim-")?)?;
            e.path()
                .join("AppRun")
                .is_file()
                .then_some((ver, e.path().join("AppRun")))
        })
        .max_by(|a, b| a.0.cmp(&b.0));
    match newest {
        Some((_, p)) => Ok(p),
        None => bail!(
            "x86Sim is not installed in {} (run agent-sim setup)",
            home.display()
        ),
    }
}

/// Runs `x86sim ARGS...` against this phone.
pub fn x86sim_run(dev: &Device, args: &[&str]) -> Result<Output> {
    x86sim_command(dev, args)?
        .output()
        .context("running x86sim")
}

/// `x86sim ARGS...` against this phone, not yet started (to stream its output or wait on it).
pub fn x86sim_command(dev: &Device, args: &[&str]) -> Result<Command> {
    let ring = dev.ring_path().ok();
    let mut cmd = Command::new(x86sim()?);
    cmd.arg("x86sim")
        .args(args)
        .env("X86SIM_DEVICE", &dev.dir)
        .current_dir(crate::device::data_dir()?);
    if let Some(r) = ring {
        cmd.env("SIMFB_RING_LINUX", r);
    }
    if let Some(v) = app_aot(args) {
        cmd.env("X86SIM_APP_AOT", v);
    }
    Ok(cmd)
}

/// x86Sim's `X86SIM_APP_AOT` for the commands that install or uninstall an app (`test` installs the app and the test
/// runner): "0" unless the caller sets it. x86Sim would translate an installed app's own code ahead of time into the
/// shared pre-translated image, and rebuild the image after an uninstall (20 to 64 s an install, 14 to 16 s an
/// uninstall, measured with a one-screen app). Without it an install takes 2 to 3 s and an uninstall half a second; the
/// app translates its own code as it runs, and iOS's code comes from the image.
fn app_aot(args: &[&str]) -> Option<&'static str> {
    let installs = matches!(args.first(), Some(&"install" | &"uninstall" | &"test"));
    (installs && std::env::var_os("X86SIM_APP_AOT").is_none()).then_some("0")
}

/// Whether the caller wants an app translated ahead of its first launch, which x86Sim's own command does as it installs
/// one (it takes an empty X86SIM_APP_AOT for its default, which is to translate).
pub fn translates_installs() -> bool {
    std::env::var("X86SIM_APP_AOT").is_ok_and(|v| v.is_empty() || v == "1")
}

/// Like x86sim_run, but fails with x86Sim's own message when it fails.
pub fn x86sim_ok(dev: &Device, args: &[&str]) -> Result<String> {
    x86sim_check(args, x86sim_run(dev, args)?).map_err(|e| hung_hint(dev, e))
}

/// How long SpringBoard may stay silent before the phone counts as hung. It answers in milliseconds when it is well
/// and in seconds while a boot keeps every core busy.
const HUNG_AFTER: Duration = Duration::from_secs(8);

/// Whether SpringBoard answers a request through agent-sim's hook. `Some(false)` is a phone whose processes exist
/// but which does not respond (issue #6: after rapid relaunches SpringBoard stopped answering while `status` kept
/// saying running); `None` is a phone that cannot be asked (hooks not loaded, or SpringBoard still starting).
pub fn springboard_answers(dev: &Device) -> Option<bool> {
    let (linux, inner) = *process_ids(dev, |_, exe| exe == "SpringBoard")
        .ok()?
        .first()?;
    let dir = data_dir(dev).join("tmp/agent-sim");
    let file = dir.join("ax-springboard.json");
    let _ = std::fs::remove_file(&file);
    ask_hook(&dir, linux, inner).ok()?;
    let start = Instant::now();
    while start.elapsed() < HUNG_AFTER {
        if file.exists() {
            return Some(true);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Some(false)
}

/// The phone's touch and key input, which waits for the watchdog when backboardd has stopped serving it.
pub fn hid(dev: &Device) -> crate::input::Hid {
    let unit = format!("agent-sim-watch-{}", dev.name());
    let watched = move || {
        // (with AGENT_SIM_WATCH=0 the unit only pauses the phone and brings nothing back)
        Command::new("systemctl")
            .args(["--user", "show", "-p", "ActiveState,Environment", &unit])
            .output()
            .is_ok_and(|o| {
                let s = String::from_utf8_lossy(&o.stdout);
                s.contains("ActiveState=active") && !s.contains("AGENT_SIM_WATCH=0")
            })
    };
    let (dev, apps) = (dev.clone(), OnceCell::new());
    crate::input::Hid::new(dev.hid_socket())
        .with_watchdog(dev.healing_marker(), watched)
        .telling_apps(move |held| {
            if let Some(apps) = apps.get_or_init(|| Answers::open(&dev).ok()) {
                apps.key_held(held);
            }
        })
}

/// Whether the phone's touch socket (simhid, served by backboardd) takes a connection.
pub fn touch_answers(dev: &Device) -> bool {
    connect_now(&dev.hid_socket()).is_ok()
}

/// Connects to a Unix socket without ever blocking: a backboardd that stopped accepting but keeps its socket fills the
/// accept queue, where a blocking connect would wait for good.
#[cfg(target_os = "linux")]
fn connect_now(path: &Path) -> std::io::Result<UnixStream> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: a zeroed sockaddr_un is valid; the path is copied in bounds (checked) and NUL-terminated by the zeroing;
    // the descriptor is a socket this function just made and owns.
    #[allow(unsafe_code)]
    unsafe {
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        if bytes.len() >= addr.sun_path.len() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (d, s) in addr.sun_path.iter_mut().zip(bytes) {
            *d = *s as libc::c_char;
        }
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        // A full accept queue gives EAGAIN at once instead of waiting.
        if libc::connect(
            fd.as_raw_fd(),
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd.into())
    }
}

#[cfg(not(target_os = "linux"))]
fn connect_now(path: &Path) -> std::io::Result<UnixStream> {
    UnixStream::connect(path)
}

/// How long simhid gets to say how the phone is turned. It answers in a few milliseconds; a phone kept busy by a boot
/// or by other phones takes longer.
const ORIENTATION_WAIT: Duration = Duration::from_secs(2);

/// Gives simhid an orientation command (`orientation` alone to ask, `orientation landscapeLeft`, `rotate left`) and
/// returns how the phone is turned after it. simhid answers in a file, `orientation` in the phone's data directory,
/// which it writes anew after each command (beside it, then renamed over it). What the file says without asking is
/// not enough: a UI test turns the phone without telling simhid.
pub fn orientation(dev: &Device, command: &str) -> Result<String> {
    let file = data_dir(dev).join("orientation");
    // each answer is a new file: its inode is never the one of the file it replaces
    let stamp = || {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&file)
            .ok()
            .map(|m| (m.ino(), m.mtime(), m.mtime_nsec()))
    };
    let before = stamp();
    let mut sock = connect_now(&dev.hid_socket()).with_context(|| {
        format!(
            "connecting to {} (the phone's touch input, served by backboardd)",
            dev.hid_socket().display()
        )
    })?;
    sock.write_all(format!("{command}\n").as_bytes())
        .context("asking the phone's touch input how it is turned")?;
    let start = Instant::now();
    loop {
        let now = stamp();
        if now.is_some() && now != before {
            return Ok(std::fs::read_to_string(&file)?.trim().to_string());
        }
        if start.elapsed() > ORIENTATION_WAIT {
            bail!("the phone did not say how it is turned (is it busy or hung?)");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// What to do about a phone that does not answer.
pub const HUNG_FIX: &str = "`agent-sim up` restarts it (about 30 s)";

/// A request that timed out on a phone whose SpringBoard is silent too: say the phone is hung.
pub fn hung_hint(dev: &Device, e: anyhow::Error) -> anyhow::Error {
    let msg = format!("{e:#}");
    if msg.contains("no answer in") && springboard_answers(dev) == Some(false) {
        return anyhow::anyhow!(
            "{msg}; the phone is hung (SpringBoard does not answer): {HUNG_FIX}"
        );
    }
    e
}

fn x86sim_check(args: &[&str], out: Output) -> Result<String> {
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .chain(text.lines())
            .rfind(|l| !l.trim().is_empty());
        bail!("x86sim {}: {}", args.join(" "), msg.unwrap_or("failed"));
    }
    Ok(text)
}

/// agent-sim's scripts directory: `$AGENT_SIM_SCRIPTS`, next to the binary in a checkout (target/release/..), or
/// installed under agent-sim's home.
pub fn scripts() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("AGENT_SIM_SCRIPTS") {
        return Ok(PathBuf::from(d));
    }
    let exe = std::env::current_exe()?;
    for up in exe.ancestors().skip(1).take(4) {
        if up.join("scripts/phone.sh").is_file() {
            return Ok(up.join("scripts"));
        }
    }
    let installed = home()?.join("src/scripts");
    if installed.join("phone.sh").is_file() {
        return Ok(installed);
    }
    bail!("agent-sim's scripts are not found; set AGENT_SIM_SCRIPTS")
}

/// Rewrites the per-program environment x86Sim applies as each phone process starts (phone.sh penv), so an app
/// installed after the phone booted gets its own code cache too. Best effort: quiet, and a failure only leaves the
/// app on the shared one.
pub fn refresh_penv(dev: &Device) {
    quietly("penv", dev);
}

/// Turns app accessibility back on after a test run (phone.sh accessibility): a UI test leaves it off, and every
/// `snapshot` would then be empty until the phone's next boot. Best effort, as above.
pub fn after_tests(dev: &Device) {
    if is_running(dev) {
        quietly("accessibility", dev);
    }
}

fn quietly(action: &str, dev: &Device) {
    if let Ok(dir) = scripts() {
        let _ = Command::new(dir.join("phone.sh"))
            .args([action, &dev.name()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Runs a script from agent-sim's scripts directory, passing its output through.
pub fn script(name: &str, args: &[&str], env: &[(&str, &str)]) -> Result<()> {
    let path = scripts()?.join(name);
    let mut cmd = Command::new(&path);
    // phone.sh runs this same program as the phone's watchdog, setup-vm.sh downloads the runtime with it
    if let Ok(exe) = std::env::current_exe() {
        cmd.env("AGENT_SIM_EXE", exe);
    }
    let status = cmd
        .args(args)
        .envs(env.iter().copied())
        .status()
        .with_context(|| format!("running {}", path.display()))?;
    if !status.success() {
        bail!("{name} {} failed", args.join(" "));
    }
    Ok(())
}

/// The device name to use: the given one, else `$AGENT_SIM_DEVICE`, else `p` (setup-vm.sh's phone).
pub fn pick_device(name: Option<&str>) -> String {
    name.map(str::to_string)
        .or_else(|| std::env::var("AGENT_SIM_DEVICE").ok())
        .unwrap_or_else(|| "p".into())
}

/// Whether a phone is up, on its way there, down, or down without having been stopped.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Health {
    Running,
    /// its unit started less than a minute ago and its home screen's process is not there yet
    Starting,
    Stopped,
    /// Darling's server exited while the phone ran: every process left freezes or goes, and no frame is drawn
    Crashed,
}

/// How long after its start a phone counts as starting while a part of it is missing.
const BOOT: Duration = Duration::from_secs(60);

/// Whether the device's Darling server runs (`darlingserver <prefix> ...`).
pub fn server_running(dev: &Device) -> bool {
    let Ok(cache) = crate::device::cache_dir() else {
        return false;
    };
    let prefix = cache.join(format!("a64prefix-{}", dev.name()));
    candidates(dev).unwrap_or_default().into_iter().any(|pid| {
        let Ok(cmd) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            return false;
        };
        let mut args = cmd.split(|&b| b == 0);
        let exe = args.next().unwrap_or_default();
        exe.ends_with(b"darlingserver")
            && args.next() == Some(prefix.as_os_str().as_encoded_bytes())
    })
}

/// How long the phone's unit has been running, by systemd's count; None when it does not run.
fn unit_age(dev: &Device) -> Option<Duration> {
    let out = Command::new("systemctl")
        .args(["--user", "show"])
        .args(["-p", "ActiveState,ActiveEnterTimestampMonotonic"])
        .arg(format!("agent-sim-phone-{}", dev.name()))
        .output()
        .ok()?;
    let uptime = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    age(&String::from_utf8_lossy(&out.stdout), &uptime)
}

/// The age of a unit in `systemctl show`'s words, where its start is given in microseconds since the machine's.
fn age(unit: &str, uptime: &str) -> Option<Duration> {
    let value = |k: &str| {
        unit.lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
    };
    if value("ActiveState") != Some("active") {
        return None;
    }
    let start = value("ActiveEnterTimestampMonotonic").and_then(|v| v.parse().ok());
    let now = uptime
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok());
    // (what cannot be read counts as old)
    let (Some(start), Some(now)) = (start, now) else {
        return Some(Duration::MAX);
    };
    Some(Duration::from_secs_f64(now).saturating_sub(Duration::from_micros(start)))
}

/// Whether systemd counts the phone's unit as running.
pub fn unit_runs(dev: &Device) -> bool {
    unit_age(dev).is_some()
}

/// Whether the phone started so lately that what is missing is still to come.
pub fn starting(dev: &Device) -> bool {
    unit_age(dev).is_some_and(|a| a < BOOT)
}

pub fn health(dev: &Device) -> Health {
    let springboard = processes(dev, |_, exe| exe == "SpringBoard")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    judge(springboard, server_running(dev), || unit_age(dev))
}

fn judge(springboard: bool, server: bool, unit: impl FnOnce() -> Option<Duration>) -> Health {
    if springboard {
        return if server {
            Health::Running
        } else {
            Health::Crashed
        };
    }
    match unit() {
        Some(age) if age < BOOT => Health::Starting,
        Some(_) if !server => Health::Crashed,
        _ => Health::Stopped,
    }
}

pub fn is_running(dev: &Device) -> bool {
    health(dev) == Health::Running
}

/// Why the phone cannot answer: stopped, or crashed (and how to get it back).
pub fn not_running(dev: &Device) -> anyhow::Error {
    let healing = dev.healing_marker().exists();
    match health(dev) {
        // (a phone whose SpringBoard was not started again: its server runs, and the watchdog restarts it)
        Health::Stopped if healing => anyhow::anyhow!(
            "the phone's watchdog is restarting it (its home screen stopped); try again in a minute"
        ),
        Health::Crashed if healing => anyhow::anyhow!(
            "the phone stopped (its Darling server exited) and its watchdog is restarting it; try again in a minute"
        ),
        Health::Starting => {
            anyhow::anyhow!("the phone is still starting; try again in a few seconds")
        }
        Health::Crashed => anyhow::anyhow!(
            "the phone stopped: its Darling server exited (a known x86Sim/Darling issue, docs/KNOWN_ISSUES.md); \
             `agent-sim up` restarts it"
        ),
        _ => anyhow::anyhow!("the phone is not running (`agent-sim up` starts it)"),
    }
}

/// Where agent-sim keeps per-phone state on the host (element references from the last snapshot).
pub fn state_dir(dev: &Device) -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))
        .context("HOME is not set")?;
    let d = base
        .join("agent-sim")
        .join(dev.dir.file_name().unwrap_or_default());
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    /// An agent-sim home with these x86Sim releases unpacked in it.
    fn home_with(name: &str, releases: &[&str]) -> PathBuf {
        let home = std::env::temp_dir().join(format!("agent-sim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        for r in releases {
            let d = home.join(format!("x86sim-{r}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("AppRun"), "").unwrap();
        }
        home
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_apps_process_is_found_by_its_job_until_it_ends() {
        let name = format!("apps{}", std::process::id());
        let dir = std::env::temp_dir().join(format!("device-a64-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("sim.env"),
            format!("SIMULATOR_DEVICE_NAME={name}\n"),
        )
        .unwrap();
        let dev = Device::unused(dir.clone());
        let start = |service: &str| {
            Command::new("sleep")
                .arg("30")
                .env("SIMULATOR_DEVICE_NAME", &name)
                .env("XPC_SERVICE_NAME", service)
                .spawn()
                .unwrap()
        };
        let mut app = start("UIKitApplication:com.example.app[a1b2][rb-legacy]");
        let mut other = start("UIKitApplication:com.example.app.extra[a1b3][rb-legacy]");
        let mut daemon = start("com.example.app");
        let found = app_processes(&dev, "com.example.app");
        assert_eq!(found, [(app.id(), app.id())]);
        assert_eq!(app_process(&dev, "com.example"), None);
        assert!(runs(app.id()));
        app.kill().unwrap();
        // it stays in the list of processes until its parent has asked how it ended
        let start = Instant::now();
        while runs(app.id()) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!runs(app.id()) && Path::new(&format!("/proc/{}", app.id())).exists());
        assert_eq!(app_process(&dev, "com.example.app"), None);
        for p in [&mut app, &mut other, &mut daemon] {
            let _ = p.kill();
            p.wait().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_phone_that_just_started_is_not_a_broken_one() {
        let since = |s: u64| move || Some(Duration::from_secs(s));
        // SpringBoard, Darling's server, its unit
        assert_eq!(judge(true, true, || None), Health::Running);
        assert_eq!(judge(false, false, since(1)), Health::Starting);
        assert_eq!(judge(false, true, since(5)), Health::Starting);
        assert_eq!(judge(false, false, since(100)), Health::Crashed);
        assert_eq!(judge(false, true, since(100)), Health::Stopped);
        assert_eq!(judge(true, false, since(5)), Health::Crashed);
        assert_eq!(judge(false, false, || None), Health::Stopped);

        let unit = "ActiveState=active\nActiveEnterTimestampMonotonic=60000000\n";
        assert_eq!(
            age(unit, "72.50 500.00\n"),
            Some(Duration::from_millis(12500))
        );
        assert_eq!(age(unit, ""), Some(Duration::MAX));
        let gone = "ActiveState=inactive\nActiveEnterTimestampMonotonic=0\n";
        assert_eq!(age(gone, "72.50 500.00\n"), None);
        assert_eq!(age("", "72.50 500.00\n"), None);
    }

    #[test]
    fn apps_are_installed_without_pretranslation() {
        for args in [
            &["install", "A.app"][..],
            &["uninstall", "com.a"],
            &["test", "--app", "A.app"],
        ] {
            assert_eq!(app_aot(args), Some("0"), "{args:?}");
        }
        assert_eq!(app_aot(&["launch", "com.a"]), None);
    }

    #[test]
    fn refuses_an_x86sim_release_it_cannot_run() {
        let home = home_with("x86sim-newer", &["0.8.1", "0.18.0"]);
        for ver in [
            "0.18.0", "0.9.0", "0.8.2", "1.0.0", "v0.8.1", "0.8", "latest",
        ] {
            let e = find_x86sim(&home, Some(ver)).unwrap_err().to_string();
            assert!(e.contains(&format!("cannot run x86Sim {ver} ")), "{e}");
        }
        assert_eq!(
            find_x86sim(&home, Some("0.8.1")).unwrap(),
            home.join("x86sim-0.8.1/AppRun")
        );
        // an older one may be asked for, and is then missing, not refused
        let e = find_x86sim(&home, Some("0.7.3")).unwrap_err().to_string();
        assert!(e.contains("x86Sim 0.7.3 is not installed"), "{e}");
        std::fs::remove_dir_all(home).unwrap();
    }

    /// patch-x86sim.sh makes x86Sim's scripts from x86Sim's own each time: patches can build on one another, a second
    /// run changes nothing, a changed patch takes the place of the old one, and `restore` undoes them all.
    #[cfg(target_os = "linux")]
    #[test]
    fn x86sims_scripts_are_patched_from_their_originals() {
        let home = home_with("patches", &[X86SIM_DEFAULT]);
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let x86sim = home.join(format!("x86sim-{X86SIM_DEFAULT}"));
        let script = x86sim.join("usr/share/x86sim/payload/cli/a.sh");
        let patches = home.join("src/patches/x86sim");
        for d in [
            script.parent().unwrap(),
            &x86sim.join("libexec/darling"),
            &patches,
            &home.join("src/scripts"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(x86sim.join("libexec/darling/libarm64jit.so"), "").unwrap();
        for f in [
            "scripts/patch-x86sim.sh",
            "scripts/x86sim-version.sh",
            "scripts/apt.sh",
        ] {
            std::fs::copy(repo.join(f), home.join("src").join(f)).unwrap();
        }
        let patch = |n: u32, from: &str, to: &str| {
            let p = format!(
                "--- a/cli/a.sh\n+++ b/cli/a.sh\n@@ -1,3 +1,3 @@\n one\n-{from}\n+{to}\n three\n"
            );
            std::fs::write(patches.join(format!("000{n}-cli-a.patch")), p).unwrap();
        };
        // the script's second line and what patch-x86sim.sh said
        let run = |arg: &str| {
            let out = Command::new(home.join("src/scripts/patch-x86sim.sh"))
                .args(Some(arg).filter(|a| !a.is_empty()))
                .env("AGENT_SIM_HOME", &home)
                .env("X86SIM_DATA", home.join("x86sim"))
                .env("X86SIM_DARLING_MODE", "userns")
                .env_remove("X86SIM_VERSION")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let text = std::fs::read_to_string(&script).unwrap();
            (
                text.lines().nth(1).unwrap().to_owned(),
                String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned(),
            )
        };

        std::fs::write(&script, "one\ntwo\nthree\n").unwrap();
        patch(1, "two", "2");
        patch(2, "2", "second");
        assert_eq!(run("").0, "second");
        let (line, said) = run("");
        assert_eq!(line, "second");
        assert!(!said.contains("a.sh"), "{said}");
        patch(2, "2", "deux");
        assert_eq!(run("").0, "deux");
        assert_eq!(run("restore").0, "two");

        // agent-sim 0.3.1 patched the script in place and kept no original
        std::fs::remove_file(script.with_extension("sh.orig")).unwrap();
        std::fs::write(&script, "one\n2\nthree\n").unwrap();
        assert_eq!(run("").0, "deux");
        assert_eq!(run("restore").0, "two");
        std::fs::remove_dir_all(home).unwrap();
    }

    /// `script` starts these by their path, which a file without its executable bit refuses.
    #[test]
    fn the_scripts_agent_sim_runs_are_executable() {
        use std::os::unix::fs::PermissionsExt;
        let scripts = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts"));
        for name in ["phone.sh", "pool.sh", "setup-vm.sh", "mac-host.sh"] {
            let mode = scripts.join(name).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "{name} has mode {mode:o}");
        }
    }

    #[test]
    fn falls_back_to_the_newest_older_x86sim() {
        let home = home_with("x86sim-older", &["0.5.3", "0.7.10", "0.7.3", "0.18.0"]);
        assert_eq!(
            find_x86sim(&home, None).unwrap(),
            home.join("x86sim-0.7.10/AppRun")
        );
        std::fs::remove_dir_all(home).unwrap();
        // a newer release alone is no x86Sim agent-sim can use
        let home = home_with("x86sim-only-newer", &["0.18.0"]);
        assert!(find_x86sim(&home, None).is_err());
        std::fs::remove_dir_all(home).unwrap();
    }

    fn phone(name: &str) -> Device {
        let dir =
            std::env::temp_dir().join(format!("agent-sim-phone-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        Device::unused(dir)
    }

    #[test]
    fn orientation_is_what_simhid_answers_not_what_the_file_said_before() {
        let dev = phone("orientation");
        let data = data_dir(&dev);
        let answer = |text: &str| {
            std::fs::write(data.join("orientation.tmp"), text).unwrap();
            std::fs::rename(data.join("orientation.tmp"), data.join("orientation")).unwrap();
        };
        // left by an earlier command: the phone has been turned since
        answer("landscapeLeft\n");
        let simhid = UnixListener::bind(data.join("simhid.sock")).unwrap();
        std::thread::scope(|s| {
            let served = s.spawn(|| {
                (0..2)
                    .map(|_| {
                        let mut line = String::new();
                        BufReader::new(simhid.accept().unwrap().0)
                            .read_line(&mut line)
                            .unwrap();
                        std::thread::sleep(Duration::from_millis(20));
                        answer(if line.starts_with("rotate") {
                            "landscapeRight\n"
                        } else {
                            "portrait\n"
                        });
                        line
                    })
                    .collect::<Vec<_>>()
            });
            assert_eq!(orientation(&dev, "orientation").unwrap(), "portrait");
            assert_eq!(orientation(&dev, "rotate right").unwrap(), "landscapeRight");
            assert_eq!(served.join().unwrap(), ["orientation\n", "rotate right\n"]);
        });
        let _ = std::fs::remove_dir_all(&dev.dir);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_phone_without_a_unit_is_looked_for_among_all_processes() {
        let dev = phone("no-unit");
        assert!(!dev.cgroup().exists());
        assert!(candidates(&dev).unwrap().contains(&std::process::id()));
        // and none of them is its own
        std::fs::write(dev.dir.join("sim.env"), "SIMULATOR_DEVICE_NAME=nobody's\n").unwrap();
        assert_eq!(process_ids(&dev, |_, _| true).unwrap(), []);
        let _ = std::fs::remove_dir_all(&dev.dir);
    }

    #[test]
    fn a_phone_that_is_off_says_so_at_once() {
        let dev = phone("off");
        let start = Instant::now();
        assert!(orientation(&dev, "orientation").is_err());
        assert!(!touch_answers(&dev));
        // a socket nobody serves any more
        drop(UnixListener::bind(data_dir(&dev).join("simhid.sock")).unwrap());
        assert!(orientation(&dev, "orientation").is_err());
        assert!(!touch_answers(&dev));
        assert!(start.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dev.dir);
    }
}
