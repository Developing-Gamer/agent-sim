//! `agent-sim mac doctor`: what a macOS VM needs on this host, and what is missing.

use crate::doctor::{Check, Level};
use std::process::Command;

fn c(level: Level, name: &'static str, detail: impl Into<String>) -> Check {
    Check {
        level,
        name,
        detail: detail.into(),
    }
}

/// The Vulkan devices `vulkaninfo --summary` lists: (name, type), e.g. ("llvmpipe (LLVM 20.1.2, 256 bits)",
/// "PHYSICAL_DEVICE_TYPE_CPU").
pub fn vulkan_devices(summary: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut kind = None;
    for line in summary.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("deviceType") {
            kind = Some(v.trim_start_matches([' ', '=']).trim().to_string());
        } else if let Some(v) = l.strip_prefix("deviceName")
            && let Some(k) = kind.take()
        {
            out.push((v.trim_start_matches([' ', '=']).trim().to_string(), k));
        }
    }
    out
}

/// The running kernel's major and minor version.
pub fn kernel() -> Option<(u32, u32)> {
    parse_kernel(&std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?)
}

fn parse_kernel(release: &str) -> Option<(u32, u32)> {
    let mut v = release.trim().split(|c: char| !c.is_ascii_digit());
    Some((v.next()?.parse().ok()?, v.next()?.parse().ok()?))
}

/// Whether the host's Vulkan device for Reims is a CPU implementation (lavapipe): no GPU is listed, or the user
/// asked for lavapipe with MESA_VK_DEVICE_SELECT.
pub fn cpu_vulkan() -> bool {
    let out = Command::new("vulkaninfo").arg("--summary").output();
    let Ok(out) = out else { return true };
    let devs = vulkan_devices(&String::from_utf8_lossy(&out.stdout));
    !devs.iter().any(|(_, k)| !k.contains("CPU"))
}

/// Whether Reims's device may start here: it asks for Linux 7.2 because before it a udmabuf over large pages hands an
/// AMD GPU the wrong pages. A CPU Vulkan device imports no dma-buf into a GPU, so there the floor does not apply.
pub fn allow_old_kernel() -> bool {
    kernel().is_some_and(|k| k < (7, 2)) && cpu_vulkan()
}

/// The setting a sysfs file such as transparent_hugepage/shmem_enabled marks among those it lists: "always [advise] never".
fn chosen(list: &str) -> Option<&str> {
    list.split_once('[')?.1.split_once(']').map(|(c, _)| c)
}

