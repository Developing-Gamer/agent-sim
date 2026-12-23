//! Writes the files of a runtime's volume to a directory, on every core.
//!
//! A runtime is about 590,000 names in 230,000 directories, nearly all of them small files, and a few files of 2 GB.
//! Files are written in the order their data lies in the image, so that each piece of the image is decoded once; big
//! files are split between the threads.
use super::apfs::{Inode, Volume, parallel};
use super::image::{Image, ReadAt};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::CString;
use std::fs::{DirBuilder, File, OpenOptions, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The volume's root directory
const ROOT: u64 = 2;
const KIND: u32 = 0o170000;
const DIRECTORY: u32 = 0o040000;
const REGULAR: u32 = 0o100000;
const LINK: u32 = 0o120000;
/// Files from this size on are written in parts of it
const PART: u64 = 8 << 20;
/// Small files and directories are handed to a thread this many at a time, or this many bytes
const BATCH: (usize, u64) = (64, 4 << 20);

struct Name<'a> {
    /// index of its directory
    dir: usize,
    name: &'a str,
    inode: &'a Inode,
}

/// A file: all of its names
type Names<'a> = &'a [Name<'a>];

/// Unpacks `volume` into the new directory `out`. An absolute link points into the runtime it is in (`RuntimeRoot`),
/// as it does for the programs of the simulator, whose root that is; here it becomes a relative one.
pub fn unpack(image: &Image, volume: &Volume, out: &Path, workers: usize) -> Result<()> {
    create_dir(out)?;
    let mut dirs = vec![(out.to_path_buf(), volume.inode(ROOT)?)];
    let (mut names, mut links, mut level) = (Vec::new(), Vec::new(), 0..1);
    while !level.is_empty() {
        let mut next = Vec::new();
        for dir in level {
            for e in volume.entries_of(dirs[dir].1.id) {
                let inode = volume.inode(e.id)?;
                let name = Name {
                    dir,
                    name: &e.name,
                    inode,
                };
                match inode.mode & KIND {
                    DIRECTORY => next.push((dirs[dir].0.join(name.name), inode)),
                    REGULAR => names.push(name),
                    LINK => links.push(name),
                    m => bail!("{} has a mode not known here ({m:o})", name.name),
                }
            }
        }
        parallel(next.len().div_ceil(BATCH.0), workers, |i| {
            for (path, inode) in next.iter().skip(i * BATCH.0).take(BATCH.0) {
                create_dir(path)?;
                // x86Sim writes into the runtime later, whatever a directory's mode says
                set_mode(path, inode.mode | 0o700, 0o755)?;
            }
            Ok(())
        })?;
        level = dirs.len()..dirs.len() + next.len();
        dirs.append(&mut next);
    }

    names.sort_unstable_by_key(|n| n.inode.id);
    let mut files: Vec<Names> = names.chunk_by(|a, b| a.inode.id == b.inode.id).collect();
    let found = [files.len() as u64, dirs.len() as u64, links.len() as u64];
    ensure!(
        found[0] == volume.counts[0] && found[2] == volume.counts[2],
        "found {found:?} files, directories and links in a runtime that says it has {:?}",
        volume.counts
    );
    files.sort_by_cached_key(|f| volume.extents_of(f[0].inode).first().map_or(0, |e| e.disk));

    let path = |n: &Name| dirs[n.dir].0.join(n.name);
    // what is left to do once a file's data is there
    let finish = |file: Names, first: &Path| -> Result<()> {
        set_mode(first, file[0].inode.mode, 0o644)?;
        set_time(first, file[0].inode)?;
        for more in &file[1..] {
            let to = path(more);
            std::fs::hard_link(first, &to).with_context(|| format!("linking {}", to.display()))?;
        }
        Ok(())
    };
    enum Task<'a> {
        Files(&'a [Names<'a>]),
        /// a part of a file, and how many of the file's are not written yet
        Part(Names<'a>, u64, usize),
    }
    let big: Vec<Names> = files
        .iter()
        .copied()
        .filter(|f| f[0].inode.size >= PART)
        .collect();
    let left: Vec<AtomicU64> = big
        .iter()
        .map(|f| f[0].inode.size.div_ceil(PART).into())
        .collect();
    parallel(big.len(), workers, |i| {
        Ok(create(&path(&big[i][0]))?.set_len(big[i][0].inode.size)?)
    })?;
    let (mut tasks, mut rest, mut nth) = (Vec::new(), &files[..], 0);
    while let Some(f) = rest.first() {
        let mut bytes = f[0].inode.size;
        let mut n = 1;
        if bytes >= PART {
            tasks.extend((0..bytes.div_ceil(PART)).map(|p| Task::Part(f, p * PART, nth)));
            nth += 1;
        } else {
            while let Some(g) = rest.get(n)
                && n < BATCH.0
                && bytes < BATCH.1
                && g[0].inode.size < PART
            {
                bytes += g[0].inode.size;
                n += 1;
            }
            tasks.push(Task::Files(&rest[..n]));
        }
        rest = &rest[n..];
    }
    // tasks are in the order of their data in the image, which need not keep what is before them
    let start = |inode: &Inode, at: u64| {
        let extents = volume.extents_of(inode);
        match extents.iter().find(|e| at < e.at + e.len && e.disk != 0) {
            Some(e) => image.reached(e.disk + at.saturating_sub(e.at)),
            None => Ok(()),
        }
    };
    parallel(tasks.len(), workers, |i| {
        let mut data = Vec::new();
        let write = |to: File, at: u64, data: &[u8], path: &Path| {
            to.write_all_at(data, at)
                .with_context(|| format!("writing {}", path.display()))
        };
        match tasks[i] {
            Task::Files(files) => {
                start(files[0][0].inode, 0)?;
                for file in files {
                    let (inode, path) = (file[0].inode, path(&file[0]));
                    data.resize(inode.size as usize, 0);
                    read(image, volume, inode, 0, &mut data)?;
                    write(create(&path)?, 0, &data, &path)?;
                    finish(file, &path)?;
                }
            }
            Task::Part(file, at, nth) => {
                let (inode, path) = (file[0].inode, path(&file[0]));
                start(inode, at)?;
                data.resize(PART.min(inode.size - at) as usize, 0);
                read(image, volume, inode, at, &mut data)?;
                write(
                    OpenOptions::new().write(true).open(&path)?,
                    at,
                    &data,
                    &path,
                )?;
                if left[nth].fetch_sub(1, Ordering::AcqRel) == 1 {
                    finish(file, &path)?;
                }
            }
        }
        Ok(())
    })?;
    for l in &links {
        let path = path(l);
        symlink(inside(&path, volume.link_of(l.inode.id)?), &path)
            .with_context(|| format!("linking {}", path.display()))?;
        set_time(&path, l.inode)?;
    }
    // last: writing into a directory changes its time
    parallel(dirs.len().div_ceil(BATCH.0), workers, |i| {
        let mut some = dirs.iter().skip(i * BATCH.0).take(BATCH.0);
        some.try_for_each(|(path, inode)| set_time(path, inode))
    })?;
    Ok(())
}

