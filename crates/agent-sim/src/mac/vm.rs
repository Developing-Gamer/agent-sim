//! A Mac: its directory, its settings (`mac.json`), the QEMU command line it runs, and starting and stopping it.
//!
//! Layout under the Mac home (`$AGENT_SIM_MAC_HOME`, else `~/.local/share/agent-sim/mac`):
//! - `golden/`: the installed, provisioned macOS Macs start from, in generations that never move
//!   (`golden/<version>-<build>-<time>/`: `disk.qcow2`, the OpenCore image, OVMF's code and variables, `golden.json`),
//!   with `golden/current` pointing at the newest (golden.rs).
//! - `macs/NAME/`: one Mac: `mac.json`, `disk.qcow2` (a copy-on-write overlay over the golden disk, or a disk of its
//!   own while it is being installed), its own OpenCore overlay and OVMF variables, `qmp.sock`, `qemu.pid`,
//!   `qemu.log`.
//! - `id_ed25519`: the SSH key every Mac authorises for its user.
//! - `qemu` and `reims-ctl`: links to the programs in use, and `ReimsGraphics.rom`, the option ROM that belongs to them
//!   (scripts/mac-host.sh).

use super::qmp::Qmp;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Where agent-sim keeps its Macs.
pub fn home() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("AGENT_SIM_MAC_HOME") {
        return Ok(PathBuf::from(d));
    }
    Ok(crate::phone::home()?.join("mac"))
}

pub fn mac_dir(name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(home()?.join("macs").join(name))
}

pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 40
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("a Mac's name is 1-40 letters, digits, - or _ (not {name:?})");
    }
    Ok(())
}

/// The Mac a command acts on: the given name, else `$AGENT_SIM_MAC`, else `mac`.
pub fn pick(name: Option<&str>) -> String {
    name.map(str::to_string)
        .or_else(|| std::env::var("AGENT_SIM_MAC").ok())
        .unwrap_or_else(|| "mac".into())
}

/// The QEMU binary: `$AGENT_SIM_MAC_QEMU`, else the one scripts/mac-host.sh linked.
pub fn qemu_binary() -> Result<PathBuf> {
    if let Some(q) = std::env::var_os("AGENT_SIM_MAC_QEMU") {
        return Ok(PathBuf::from(q));
    }
    let q = home()?.join("qemu/bin/qemu-system-x86_64");
    if !q.exists() {
        bail!(
            "QEMU with Reims vGPU is not set up ({} is missing): run `agent-sim mac build`",
            q.display()
        );
    }
    Ok(q)
}

pub fn qemu_img() -> Result<PathBuf> {
    let q = qemu_binary()?;
    let img = q.with_file_name("qemu-img");
    Ok(if img.exists() {
        img
    } else {
        PathBuf::from("qemu-img")
    })
}

/// The option ROM of the Reims scripts/mac-host.sh set up.
pub fn graphics_rom() -> Option<PathBuf> {
    let rom = home().ok()?.join("ReimsGraphics.rom");
    rom.is_file().then_some(rom)
}

/// How the guest's screen is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Display {
    /// Reims vGPU: Metal for macOS and the Simulator, on the host's Vulkan (a GPU, or lavapipe on the CPU).
    Reims,
    /// QEMU's VMware SVGA: a plain framebuffer, no Metal. Enough to install macOS and for SSH work; the Simulator
    /// needs Metal.
    Svga,
}

impl std::str::FromStr for Display {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "reims" | "metal" | "gpu" => Ok(Self::Reims),
            "svga" | "vmware-svga" | "plain" => Ok(Self::Svga),
            _ => bail!("display is reims or svga, not {s:?}"),
        }
    }
}

