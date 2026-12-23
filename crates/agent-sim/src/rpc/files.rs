//! Files that cross the protocol: apps a caller uploads, and what a command hands back. A caller knows both by a random
//! id and never by a path.

use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long an upload waits for its install, and an artifact for its download.
const KEPT: Duration = Duration::from_secs(15 * 60);
/// How many of each are kept; the oldest goes first.
const COUNT: usize = 16;

pub struct Files {
    dir: PathBuf,
    uploads: Mutex<Vec<(String, Instant)>>,
    artifacts: Mutex<Vec<(String, Instant, Bytes)>>,
}

/// An upload while it arrives. Its file goes with it unless `keep_upload` takes it over.
pub struct Upload {
    pub file: std::fs::File,
    id: Option<String>,
    path: PathBuf,
}

impl Drop for Upload {
    fn drop(&mut self) {
        if self.id.is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Files {
    /// Keeps files in `dir`, which only this user reads; what an earlier run left there goes.
    pub fn new(dir: PathBuf) -> Result<Self> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("making {}", dir.display()))?;
        Ok(Self {
            dir,
            uploads: Mutex::default(),
            artifacts: Mutex::default(),
        })
    }

    pub fn new_upload(&self) -> Result<Upload> {
        let id = crate::random_token()?;
        let path = self.dir.join(&id);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .context("keeping the upload")?;
        Ok(Upload {
            file,
            id: Some(id),
            path,
        })
    }

    pub fn keep_upload(&self, mut new: Upload) -> String {
        let id = new.id.take().unwrap_or_default();
        let mut all = self.uploads.lock().unwrap_or_else(PoisonError::into_inner);
        all.push((id.clone(), Instant::now()));
        let old = all.len().saturating_sub(COUNT);
        let mut n = 0;
        all.retain(|(id, since)| {
            n += 1;
            let keep = n > old && since.elapsed() < KEPT;
            if !keep {
                let _ = std::fs::remove_file(self.dir.join(id));
            }
            keep
        });
        id
    }

    /// Unpacks an upload and returns the .app folder in it. The upload is used up; the folder goes when the result is
    /// dropped.
    pub fn unpack(&self, id: &str) -> Result<Unpacked> {
        // an id that is not in the list never becomes a path
        let known = {
            let mut all = self.uploads.lock().unwrap_or_else(PoisonError::into_inner);
            let at = all.iter().position(|(known, _)| known == id);
            at.map(|i| all.remove(i).0)
        };
        let Some(id) = known else {
            bail!("there is no such upload (any more); send the app again");
        };
        let archive = self.dir.join(&id);
        let mut out = Unpacked {
            dir: self.dir.join(format!("{id}-app")),
            app: PathBuf::new(),
        };
        std::fs::create_dir(&out.dir)?;
        let app = crate::ipa::archive_kind(&archive)
            .and_then(|kind| crate::ipa::unpack(&archive, kind, &out.dir))
            .and_then(|()| crate::ipa::find_app(&out.dir))
            .and_then(|app| contained(&app).map(|()| app))
            // (what failed names the file by its id, which says nothing to the caller, and offers a URL, which this
            // does not take)
            .map_err(|e| {
                let said = format!("{e:#}").replace(&archive.display().to_string(), "the upload");
                let said = said.split("; install also takes").next();
                anyhow::anyhow!("{}", said.unwrap_or_default())
            });
        let _ = std::fs::remove_file(&archive);
        out.app = app?;
        Ok(out)
    }

