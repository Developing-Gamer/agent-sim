//! Installing an app again after a change, as an agent does over and over: only the files that differ are put into the
//! app that is already on the phone.
//!
//! iOS's installer takes the whole app every time: it is copied into the phone and once more to its place, and the
//! phone registers it anew. Between two builds a handful of files differ, most often the app's code or its JavaScript,
//! and iOS keeps nothing of those. What it does keep (the name, the icon, the launch screen, the extensions, the
//! entitlements) changes only through its installer, so a build that touches any of that is installed as before.

use crate::device::Device;
use crate::ipa::Source;
use crate::phone;
use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Remembers which copy of `bundle` the phone's installer made (the container's folder, new at every install), so an
/// app is only ever updated in a place LaunchServices has registered. An app removed on the phone takes its folder
/// with it.
fn record(dev: &Device, bundle: &str) -> Result<PathBuf> {
    let key = crate::cmd::safe_bundle_key(bundle);
    Ok(phone::state_dir(dev)?.join(format!("installed-{key}")))
}

/// The installed copies of `bundle` that are in folders called `name` (Example.app).
fn copies(dev: &Device, bundle: &str, name: &std::ffi::OsStr) -> Vec<PathBuf> {
    std::fs::read_dir(phone::data_dir(dev).join("Containers/Bundle/Application"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(name))
        .filter(|p| crate::ipa::bundle_id(p).is_ok_and(|b| b == bundle))
        .collect()
}

/// After an install through the phone's installer: notes where the app is, unless it was `translated` ahead of its first
/// launch: that translation is of the program as it was installed. While the copy of before is still there too, only iOS
/// knows which of them counts, and nothing is noted either.
pub fn installed(dev: &Device, app: &crate::ipa::App, translated: bool) {
    let name = app.path.file_name().unwrap_or_default();
    let Ok(file) = record(dev, &app.bundle_id) else {
        return;
    };
    let _ = match copies(dev, &app.bundle_id, name).as_slice() {
        [at] if !translated => std::fs::write(file, at.as_os_str().as_encoded_bytes()),
        _ => std::fs::remove_file(file),
    };
}

/// Puts what differs into the installed app. None when the app has to go through the phone's installer: it is not
/// installed, or something iOS keeps of it changed.
pub fn update(dev: &Device, src: &Source) -> Result<Option<String>> {
    let Some(name) = src.app.file_name() else {
        return Ok(None);
    };
    let file = record(dev, &src.bundle_id)?;
    let Ok(noted) = std::fs::read_to_string(&file) else {
        return Ok(None);
    };
    let into = PathBuf::from(noted);
    if into.file_name() != Some(name) || !into.join("Info.plist").is_file() {
        return Ok(None);
    }
    let Some(plan) = compare(src, &into)? else {
        return Ok(None);
    };
    // as after any install, the app that runs is the new one: iOS ends the old one too
    if phone::processes(dev, |_, exe| exe == src.executable).is_ok_and(|p| !p.is_empty()) {
        crate::cmd::terminate(dev, &src.bundle_id)?;
    }
    // until all of it is there the installed app is neither build: ended here, the next install takes the whole app
    let _ = std::fs::remove_file(&file);
    plan.apply(src, &into)?;
    std::fs::write(&file, into.as_os_str().as_encoded_bytes())?;
    let all = plan.files;
    Ok(Some(match plan.new.len() + plan.gone.len() {
        0 => format!(
            "installed {} (the same {all} files as before)",
            src.bundle_id
        ),
        n => format!("installed {} ({n} of {all} files changed)", src.bundle_id),
    }))
}

/// What differs between a build and the installed app, by path in the app.
struct Plan {
    files: usize,
    new: Vec<PathBuf>,
    gone: Vec<PathBuf>,
}

impl Plan {
    fn apply(&self, src: &Source, into: &Path) -> Result<()> {
        for rel in &self.new {
            let to = into.join(rel);
            let dir = to.parent().context("a file without a folder")?;
            std::fs::create_dir_all(dir)?;
            // by rename: a process that still has the old file mapped keeps the old one
            let tmp = dir.join(format!(".agent-sim-new.{}", std::process::id()));
            let mode = std::fs::metadata(if to.exists() {
                to.clone()
            } else {
                src.app.join(rel)
            })?;
            std::fs::write(&tmp, src.read(rel)?)
                .and_then(|()| std::fs::set_permissions(&tmp, mode.permissions()))
                .and_then(|()| std::fs::rename(&tmp, &to))
                .with_context(|| format!("updating {}", rel.display()))?;
        }
        for rel in &self.gone {
            std::fs::remove_file(into.join(rel))?;
        }
        Ok(())
    }
}

/// Every file below `dir`, by its path in it; None when there is something else than files and folders.
fn files(dir: &Path) -> Result<Option<BTreeSet<PathBuf>>> {
    fn walk(top: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<bool> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                if !walk(top, &e.path(), out)? {
                    return Ok(false);
                }
            } else if t.is_file() {
                out.insert(e.path().strip_prefix(top)?.to_path_buf());
            } else {
                return Ok(false);
            }
        }
        Ok(true)
    }
    let mut out = BTreeSet::new();
    Ok(walk(dir, dir, &mut out)?.then_some(out))
}