/// A Mac's settings, `mac.json` in its directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    pub name: String,
    pub cpus: u32,
    pub memory_mib: u64,
    /// The host port (on 127.0.0.1) forwarded to the guest's SSH.
    pub ssh_port: u16,
    pub width: u32,
    pub height: u32,
    pub display: Display,
    /// The network card's MAC address.
    pub mac_address: String,
    /// Files in the Mac's directory, or absolute paths.
    pub disk: String,
    pub opencore: String,
    pub ovmf_code: String,
    pub ovmf_vars: String,
    /// The installer image while macOS is being installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer: Option<String>,
    /// The disk on SATA (the installer finds no disk on NVMe) or NVMe (faster, once installed).
    #[serde(default = "default_disk_bus")]
    pub disk_bus: String,
    /// The guest's user, for ssh.
    #[serde(default = "default_user")]
    pub user: String,
    /// Reims vGPU's option ROM, for a build that left none in the Mac home (`HostCtx::graphics_rom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics_rom: Option<String>,
    /// Memory checkpoints (savevm) wanted: QEMU refuses them with the CPU's invariant TSC flag, so it is left out
    /// (and Reims's device blocks them too: such a Mac runs on VMware SVGA).
    #[serde(default)]
    pub checkpoints: bool,
    /// The golden generation this Mac's overlays stand on (its directory; golden.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub golden: Option<String>,
    /// A small FAT volume with agent-sim's scripts, while macOS is being installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
}

fn default_disk_bus() -> String {
    "sata".into()
}

fn default_user() -> String {
    "agent".into()
}

/// What the Mac's QEMU needs from the host beyond its settings.
#[derive(Debug, Clone)]
pub struct HostCtx {
    /// The kernel predates the 7.2 Reims asks for and the Vulkan device is a CPU one: let reims-graphics-pci start.
    pub allow_old_kernel: bool,
    /// The host keeps AVX-512 state (an AMD Zen 4 or an Intel server part): list its XSAVE components to the guest
    /// whatever the CPU model says, as XNU expects them.
    pub avx512_xstate: bool,
    /// The key macOS reads from the SMC (`smc_key`); empty when there is none yet, and `start` then says why.
    pub smc_key: String,
    /// The option ROM of the Reims build in use, which draws the firmware's and OpenCore's screens. It belongs to the
    /// device, so it goes before the one a Mac made under an earlier build names.
    pub graphics_rom: Option<PathBuf>,
}

impl HostCtx {
    pub fn detect() -> Self {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        Self {
            allow_old_kernel: super::doctor::allow_old_kernel(),
            avx512_xstate: cpuinfo
                .lines()
                .find(|l| l.starts_with("flags"))
                .is_some_and(|l| l.split_whitespace().any(|f| f == "avx512f")),
            smc_key: smc_key().unwrap_or_default(),
            graphics_rom: graphics_rom(),
        }
    }
}

impl Config {
    pub fn load(dir: &Path) -> Result<Self> {
        let p = dir.join("mac.json");
        let text = std::fs::read_to_string(&p).with_context(|| {
            format!(
                "no Mac at {} (`agent-sim mac create NAME` makes one)",
                dir.display()
            )
        })?;
        serde_json::from_str(&text).with_context(|| format!("reading {}", p.display()))
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("mac.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        std::fs::rename(&tmp, dir.join("mac.json"))?;
        Ok(())
    }

    fn path(dir: &Path, p: &str) -> PathBuf {
        let p = Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            dir.join(p)
        }
    }