/// Makes a directory that only its owner may write to: with the usual umask of Ubuntu its group could, too.
fn create_dir(path: &Path) -> Result<()> {
    let d = DirBuilder::new().mode(0o755).create(path);
    d.with_context(|| format!("creating {}", path.display()))
}

fn create(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path);
    f.with_context(|| format!("creating {}", path.display()))
}

/// Gives a path the permissions of `mode`, unless they are the ones it was made with. Only its owner may write to it:
/// some of Apple's files are for their group too, and x86Sim refuses programs that others can change.
fn set_mode(path: &Path, mode: u32, made: u32) -> Result<()> {
    let mode = mode & 0o755;
    if mode != made {
        std::fs::set_permissions(path, Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Sets when a file, directory or link was modified: x86Sim checks the times of the programs it has pre-translated,
/// and the caches Apple ships in a runtime are compared with the times of what they were made from.
fn set_time(path: &Path, inode: &Inode) -> Result<()> {
    let to = CString::new(path.as_os_str().as_bytes())?;
    let time = libc::timespec {
        tv_sec: (inode.modified / 1_000_000_000) as i64,
        tv_nsec: (inode.modified % 1_000_000_000) as i64,
    };
    // SAFETY: the path is NUL-terminated and the array has the two times the call reads
    #[allow(unsafe_code)]
    let r = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            to.as_ptr(),
            [time, time].as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    ensure!(
        r == 0,
        "setting the time of {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
    Ok(())
}

/// Fills `buf` with the file's bytes from `at` on; what no extent covers is zero
fn read(image: &Image, volume: &Volume, inode: &Inode, at: u64, buf: &mut [u8]) -> Result<()> {
    ensure!(
        !inode.compressed,
        "a compressed file, which is not supported here"
    );
    buf.fill(0);
    let end = at + buf.len() as u64;
    for e in volume.extents_of(inode) {
        let (from, to) = (e.at.max(at), (e.at + e.len).min(end));
        if from < to && e.disk != 0 {
            image.fill(
                e.disk + (from - e.at),
                &mut buf[(from - at) as usize..(to - at) as usize],
            )?;
        }
    }
    Ok(())
}

/// Where a link at `path` points: a path from the root of the runtime it is in becomes one relative to the link
fn inside(path: &Path, target: &str) -> PathBuf {
    let mut from = path.components().map(|c| c.as_os_str());
    if !target.starts_with('/') || !from.any(|c| c == "RuntimeRoot") {
        return target.into();
    }
    let from: Vec<_> = from.collect();
    if from.is_empty() {
        return target.into();
    }
    let to: Vec<_> = Path::new(target)
        .components()
        .skip(1)
        .map(|c| c.as_os_str())
        .collect();
    // the directories the link and its target are both in
    let dirs = &from[..from.len() - 1];
    let same = dirs.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..".as_ref(), dirs.len() - same);
    up.chain(to[same..].iter().copied()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_stay_inside_the_runtime() {
        let link =
            |path: &str, target: &str| inside(Path::new(path), target).to_str().unwrap().to_owned();
        assert_eq!(
            link("/x/RuntimeRoot/usr/lib/a", "/System/B"),
            "../../System/B"
        );
        assert_eq!(
            link("/x/RuntimeRoot/usr/lib/a", "/usr/share/b"),
            "../share/b"
        );
        assert_eq!(link("/x/RuntimeRoot/usr/lib/a", "b"), "b");
        assert_eq!(link("/x/RuntimeRoot/tmp", "/private/tmp"), "private/tmp");
        assert_eq!(link("/x/RuntimeRoot/a/b", "/a/b/c"), "b/c");
        assert_eq!(link("/x/RuntimeRoot/a/b", "/"), "..");
        assert_eq!(link("/x/y/z", "/etc"), "/etc");
    }
}
