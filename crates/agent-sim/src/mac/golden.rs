//! Golden images, in generations that never move.
//!
//! A Mac is a stack of qcow2 overlays whose backing files are absolute paths into the golden image it was made from,
//! so a golden image must never be renamed or rewritten while a Mac uses it. Each install therefore writes a new
//! generation, `golden/<macOS version>-<build>-<unix time>/`, and points `golden/current` (a symbolic link, replaced
//! atomically) at it. `agent-sim mac create` follows `current` and records the generation in the new Mac's
//! `mac.json`; Macs made earlier keep the generation they were made from. A generation is deleted only when no Mac
//! uses it, and never while it is current.
//!
//! Installs from before generations kept one image directly in `golden/`; that layout reads as the generation
//! `legacy`, which a new install leaves where it is.

use super::vm::{self, Config};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// The directory of generations.
pub fn root() -> Result<PathBuf> {
    Ok(vm::home()?.join("golden"))
}

/// The name of the generation `legacy` stands for: the image kept directly in `golden/`.
pub const LEGACY: &str = "legacy";

/// A generation's directory name for an install of macOS `macos` ("26.7.3 (25G342)") finished at `unix`:
/// "26.7.3-25G342-1796266809". Letters, digits, dots and dashes only.
pub fn generation_name(macos: &str, unix: u64) -> String {
    let mut s = String::new();
    for c in macos.chars() {
        if c.is_ascii_alphanumeric() || c == '.' {
            s.push(c);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-');
    if s.is_empty() {
        format!("macos-{unix}")
    } else {
        format!("{s}-{unix}")
    }
}

/// Whether `dir` holds a whole golden image.
fn is_image(dir: &Path) -> bool {
    dir.join("disk.qcow2").is_file() && dir.join("golden.json").is_file()
}

/// The current generation's directory in `root`: where `current` points, else the legacy image in `root` itself.
pub fn current_in(root: &Path) -> Option<PathBuf> {
    if let Ok(target) = std::fs::read_link(root.join("current")) {
        let dir = if target.is_absolute() {
            target
        } else {
            root.join(target)
        };
        if is_image(&dir) {
            return Some(dir);
        }
    }
    is_image(root).then(|| root.to_path_buf())
}

/// The current generation, which new Macs are made from.
pub fn current() -> Result<PathBuf> {
    current_in(&root()?).context("no golden image yet: `agent-sim mac install` makes it")
}

/// Points `current` in `root` at the generation `name`, replacing the link atomically (a new link, then a rename).
pub fn publish_in(root: &Path, name: &str) -> Result<()> {
    let tmp = root.join(".current.tmp");
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(name, &tmp)?;
    std::fs::rename(&tmp, root.join("current"))?;
    Ok(())
}

/// The generations in `root`: (name, directory), the legacy image first if there is one.
pub fn list_in(root: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && is_image(&e.path()))
                .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    if is_image(root) {
        v.insert(0, (LEGACY.to_string(), root.to_path_buf()));
    }
    v
}

/// Whether the Mac with settings `cfg` stands on the generation in `gen`: its recorded generation, or, for a Mac made
/// before generations were recorded, its firmware's path (which `create` puts in the generation's directory). The
/// legacy generation (`golden/` itself) is not taken for a newer generation inside it.
pub fn uses(cfg: &Config, gen_dir: &Path, root: &Path) -> bool {
    if let Some(g) = &cfg.golden {
        return Path::new(g) == gen_dir;
    }
    let code = Path::new(&cfg.ovmf_code);
    match code.parent() {
        Some(parent) => parent == gen_dir || (gen_dir != root && parent.starts_with(gen_dir)),
        None => false,
    }
}

/// The Macs that stand on the generation in `gen_dir`.
pub fn users(gen_dir: &Path) -> Result<Vec<String>> {
    let root = root()?;
    let mut v = Vec::new();
    for name in vm::list()? {
        if let Ok(cfg) = Config::load(&vm::mac_dir(&name)?)
            && uses(&cfg, gen_dir, &root)
        {
            v.push(name);
        }
    }
    Ok(v)
}

/// `agent-sim mac golden list`.
pub fn list() -> Result<String> {
    let root = root()?;
    let cur = current_in(&root);
    let mut out = String::new();
    for (name, dir) in list_in(&root) {
        let info = super::install::Golden::load(&dir)
            .map(|g| format!("macOS {}", g.macos))
            .unwrap_or_default();
        let users = users(&dir)?;
        out.push_str(&format!(
            "{name}{}\t{info}\t{}\n",
            if cur.as_deref() == Some(dir.as_path()) {
                " (current)"
            } else {
                ""
            },
            if users.is_empty() {
                "no Macs".to_string()
            } else {
                format!("Macs: {}", users.join(", "))
            }
        ));
    }
    if out.is_empty() {
        out.push_str("no golden image yet (`agent-sim mac install`)\n");
    }
    Ok(out.trim_end().to_string())
}

/// `agent-sim mac golden delete NAME`: refused for the current generation and for one a Mac stands on.
pub fn delete(name: &str) -> Result<String> {
    let root = root()?;
    let (_, dir) = list_in(&root)
        .into_iter()
        .find(|(n, _)| n == name)
        .with_context(|| format!("no golden generation {name:?} (`agent-sim mac golden list`)"))?;
    if current_in(&root).as_deref() == Some(dir.as_path()) {
        bail!("{name} is the current golden image; install a newer one first");
    }
    let users = users(&dir)?;
    if !users.is_empty() {
        bail!(
            "{name} is the base of {}: delete them first (`agent-sim mac delete NAME`)",
            users.join(", ")
        );
    }
    if dir == root {
        // the legacy image's files, not the directory of generations
        for f in [
            "disk.qcow2",
            "opencore.qcow2",
            "vars.qcow2",
            "OVMF_CODE.fd",
            "golden.json",
            "password",
        ] {
            let _ = std::fs::remove_file(root.join(f));
        }
    } else {
        std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    Ok(format!("deleted golden generation {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agent-sim-golden-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn image(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("disk.qcow2"), b"").unwrap();
        std::fs::write(dir.join("golden.json"), b"{}").unwrap();
    }

    fn cfg(golden: Option<&Path>, code: &Path) -> Config {
        Config {
            name: "m".into(),
            cpus: 4,
            memory_mib: 8192,
            ssh_port: 2230,
            width: 1920,
            height: 1080,
            display: vm::Display::Reims,
            mac_address: "52:54:00:00:00:01".into(),
            disk: "disk.qcow2".into(),
            opencore: "opencore.qcow2".into(),
            ovmf_code: code.to_string_lossy().into_owned(),
            ovmf_vars: "vars.qcow2".into(),
            installer: None,
            disk_bus: "sata".into(),
            user: "agent".into(),
            graphics_rom: None,
            checkpoints: false,
            seed: None,
            golden: golden.map(|g| g.to_string_lossy().into_owned()),
        }
    }

    #[test]
    fn generation_names_are_path_safe() {
        assert_eq!(
            generation_name("26.7.3 (25G342)", 1796266809),
            "26.7.3-25G342-1796266809"
        );
        assert_eq!(generation_name("  ", 5), "macos-5");
        assert!(!generation_name("a/b c", 1).contains('/'));
    }

    #[test]
    fn current_follows_the_link_and_a_new_generation_leaves_the_old_in_place() {
        let root = tmp("current");
        assert_eq!(current_in(&root), None);
        // an install from before generations: the image directly in golden/
        image(&root);
        assert_eq!(current_in(&root).as_deref(), Some(root.as_path()));
        // a new install: a generation beside it, and current pointing there
        let g1 = root.join("26.7.3-25G342-100");
        image(&g1);
        publish_in(&root, "26.7.3-25G342-100").unwrap();
        assert_eq!(current_in(&root).as_deref(), Some(g1.as_path()));
        assert!(
            root.join("disk.qcow2").is_file(),
            "the legacy image stays where its clones point"
        );
        let g2 = root.join("26.7.4-25H1-200");
        image(&g2);
        publish_in(&root, "26.7.4-25H1-200").unwrap();
        assert_eq!(current_in(&root).as_deref(), Some(g2.as_path()));
        assert!(
            g1.join("disk.qcow2").is_file(),
            "an older generation is never moved"
        );
        let names: Vec<String> = list_in(&root).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, [LEGACY, "26.7.3-25G342-100", "26.7.4-25H1-200"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_mac_uses_the_generation_it_was_made_from() {
        let root = Path::new("/h/golden");
        let g1 = root.join("26.7.3-25G342-100");
        let g2 = root.join("26.7.4-25H1-200");
        // recorded
        let m = cfg(Some(&g1), &g1.join("OVMF_CODE.fd"));
        assert!(uses(&m, &g1, root));
        assert!(!uses(&m, &g2, root));
        assert!(!uses(&m, root, root));
        // made before generations were recorded: its firmware's directory says which
        let legacy = cfg(None, &root.join("OVMF_CODE.fd"));
        assert!(uses(&legacy, root, root));
        assert!(!uses(&legacy, &g1, root));
        let older = cfg(None, &g1.join("OVMF_CODE.fd"));
        assert!(uses(&older, &g1, root));
        assert!(
            !uses(&older, root, root),
            "a generation inside golden/ is not the legacy image"
        );
    }
}