    /// QEMU's arguments for this Mac in `dir`.
    pub fn qemu_args(&self, dir: &Path, ctx: &HostCtx) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        let mut push = |xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
        let p = |f: &str| Self::path(dir, f).to_string_lossy().replace(',', ",,");
        let mem = format!("{}M", self.memory_mib);
        let reims = self.display == Display::Reims;
        // RAM as a shared memfd: Reims maps the guest's surfaces from it in place. Its 1 GiB BAR needs room below
        // 4 GiB, so the machine keeps only 1 GiB of RAM there.
        let mut machine = String::from("q35,memory-backend=ram,dump-guest-core=off");
        if reims {
            machine.push_str(",max-ram-below-4g=1G");
        }
        push(&["-name", &format!("agent-sim-mac-{}", self.name)]);
        push(&["-machine", &machine]);
        push(&[
            "-object",
            &format!("memory-backend-memfd,id=ram,size={mem},share=on"),
        ]);
        push(&["-accel", "kvm", "-m", &mem]);
        // An Intel CPU model with the vendor macOS expects, on Intel and AMD hosts alike: Skylake without TSX has no
        // AVX-512, whose register state XNU saves at Intel's offsets only.
        let mut cpu = String::from(
            "Skylake-Client-noTSX-IBRS,kvm=on,vendor=GenuineIntel,vmware-cpuid-freq=on",
        );
        if !self.checkpoints {
            cpu.push_str(",+invtsc");
        }
        if ctx.avx512_xstate {
            cpu.push_str(",x-avx512-xstate=on");
        }
        // SHA-NI is newer than a Skylake: with it OpenSSL, and so Node, computes SHA-256 almost three times as fast.
        // `check` leaves out what the host's CPU lacks.
        cpu.push_str(",+ssse3,+sse4.2,+popcnt,+avx,+aes,+xsave,+xsaveopt,+sha-ni,check");
        push(&["-cpu", &cpu]);
        push(&[
            "-smp",
            &format!("{0},sockets=1,cores={0},threads=1", self.cpus),
        ]);
        // no ACPI S3: macOS would sleep into a state QEMU's devices don't wake from
        push(&["-global", "ICH9-LPC.disable_s3=1"]);
        push(&[
            "-global",
            "ICH9-LPC.acpi-pci-hotplug-with-bridge-support=off",
        ]);
        push(&["-device", "pcie-root-port,bus=pcie.0,addr=0x1,slot=1"]);
        push(&[
            "-device",
            &format!("isa-applesmc,osk={}", ctx.smc_key.replace(',', ",,")),
        ]);
        push(&[
            "-drive",
            &format!(
                "if=pflash,format=raw,readonly=on,file={}",
                p(&self.ovmf_code)
            ),
        ]);
        push(&[
            "-drive",
            &format!(
                "if=pflash,format={},file={}",
                image_format(&self.ovmf_vars),
                p(&self.ovmf_vars)
            ),
        ]);
        push(&["-smbios", "type=2"]);
        push(&["-device", "ich9-ahci,id=sata,addr=0x2"]);
        push(&[
            "-drive",
            &format!(
                "id=opencore,if=none,format={},file={}",
                image_format(&self.opencore),
                p(&self.opencore)
            ),
        ]);
        push(&["-device", "ide-hd,bus=sata.2,drive=opencore,bootindex=1"]);
        let disk = format!(
            "id=disk,if=none,format={},file={},discard=unmap,detect-zeroes=unmap,cache=writeback{}",
            image_format(&self.disk),
            p(&self.disk),
            if self.installer.is_some() {
                // an install syncs constantly; a crash of the host restarts the install anyway
                ",cache.no-flush=on"
            } else {
                ""
            }
        );
        if self.disk_bus == "nvme" {
            push(&[
                "-drive",
                &disk,
                "-device",
                "nvme,drive=disk,serial=agent-sim,addr=0xa",
            ]);
        } else {
            push(&[
                "-drive",
                &disk,
                "-device",
                "ide-hd,bus=sata.3,drive=disk,rotation_rate=1",
            ]);
        }
        if let Some(inst) = &self.installer {
            push(&[
                "-drive",
                &format!(
                    "id=installer,if=none,format={},snapshot=on,file={}",
                    image_format(inst),
                    p(inst)
                ),
                "-device",
                "ide-hd,bus=sata.4,drive=installer",
            ]);
        }
        if let Some(seed) = &self.seed {
            push(&[
                "-drive",
                &format!("id=seed,if=none,format=raw,file={}", p(seed)),
                "-device",
                "ide-hd,bus=sata.5,drive=seed",
            ]);
        }
        push(&[
            "-netdev",
            &format!("user,id=net0,hostfwd=tcp:127.0.0.1:{}-:22", self.ssh_port),
            "-device",
            &format!(
                "virtio-net-pci,netdev=net0,id=net0,mac={},addr=0x3",
                self.mac_address
            ),
        ]);
        push(&["-vga", "none"]);
        if reims {
            let mut dev = String::from("reims-graphics-pci,id=gfx,bus=pcie.0,addr=0x4");
            let built = ctx.graphics_rom.as_ref().map(|r| r.to_string_lossy());
            if let Some(rom) = built.as_deref().or(self.graphics_rom.as_deref()) {
                dev.push_str(&format!(",romfile={}", p(rom)));
            }
            dev.push_str(&format!(",resolution={}x{}", self.width, self.height));
            push(&["-device", &dev]);
        } else {
            push(&["-device", "vmware-svga,id=gfx,bus=pcie.0,addr=0x4"]);
        }
        push(&[
            "-device",
            "qemu-xhci,id=xhci,addr=0x5,p2=7,p3=7",
            "-device",
            "usb-kbd,id=kbd,bus=xhci.0",
            "-device",
            "usb-tablet,id=tablet,bus=xhci.0",
        ]);
        push(&[
            "-display",
            "none",
            "-qmp",
            &format!("unix:{},server=on,wait=off", p("qmp.sock")),
            "-pidfile",
            &p("qemu.pid"),
            "-daemonize",
        ]);
        a
    }
}