    pub fn keep_artifact(&self, bytes: Vec<u8>) -> Result<String> {
        let id = crate::random_token()?;
        let mut all = self
            .artifacts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, since, _)| since.elapsed() < KEPT);
        if all.len() >= COUNT {
            all.remove(0);
        }
        all.push((id.clone(), Instant::now(), bytes.into()));
        Ok(id)
    }

    pub fn artifact(&self, id: &str) -> Option<Bytes> {
        let all = self
            .artifacts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.iter()
            .find(|(known, since, _)| known == id && since.elapsed() < KEPT)
            .map(|(_, _, bytes)| bytes.clone())
    }

    #[cfg(test)]
    pub fn uploads_on_disk(&self) -> usize {
        std::fs::read_dir(&self.dir).unwrap().count()
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub struct Unpacked {
    dir: PathBuf,
    pub app: PathBuf,
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Refuses a link that leads out of the app, and anything that is not a file, a folder or a link. The app came from a
/// caller; a file of this machine it links to would be read here and copied onto the phone, where the app has it.
fn contained(app: &Path) -> Result<()> {
    fn look(dir: &Path, root: &Path) -> Result<()> {
        for e in std::fs::read_dir(dir)? {
            let (path, kind) = {
                let e = e?;
                (e.path(), e.file_type()?)
            };
            let name = path.strip_prefix(root).unwrap_or(&path).display();
            if kind.is_dir() {
                look(&path, root)?;
            } else if kind.is_symlink() {
                if !std::fs::canonicalize(&path).is_ok_and(|to| to.starts_with(root)) {
                    bail!("the app holds a link that leads out of it: {name}");
                }
            } else if !kind.is_file() {
                bail!("the app holds something that is not a file: {name}");
            }
        }
        Ok(())
    }
    let root = std::fs::canonicalize(app)?;
    look(&root, &root)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    /// Files in a folder of the test's own.
    pub fn files() -> Files {
        let name = format!("agent-sim-rpc-{}", crate::random_token().unwrap());
        Files::new(std::env::temp_dir().join(name)).unwrap()
    }

    pub fn upload(f: &Files, bytes: &[u8]) -> String {
        let mut new = f.new_upload().unwrap();
        new.file.write_all(bytes).unwrap();
        f.keep_upload(new)
    }

    /// A tar.gz as the client sends an .app folder, made by `make` in an empty folder.
    pub fn archive(f: &Files, make: impl Fn(&Path)) -> Vec<u8> {
        let dir = f.dir.join("source");
        std::fs::create_dir(&dir).unwrap();
        make(&dir);
        let out = std::process::Command::new("tar")
            .args(["-czf", "-", "-C"])
            .arg(&dir)
            .arg(".")
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        out.stdout
    }

    #[test]
    fn an_upload_is_unpacked_once() {
        let f = files();
        let bytes = archive(&f, |d| {
            std::fs::create_dir(d.join("Demo.app")).unwrap();
            std::fs::write(d.join("Demo.app/Info.plist"), "x").unwrap();
            std::os::unix::fs::symlink("Info.plist", d.join("Demo.app/Inside")).unwrap();
        });
        let id = upload(&f, &bytes);
        let got = f.unpack(&id).unwrap();
        assert!(got.app.ends_with("Demo.app") && got.app.join("Info.plist").is_file());
        assert!(f.unpack(&id).is_err());
        drop(got);
        assert_eq!(f.uploads_on_disk(), 0);
    }

    #[test]
    fn a_path_is_no_upload() {
        let f = files();
        for id in ["", ".", "..", "/etc/passwd", "../x"] {
            let e = f.unpack(id).err().unwrap();
            assert!(e.to_string().contains("no such upload"), "{id}: {e}");
        }
    }

    #[test]
    fn an_app_that_reaches_out_of_itself_is_refused() {
        let f = files();
        for (to, ok) in [
            ("/etc/hostname", false),
            ("../../../../etc/hostname", false),
            ("..", false),
            ("nowhere", false),
            ("real", true),
        ] {
            let bytes = archive(&f, |d| {
                std::fs::create_dir(d.join("Demo.app")).unwrap();
                std::fs::write(d.join("Demo.app/real"), "x").unwrap();
                std::os::unix::fs::symlink(to, d.join("Demo.app/Info.plist")).unwrap();
            });
            let got = f.unpack(&upload(&f, &bytes));
            assert_eq!(got.is_ok(), ok, "{to}");
        }
        assert_eq!(f.uploads_on_disk(), 0);
    }

    #[test]
    fn a_file_that_is_no_app_is_named_the_upload() {
        let f = files();
        let e = f.unpack(&upload(&f, b"hello")).err().unwrap().to_string();
        assert_eq!(
            e,
            "the upload is not an .ipa or an archive (zip, tar or tar.gz)"
        );
    }

    #[test]
    fn the_oldest_goes_first() {
        let f = files();
        let ids: Vec<String> = (0..COUNT + 2).map(|_| upload(&f, b"x")).collect();
        assert_eq!(f.uploads_on_disk(), COUNT);
        assert!(!f.dir.join(&ids[1]).exists() && f.dir.join(&ids[2]).exists());
        let ids: Vec<String> = (0..COUNT + 1)
            .map(|i| f.keep_artifact(vec![i as u8]).unwrap())
            .collect();
        assert_eq!(f.artifact(&ids[0]), None);
        assert_eq!(f.artifact(&ids[1]).as_deref(), Some(&[1u8][..]));
    }

    #[test]
    fn nothing_is_left_behind() {
        let f = files();
        upload(&f, b"x");
        let dir = f.dir.clone();
        drop(f);
        assert!(!dir.exists());
    }
}