/// Whether iOS keeps something of this file of an app, so that only its installer may change it. `names` are what
/// the app's Info.plist calls its icons and launch screens.
fn ios_keeps(rel: &Path, names: &[String]) -> bool {
    const FOLDERS: [&str; 5] = [
        "PlugIns",
        "Extensions",
        "SystemExtensions",
        "Watch",
        "AppClips",
    ];
    let parts: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
    let file = parts.last().map_or("", |p| p.as_ref());
    // an icon is a picture at the top of the app, a launch screen a folder there or in a language's folder
    let named = |p: &str| {
        names.iter().any(|n| p.starts_with(n.as_str()))
            && [".png", ".jpg", ".storyboardc", ".nib"]
                .iter()
                .any(|e| p.ends_with(e))
    };
    FOLDERS.contains(&parts[0].as_ref())
        || rel == Path::new("Assets.car")
        || file == "Info.plist"
        || file == "embedded.mobileprovision"
        || file.starts_with("InfoPlist.")
        || parts
            .iter()
            .any(|p| p.ends_with(".appintents") || p.ends_with(".intentdefinition"))
        || named(&parts[0])
        || parts[0].ends_with(".lproj") && parts.get(1).is_some_and(|p| named(p))
}

/// The languages of an app (iOS lists them in Settings).
fn languages(files: &BTreeSet<PathBuf>) -> BTreeSet<&Path> {
    files
        .iter()
        .filter_map(|f| f.iter().next().map(Path::new))
        .filter(|d| d.extension().is_some_and(|e| e == "lproj"))
        .collect()
}

/// What to do to turn the installed app into this build; None when that is the phone's installer's work.
fn compare(src: &Source, into: &Path) -> Result<Option<Plan>> {
    let (Some(ours), Some(theirs)) = (files(&src.app)?, files(into)?) else {
        return Ok(None);
    };
    let names = src.names_ios_reads()?;
    let gone: Vec<_> = theirs.difference(&ours).cloned().collect();
    let added = ours.difference(&theirs);
    if gone.iter().chain(added).any(|f| ios_keeps(f, &names))
        || languages(&ours) != languages(&theirs)
    {
        return Ok(None);
    }
    // the content of all of them, a few at a time: the file times say nothing about a build unpacked just now
    let list: Vec<&PathBuf> = ours.iter().collect();
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    let found: Vec<Result<Option<Vec<PathBuf>>>> = std::thread::scope(|s| {
        let work = || {
            let mut new = Vec::new();
            while let Some(rel) = list.get(next.fetch_add(1, Ordering::Relaxed)) {
                let old = into.join(rel);
                if !theirs.contains(*rel) {
                    new.push(rel.to_path_buf());
                    continue;
                }
                let bytes = src.read(rel)?;
                if same(&bytes, &old)? {
                    continue;
                }
                if ios_keeps(rel, &names)
                    || crate::ipa::entitlements(&bytes)
                        != crate::ipa::entitlements(&std::fs::read(&old)?)
                {
                    next.store(list.len(), Ordering::Relaxed);
                    return Ok(None);
                }
                new.push(rel.to_path_buf());
            }
            Ok(Some(new))
        };
        let all: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        all.into_iter()
            .map(|t| t.join().expect("comparing an app"))
            .collect()
    });
    let mut new = Vec::new();
    for part in found {
        match part? {
            Some(p) => new.extend(p),
            None => return Ok(None),
        }
    }
    new.sort();
    Ok(Some(Plan {
        files: list.len(),
        new,
        gone,
    }))
}