/// Where scripts/mac-host.sh keeps reims-ctl's source (this one file of it with a release), relative to the Mac home.
const REIMS_CTL_QEMU_RS: &str = "src/reims-vgpu/crates/reims-ctl/src/qemu.rs";

/// The key macOS reads from the SMC. agent-sim doesn't carry it: `$AGENT_SIM_MAC_SMC_KEY` when set, else `smc-key` in
/// the Mac home, which is copied the first time from the reims-ctl source `agent-sim mac build` fetched.
pub fn smc_key() -> Result<String> {
    let key = match std::env::var("AGENT_SIM_MAC_SMC_KEY") {
        Ok(k) => k,
        Err(_) => {
            let file = home()?.join("smc-key");
            match std::fs::read_to_string(&file) {
                Ok(k) => k,
                Err(_) => {
                    let src = home()?.join(REIMS_CTL_QEMU_RS);
                    let k = std::fs::read_to_string(&src)
                        .ok()
                        .and_then(|t| smc_key_in_source(&t))
                        .with_context(|| {
                            format!(
                                "no SMC key for QEMU's isa-applesmc: `agent-sim mac build` copies it from \
                                 reims-ctl's source ({} is missing or has none), or set AGENT_SIM_MAC_SMC_KEY",
                                src.display()
                            )
                        })?;
                    check_smc_key(&k)?;
                    write_private(&file, &k)?;
                    k
                }
            }
        }
    };
    let key = key.trim().to_string();
    check_smc_key(&key)?;
    Ok(key)
}

/// The key in reims-ctl's `qemu.rs`: the string its `OSK` constant holds.
fn smc_key_in_source(text: &str) -> Option<String> {
    let line = text.lines().find(|l| l.contains("const OSK"))?;
    let rest = &line[line.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_string())
}

fn check_smc_key(k: &str) -> Result<()> {
    if k.len() != 64 || !k.bytes().all(|b| b.is_ascii_graphic()) {
        bail!(
            "the SMC key is 64 printable ASCII characters (got {} characters)",
            k.len()
        );
    }
    Ok(())
}

/// Writes `text` to `path`, readable by this user only.
fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    o.mode(0o600);
    o.open(&tmp)?.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn image_format(path: &str) -> &'static str {
    if path.ends_with(".qcow2") {
        "qcow2"
    } else {
        "raw"
    }
}