pub fn run() -> Vec<Check> {
    let mut v = Vec::new();
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    // CPU and KVM
    v.push(if std::env::consts::ARCH == "x86_64" {
        c(
            Level::Ok,
            "cpu",
            cpuinfo
                .lines()
                .find_map(|l| l.strip_prefix("model name"))
                .map(|s| s.trim_start_matches([' ', '\t', ':']).to_string())
                .unwrap_or_else(|| "x86-64".into()),
        )
    } else {
        c(Level::Fail, "cpu", "x86-64 macOS runs on an x86-64 host")
    });
    let flags = cpuinfo
        .lines()
        .find_map(|l| l.strip_prefix("flags"))
        .unwrap_or_default()
        .to_string();
    let has = |f: &str| flags.split_whitespace().any(|x| x == f);
    let vendor = if cpuinfo.contains("AuthenticAMD") {
        "AMD"
    } else {
        "Intel"
    };
    v.push(if has("avx2") && has("sse4_2") {
        c(Level::Ok, "cpu features", format!("{vendor}, AVX2 and SSE4.2 (macOS 26 needs both); the guest sees an Intel Skylake (vendor GenuineIntel)"))
    } else {
        c(Level::Fail, "cpu features", "macOS 26 needs AVX2 and SSE4.2, which this CPU does not offer")
    });
    v.push(
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
        {
            Ok(_) => c(Level::Ok, "kvm", "/dev/kvm opens"),
            Err(e) => c(
                Level::Fail,
                "kvm",
                format!("/dev/kvm: {e} (enable virtualization, nested on a cloud VM, and join the kvm group)"),
            ),
        },
    );
    // memory and disk
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mem = crate::doctor::mem_total_gib(&meminfo).unwrap_or(0.0);
    v.push(if mem >= 14.0 {
        c(Level::Ok, "memory", format!("{mem:.0} GiB (a Mac takes 8)"))
    } else if mem >= 10.0 {
        c(
            Level::Warn,
            "memory",
            format!("{mem:.0} GiB: give the Mac 6 GiB (--memory 6144); Xcode wants 8"),
        )
    } else {
        c(
            Level::Fail,
            "memory",
            format!("{mem:.0} GiB: a Mac needs at least 8 GiB of its own"),
        )
    });
    let home = super::vm::home().unwrap_or_default();
    let probe = home
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(std::path::Path::new("/"))
        .to_path_buf();
    let free = Command::new("df")
        .args(["-BG", "--output=avail"])
        .arg(&probe)
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .nth(1)
                .and_then(|l| l.trim().trim_end_matches('G').parse::<u64>().ok())
        })
        .unwrap_or(0);
    v.push(if free >= 80 {
        c(
            Level::Ok,
            "disk",
            format!("{free} GB free at {}", probe.display()),
        )
    } else if free >= 40 {
        c(
            Level::Warn,
            "disk",
            format!("{free} GB free: macOS takes about 30, Xcode 40 more"),
        )
    } else {
        c(
            Level::Fail,
            "disk",
            format!(
                "{free} GB free at {}: macOS needs about 40",
                probe.display()
            ),
        )
    });
    // Vulkan, the kernel, udmabuf
    match Command::new("vulkaninfo").arg("--summary").output() {
        Ok(o) => {
            let devs = vulkan_devices(&String::from_utf8_lossy(&o.stdout));
            let gpu = devs.iter().find(|(_, k)| !k.contains("CPU"));
            let cpu = devs.iter().find(|(_, k)| k.contains("CPU"));
            v.push(match (gpu, cpu) {
                (Some((n, k)), _) => c(Level::Ok, "vulkan", format!("{n} ({k}): Reims uses this GPU")),
                (None, Some((n, _))) => c(Level::Ok, "vulkan", format!("no GPU; {n}: Mesa's lavapipe runs the guest's Metal on the CPU (slower, works)")),
                _ => c(Level::Fail, "vulkan", "no Vulkan device: sudo apt-get install mesa-vulkan-drivers"),
            });
        }
        Err(_) => v.push(c(
            Level::Fail,
            "vulkan",
            "vulkaninfo is missing: sudo apt-get install vulkan-tools mesa-vulkan-drivers",
        )),
    }
    match kernel() {
        Some(k) if k >= (7, 2) => v.push(c(Level::Ok, "kernel", format!("Linux {}.{}", k.0, k.1))),
        Some(k) if cpu_vulkan() => v.push(c(
            Level::Ok,
            "kernel",
            format!(
                "Linux {}.{}: Reims asks for 7.2 for GPUs (a udmabuf bug hands an AMD GPU the wrong pages); lavapipe \
                 maps guest memory on the CPU, so agent-sim lets the device start",
                k.0, k.1
            ),
        )),
        Some(k) => v.push(c(
            Level::Warn,
            "kernel",
            format!(
                "Linux {}.{} with a GPU: Reims needs 7.2 there; use lavapipe (MESA_VK_DEVICE_SELECT=10005:0) or a newer kernel",
                k.0, k.1
            ),
        )),
        None => v.push(c(Level::Warn, "kernel", "could not read the kernel's version")),
    }
    v.push(
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/udmabuf")
        {
            Ok(_) => c(
                Level::Ok,
                "udmabuf",
                "/dev/udmabuf opens (guest memory reaches Vulkan without copies)",
            ),
            Err(e) => c(
                Level::Warn,
                "udmabuf",
                format!("/dev/udmabuf: {e}; join its group (often kvm) or `sudo modprobe udmabuf`"),
            ),
        },
    );
    // Only where agent-sim asks for them: before Linux 7.2 a GPU's driver can take the wrong pages (mac-host.sh)
    if cpu_vulkan() || kernel().is_some_and(|k| k >= (7, 2)) {
        let shmem = "/sys/kernel/mm/transparent_hugepage/shmem_enabled";
        match chosen(&std::fs::read_to_string(shmem).unwrap_or_default()) {
            Some("never") => v.push(c(
                Level::Warn,
                "huge pages",
                "none for guest memory (shmem_enabled is never), so its first use costs more: agent-sim mac build deps",
            )),
            // "deny" is an administrator's emergency brake: theirs to lift
            None | Some("deny") => {}
            Some(s) => v.push(c(
                Level::Ok,
                "huge pages",
                format!("guest memory gets pages of 2 MiB (shmem_enabled is {s})"),
            )),
        }
    }
    // the builds
    match super::vm::qemu_binary() {
        Ok(q) => {
            let ok = Command::new(&q)
                .args(["-device", "help"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains("reims-graphics-pci"))
                .unwrap_or(false);
            v.push(if ok {
                c(
                    Level::Ok,
                    "qemu",
                    format!("{} has reims-graphics-pci", q.display()),
                )
            } else {
                c(
                    Level::Fail,
                    "qemu",
                    format!(
                        "{} has no reims-graphics-pci: agent-sim mac build",
                        q.display()
                    ),
                )
            });
        }
        Err(e) => v.push(c(Level::Fail, "qemu", format!("{e:#}"))),
    }
    v.push(match super::install::reims_ctl() {
        Some(p) => c(Level::Ok, "reims-ctl", p.display().to_string()),
        None => c(Level::Fail, "reims-ctl", "missing: agent-sim mac build"),
    });
    v.push(
        match Command::new("tesseract").arg("--version").output() {
            Ok(o) if o.status.success() => c(
                Level::Ok,
                "ocr",
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .next()
                    .unwrap_or("tesseract")
                    .to_string(),
            ),
            _ => c(Level::Fail, "ocr", "tesseract is missing (the unattended install reads the screen): sudo apt-get install tesseract-ocr"),
        },
    );
    v.push(match Command::new("ssh").arg("-V").output() {
        Ok(_) => c(Level::Ok, "ssh", "OpenSSH client"),
        Err(_) => c(
            Level::Fail,
            "ssh",
            "ssh is missing: sudo apt-get install openssh-client",
        ),
    });
    v.push(match super::vm::smc_key() {
        Ok(_) => c(
            Level::Ok,
            "smc key",
            "found (from reims-ctl's source, or AGENT_SIM_MAC_SMC_KEY)",
        ),
        Err(e) => c(Level::Fail, "smc key", format!("{e:#}")),
    });
    v.push(if super::apple_licenses_accepted() {
        c(Level::Ok, "apple licenses", "acknowledged")
    } else {
        c(
            Level::Warn,
            "apple licenses",
            "not yet: `agent-sim mac install` shows Apple's terms and asks once (or --accept-apple-licenses)",
        )
    });
    // what exists
    let golden = super::golden::current().is_ok();
    v.push(if golden {
        c(
            Level::Ok,
            "golden image",
            "installed (agent-sim mac create NAME makes a Mac from it)",
        )
    } else {
        c(
            Level::Warn,
            "golden image",
            "none yet: agent-sim mac install",
        )
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_setting_of_a_sysfs_list() {
        let list = "always within_size advise [never] deny force\n";
        assert_eq!(chosen(list), Some("never"));
        assert_eq!(chosen("always [advise] never"), Some("advise"));
        assert_eq!(chosen(""), None);
    }

    #[test]
    fn vulkaninfo_summary_parses() {
        let s = "Devices:\n========\nGPU0:\n\tapiVersion         = 1.4.318\n\tdeviceType         = PHYSICAL_DEVICE_TYPE_CPU\n\tdeviceName         = llvmpipe (LLVM 20.1.2, 256 bits)\n";
        assert_eq!(
            vulkan_devices(s),
            [(
                "llvmpipe (LLVM 20.1.2, 256 bits)".to_string(),
                "PHYSICAL_DEVICE_TYPE_CPU".to_string()
            )]
        );
        assert_eq!(parse_kernel("6.8.0-117-generic\n"), Some((6, 8)));
        assert_eq!(parse_kernel("7.2"), Some((7, 2)));
    }
}