fn same(bytes: &[u8], file: &Path) -> Result<bool> {
    let mut f = std::fs::File::open(file)?;
    if f.metadata()?.len() != bytes.len() as u64 {
        return Ok(false);
    }
    let mut buf = vec![0u8; bytes.len().min(1 << 20)];
    for part in bytes.chunks(1 << 20) {
        let b = &mut buf[..part.len()];
        f.read_exact(b)?;
        if b != part {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = r#"<plist version="1.0"><dict>
        <key>CFBundleIdentifier</key><string>com.example.app</string>
        <key>CFBundleExecutable</key><string>Example</string>
        <key>UILaunchStoryboardName</key><string>SplashScreen</string>
        <key>CFBundleIcons</key><dict><key>CFBundlePrimaryIcon</key><dict>
        <key>CFBundleIconFiles</key><array><string>AppIcon60x60</string></array></dict></dict></dict></plist>"#;

    /// A program with these entitlements in its signature.
    fn program(code: &[u8], entitlements: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [0xFEED_FACFu32, 0x0100_000C, 0, 2, 1, 16, 0, 0] {
            b.extend(v.to_le_bytes());
        }
        let at = 48 + code.len() as u32;
        for v in [0x1du32, 16, at, 28 + entitlements.len() as u32] {
            b.extend(v.to_le_bytes());
        }
        b.extend(code);
        let len = 8 + entitlements.len() as u32;
        for v in [0xFADE_0CC0u32, 20 + len, 1, 5, 20, 0xFADE_7171, len] {
            b.extend(v.to_be_bytes());
        }
        b.extend(entitlements);
        b
    }

    /// A build and the installed app it was: the same files in two folders.
    fn build(name: &str) -> (Source, PathBuf) {
        let d = std::env::temp_dir().join(format!("agent-sim-re-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, into) = (d.join("build/Example.app"), d.join("phone/Example.app"));
        for app in [&src, &into] {
            for (file, bytes) in [
                ("Info.plist", INFO.as_bytes()),
                ("Example", &program(b"code", b"one")),
                ("main.jsbundle", b"var a = 1"),
                ("assets/a.png", b"a"),
                ("assets/b.png", b"b"),
                ("en.lproj/Localizable.strings", b"x"),
            ] {
                put(app, file, bytes);
            }
        }
        (crate::ipa::open(&src).unwrap(), into)
    }

    fn put(app: &Path, file: &str, bytes: &[u8]) {
        let f = app.join(file);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, bytes).unwrap();
    }

    #[test]
    fn only_what_differs_is_replaced() {
        use std::os::unix::fs::MetadataExt;
        let (src, into) = build("differs");
        assert!(compare(&src, &into).unwrap().unwrap().new.is_empty());
        put(&src.app, "main.jsbundle", b"var a = 2");
        put(&src.app, "Example", &program(b"new code", b"one"));
        put(&src.app, "assets/new/c.png", b"c");
        std::fs::remove_file(src.app.join("assets/b.png")).unwrap();
        let inode = |f: &str| std::fs::metadata(into.join(f)).unwrap().ino();
        let kept = inode("assets/a.png");
        let plan = compare(&src, &into).unwrap().unwrap();
        assert_eq!((plan.files, plan.new.len(), plan.gone.len()), (6, 3, 1));
        plan.apply(&src, &into).unwrap();
        let after = compare(&src, &into).unwrap().unwrap();
        assert!(after.new.is_empty() && after.gone.is_empty());
        assert_eq!(files(&src.app).unwrap(), files(&into).unwrap());
        assert_eq!(inode("assets/a.png"), kept);
    }

    #[test]
    fn what_ios_keeps_goes_through_its_installer() {
        let info = INFO.replace("Example", "Other");
        let signed = program(b"code", b"two");
        for (file, bytes) in [
            ("Info.plist", info.as_bytes()),
            ("Example", &signed),
            ("Assets.car", b"new"),
            ("AppIcon60x60@2x.png", b"new"),
            ("SplashScreen.storyboardc/view.nib", b"new"),
            ("en.lproj/SplashScreen.storyboardc/view.nib", b"new"),
            ("en.lproj/InfoPlist.strings", b"new"),
            ("de.lproj/Localizable.strings", b"new"),
            ("PlugIns/Widget.appex/Widget", b"new"),
            ("Metadata.appintents/extract.actionsdata", b"new"),
        ] {
            let (src, into) = build("keeps");
            put(&src.app, file, bytes);
            assert!(compare(&src, &into).unwrap().is_none(), "{file}");
        }
    }
}