/// QEMU's pid, if it runs.
pub fn pid(dir: &Path) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(dir.join("qemu.pid"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    // the pid file can outlive QEMU, and the pid be reused
    String::from_utf8_lossy(&cmd)
        .contains("qemu-system")
        .then_some(pid)
}

pub fn is_running(dir: &Path) -> bool {
    pid(dir).is_some()
}

/// Starts the Mac's QEMU (it daemonizes) and returns once QMP answers.
pub fn start(dir: &Path, cfg: &Config, ctx: &HostCtx) -> Result<()> {
    if is_running(dir) {
        return Ok(());
    }
    if ctx.smc_key.is_empty() {
        smc_key()?;
    }
    let _ = std::fs::remove_file(dir.join("qmp.sock"));
    let log = dir.join("qemu.log");
    let logf = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)?;
    let mut cmd = Command::new(qemu_binary()?);
    cmd.args(cfg.qemu_args(dir, ctx))
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(logf.try_clone()?)
        .stderr(logf)
        // headless: the library draws no window of its own; screendumps read the display back
        .env("REIMS_VGPU_WINDOW", "0")
        .env("REIMS_VGPU_LOG", "warn");
    if ctx.allow_old_kernel {
        cmd.env("AGENT_SIM_MAC_KERNEL_FLOOR", "off");
    }
    // The keyboard reports a key's change and nothing else: that halves what an idle Mac in Recovery costs its host.
    // `on` in the environment brings QEMU's repeated reports back (patches/reims-qemu/0002-*.patch).
    if std::env::var_os("AGENT_SIM_MAC_IDLE_REPORTS").is_none() {
        cmd.env("AGENT_SIM_MAC_IDLE_REPORTS", "off");
    }
    let status = cmd.status().context("starting QEMU")?;
    if !status.success() {
        let tail = std::fs::read_to_string(&log).unwrap_or_default();
        let tail: Vec<&str> = tail.lines().rev().take(6).collect();
        bail!(
            "QEMU did not start: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        if Qmp::connect(&dir.join("qmp.sock")).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("QEMU started but its QMP socket does not answer")
}

/// Asks macOS to shut down (the power button), and powers the VM off after `timeout`.
pub fn stop(dir: &Path, timeout: Duration, force: bool) -> Result<()> {
    let Some(pid) = pid(dir) else {
        return Ok(());
    };
    if !force && let Ok(mut q) = Qmp::connect(&dir.join("qmp.sock")) {
        let _ = q.execute("system_powerdown", None);
        let t = Instant::now();
        while t.elapsed() < timeout {
            if !is_running(dir) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if let Ok(mut q) = Qmp::connect(&dir.join("qmp.sock")) {
        let _ = q.execute("quit", None);
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(15) {
        if !is_running(dir) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    crate::phone::signal(pid, libc::SIGKILL)
}

/// A random locally administered unicast MAC address in QEMU's range.
pub fn random_mac() -> Result<String> {
    let mut b = [0u8; 3];
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(format!("52:54:00:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2]))
}

/// The lowest free port from 2230 among the Macs' settings.
pub fn free_ssh_port() -> Result<u16> {
    let mut used = Vec::new();
    if let Ok(rd) = std::fs::read_dir(home()?.join("macs")) {
        for e in rd.flatten() {
            if let Ok(c) = Config::load(&e.path()) {
                used.push(c.ssh_port);
            }
        }
    }
    (2230u16..2400)
        .find(|p| !used.contains(p) && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
        .context("no free port for SSH in 2230-2399")
}

/// All Macs' names.
pub fn list() -> Result<Vec<String>> {
    let mut v: Vec<String> = std::fs::read_dir(home()?.join("macs"))
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().join("mac.json").is_file())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            name: "m1".into(),
            cpus: 4,
            memory_mib: 8192,
            ssh_port: 2230,
            width: 1920,
            height: 1080,
            display: Display::Reims,
            mac_address: "52:54:00:aa:bb:cc".into(),
            disk: "disk.qcow2".into(),
            opencore: "opencore.qcow2".into(),
            ovmf_code: "/g/OVMF_CODE.fd".into(),
            ovmf_vars: "vars.qcow2".into(),
            installer: None,
            disk_bus: "nvme".into(),
            user: "agent".into(),
            graphics_rom: Some("/r/ReimsGraphics.rom".into()),
            seed: None,
            checkpoints: false,
            golden: None,
        }
    }

    #[test]
    fn reims_mac_gets_the_device_and_room_below_4g() {
        let a = cfg().qemu_args(
            Path::new("/m"),
            &HostCtx {
                allow_old_kernel: true,
                avx512_xstate: true,
                smc_key: "k".repeat(64),
                graphics_rom: None,
            },
        );
        let s = a.join(" ");
        assert!(s.contains("max-ram-below-4g=1G"));
        assert!(s.contains(
            "reims-graphics-pci,id=gfx,bus=pcie.0,addr=0x4,romfile=/r/ReimsGraphics.rom,resolution=1920x1080"
        ));
        assert!(s.contains("vendor=GenuineIntel"));
        assert!(s.contains("x-avx512-xstate=on"));
        assert!(s.contains(",+sha-ni,check"));
        assert!(s.contains("hostfwd=tcp:127.0.0.1:2230-:22"));
        assert!(s.contains("if=pflash,format=qcow2,file=/m/vars.qcow2"));
        assert!(s.contains("file=/g/OVMF_CODE.fd"));
        assert!(s.contains("nvme,drive=disk"));
        assert!(s.contains("-qmp unix:/m/qmp.sock,server=on,wait=off"));
        assert!(!s.contains("installer"));
        assert!(s.contains(&format!("isa-applesmc,osk={}", "k".repeat(64))));
    }

    #[test]
    fn the_rom_of_the_build_in_use_goes_before_the_macs_own() {
        let ctx = HostCtx {
            allow_old_kernel: false,
            avx512_xstate: false,
            smc_key: "k".repeat(64),
            graphics_rom: Some("/home/ReimsGraphics.rom".into()),
        };
        let s = cfg().qemu_args(Path::new("/m"), &ctx).join(" ");
        assert!(s.contains("romfile=/home/ReimsGraphics.rom,"));
        assert!(!s.contains("/r/ReimsGraphics.rom"));
    }

    #[test]
    fn smc_key_is_read_from_reims_ctl_source() {
        let src = format!(
            "//! doc\n/// The SMC key.\npub const OSK: &str = \"{}\";\nfn f() {{}}\n",
            "x".repeat(64)
        );
        assert_eq!(smc_key_in_source(&src), Some("x".repeat(64)));
        assert_eq!(smc_key_in_source("fn f() {}"), None);
        assert!(check_smc_key(&"x".repeat(64)).is_ok());
        assert!(check_smc_key("short").is_err());
        assert!(check_smc_key(&" ".repeat(64)).is_err());
    }

    #[test]
    fn svga_mac_installs_from_sata() {
        let mut c = cfg();
        c.display = Display::Svga;
        c.disk_bus = "sata".into();
        c.installer = Some("installer.img".into());
        let s = c
            .qemu_args(
                Path::new("/m"),
                &HostCtx {
                    allow_old_kernel: false,
                    avx512_xstate: false,
                    smc_key: "k".repeat(64),
                    graphics_rom: None,
                },
            )
            .join(" ");
        assert!(s.contains("vmware-svga"));
        assert!(s.contains("+invtsc"));
        assert!(!s.contains("x-avx512-xstate"));
        assert!(!s.contains("max-ram-below-4g"));
        assert!(s.contains("ide-hd,bus=sata.3,drive=disk"));
        assert!(s.contains("cache.no-flush=on"));
        assert!(s.contains("id=installer,if=none,format=raw,snapshot=on,file=/m/installer.img"));
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("m-1_x").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("a b").is_err());
    }
}
