//! A read-only APFS volume, as far as unpacking a simulator runtime needs it: directories, files, symbolic links.
//!
//! Everything is in B-trees of 4 KB nodes. The container's object map says where the volume is, the volume's own map
//! where the nodes of its file system tree are, and that tree has a record for every inode, directory entry, extended
//! attribute and extent, sorted by the object they belong to. The whole tree is read, a level at a time and in the
//! order its nodes lie on the disk, on several threads.
use super::image::ReadAt;
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Runs `f` for 0..n on `workers` threads and returns the results in order
pub fn parallel<T: Send>(
    n: usize,
    workers: usize,
    f: impl Fn(usize) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let next = AtomicUsize::new(0);
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let mut out: Vec<(usize, T)> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..workers.min(n))
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            return mine;
                        }
                        match f(i) {
                            Ok(t) => mine.push((i, t)),
                            Err(e) => {
                                next.store(n, Ordering::Relaxed);
                                failed.lock().unwrap().get_or_insert(e);
                            }
                        }
                    }
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("a worker panicked"))
            .collect()
    });
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }
    out.sort_unstable_by_key(|(i, _)| *i);
    Ok(out.into_iter().map(|(_, t)| t).collect())
}

fn int(b: &[u8], at: usize, len: usize) -> Result<u64> {
    let b = b.get(at..at + len).context("a truncated APFS record")?;
    Ok(b.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b)))
}

/// A B-tree node: a table of where each key and value is, keys from its end on, values from the node's end back
struct Node<'a> {
    b: &'a [u8],
    level: u64,
    count: usize,
    fixed: bool,
    table: usize,
    keys: usize,
    values: usize,
}

impl<'a> Node<'a> {
    fn new(b: &'a [u8]) -> Result<Self> {
        let flags = int(b, 32, 2)?;
        let (at, len) = (int(b, 40, 2)? as usize, int(b, 42, 2)? as usize);
        Ok(Node {
            b,
            level: int(b, 34, 2)?,
            count: int(b, 36, 4)? as usize,
            fixed: flags & 4 != 0,
            table: 56 + at,
            keys: 56 + at + len,
            // a root node ends with 40 bytes about the tree
            values: b.len() - if flags & 1 != 0 { 40 } else { 0 },
        })
    }

    /// Key and value `i`; a slice may go on past its record in a node with records of a fixed size
    fn get(&self, i: usize) -> Result<(&'a [u8], &'a [u8])> {
        let (k, klen, v, vlen) = if self.fixed {
            let e = self.table + i * 4;
            (int(self.b, e, 2)?, None, int(self.b, e + 2, 2)?, None)
        } else {
            let e = self.table + i * 8;
            let n = |at| int(self.b, e + at, 2);
            (n(0)?, Some(n(2)? as usize), n(4)?, Some(n(6)? as usize))
        };
        let from = |at: usize, len: Option<usize>, end: usize| {
            self.b
                .get(at..len.map_or(end, |l| at + l))
                .context("a record outside its APFS node")
        };
        let v = self
            .values
            .checked_sub(v as usize)
            .context("a record outside its APFS node")?;
        Ok((
            from(self.keys + k as usize, klen, self.b.len())?,
            from(v, vlen, self.values)?,
        ))
    }
}

pub struct Inode {
    pub id: u64,
    /// whose extents hold its data
    pub data: u64,
    pub mode: u32,
    pub size: u64,
    /// nanoseconds since 1970
    pub modified: u64,
    pub compressed: bool,
}

pub struct Entry {
    pub parent: u64,
    pub id: u64,
    pub name: Box<str>,
}

pub struct Extent {
    pub data: u64,
    /// offset in the file
    pub at: u64,
    pub len: u64,
    /// offset in the partition (0: a hole)
    pub disk: u64,
}

/// Every record that matters, each kind sorted by the object it belongs to
#[derive(Default)]
pub struct Volume {
    pub inodes: Vec<Inode>,
    pub entries: Vec<Entry>,
    pub extents: Vec<Extent>,
    pub links: Vec<(u64, Box<str>)>,
    /// what the volume says it holds: files, directories, symbolic links
    pub counts: [u64; 3],
}

struct Reader<'a> {
    disk: &'a dyn ReadAt,
    block: usize,
    workers: usize,
}

const PHYSICAL: u64 = 0x4000_0000;

impl Reader<'_> {
    fn node(&self, block: u64) -> Result<Vec<u8>> {
        self.disk.bytes(block * self.block as u64, self.block)
    }

    /// Reads the tree whose root is in block `root` and calls `leaf` on its leaves; the results are in key order.
    /// `place` turns a child's object into its block.
    fn walk<T: Send>(
        &self,
        root: u64,
        place: &(dyn Fn(u64) -> Result<u64> + Sync),
        leaf: &(dyn Fn(&Node) -> Result<T> + Sync),
    ) -> Result<Vec<T>> {
        let mut level = vec![root];
        loop {
            enum Got<T> {
                Children(Vec<u64>),
                Leaf(T),
            }
            let mut order: Vec<usize> = (0..level.len()).collect();
            order.sort_unstable_by_key(|i| level[*i]);
            let mut got = parallel(order.len(), self.workers, |i| {
                let b = self.node(level[order[i]])?;
                let n = Node::new(&b)?;
                let got = if n.level == 0 {
                    Got::Leaf(leaf(&n)?)
                } else {
                    Got::Children(
                        (0..n.count)
                            .map(|i| place(int(n.get(i)?.1, 0, 8)?))
                            .collect::<Result<_>>()?,
                    )
                };
                Ok((order[i], got))
            })?;
            got.sort_unstable_by_key(|(i, _)| *i);
            let (mut next, mut leaves) = (Vec::new(), Vec::new());
            for (_, g) in got {
                match g {
                    Got::Children(c) => next.extend(c),
                    Got::Leaf(l) => leaves.push(l),
                }
            }
            if next.is_empty() {
                return Ok(leaves);
            }
            ensure!(leaves.is_empty(), "an uneven APFS tree");
            level = next;
        }
    }

    /// The object map in block `at`: the block of each object, in its latest version
    fn map(&self, at: u64) -> Result<HashMap<u64, u64>> {
        let map = self.node(at)?;
        let leaves = self.walk(int(&map, 48, 8)?, &Ok, &|n| {
            (0..n.count)
                .map(|i| {
                    n.get(i)
                        .and_then(|(k, v)| Ok((int(k, 0, 8)?, int(v, 8, 8)?)))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        // sorted by object, then version: the last one stays
        Ok(leaves.into_iter().flatten().collect())
    }
}

fn text(b: &[u8]) -> Result<Box<str>> {
    let b = b.strip_suffix(&[0]).unwrap_or(b);
    Ok(std::str::from_utf8(b)
        .context("a name that is not UTF-8")?
        .into())
}

impl Volume {
    /// Reads the container's only volume from the partition `disk`
    pub fn read(disk: &dyn ReadAt, workers: usize) -> Result<Volume> {
        let magic = |b: &[u8]| b.get(32..36).map(<[u8]>::to_vec);
        let first = disk.bytes(0, 4096)?;
        ensure!(
            magic(&first).as_deref() == Some(b"NXSB"),
            "not an APFS container"
        );
        let block = int(&first, 36, 4)? as usize;
        ensure!(
            (4096..=65536).contains(&block),
            "odd APFS block size {block}"
        );
        let r = Reader {
            disk,
            block,
            workers,
        };
        // block 0 may be out of date: the checkpoint area has the latest superblock
        let mut container = first;
        for i in 0..int(&container, 104, 4)? & 0x7fff_ffff {
            let b = r.node(int(&container, 112, 8)? + i)?;
            if magic(&b).as_deref() == Some(b"NXSB") && int(&b, 16, 8)? > int(&container, 16, 8)? {
                container = b;
            }
        }
        let volumes = r
            .map(int(&container, 160, 8)?)
            .context("the APFS container's map")?;
        let volume = *volumes
            .get(&int(&container, 184, 8)?)
            .context("the APFS container has no volume")?;
        let volume = r.node(volume)?;
        ensure!(
            magic(&volume).as_deref() == Some(b"APSB"),
            "not an APFS volume"
        );
        let features = int(&volume, 56, 8)?;
        // names are hashed in the keys when they compare without case or normalization
        let hashed = features & 9 != 0;
        // a sealed volume keeps its extents in a tree of their own
        let sealed = features & 0x20 != 0;
        let map = r
            .map(int(&volume, 128, 8)?)
            .context("the APFS volume's map")?;
        ensure!(
            int(&volume, 116, 4)? & PHYSICAL == 0,
            "an unknown kind of APFS file system tree"
        );
        let root = int(&volume, 136, 8)?;
        // the nodes of a sealed volume's tree count their children from its root
        let base = if sealed { root } else { 0 };
        let place = |object: u64| {
            map.get(&(base + object))
                .copied()
                .context("an APFS object that is not in the map")
        };
        let leaves = r.walk(place(root - base)?, &place, &|n| records(n, hashed))?;
        let mut all = Volume {
            counts: [
                int(&volume, 184, 8)?,
                int(&volume, 192, 8)?,
                int(&volume, 200, 8)?,
            ],
            ..Default::default()
        };
        for l in leaves {
            all.inodes.extend(l.inodes);
            all.entries.extend(l.entries);
            all.extents.extend(l.extents);
            all.links.extend(l.links);
        }
        if sealed {
            ensure!(
                int(&volume, 1040, 4)? & PHYSICAL != 0,
                "an unknown kind of APFS extent tree"
            );
            let extents = r.walk(int(&volume, 1032, 8)?, &Ok, &|n| {
                (0..n.count)
                    .map(|i| {
                        n.get(i)
                            .and_then(|(k, v)| extent(int(k, 0, 8)?, int(k, 8, 8)?, v))
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            all.extents = extents.into_iter().flatten().collect();
        }
        for e in &mut all.extents {
            e.disk *= block as u64;
        }
        Ok(all)
    }

    pub fn inode(&self, id: u64) -> Result<&Inode> {
        let i = self
            .inodes
            .binary_search_by_key(&id, |i| i.id)
            .ok()
            .context("a directory entry without its inode")?;
        Ok(&self.inodes[i])
    }

    pub fn extents_of(&self, i: &Inode) -> &[Extent] {
        let from = self.extents.partition_point(|e| e.data < i.data);
        let n = self.extents[from..].partition_point(|e| e.data == i.data);
        &self.extents[from..from + n]
    }

    pub fn entries_of(&self, dir: u64) -> &[Entry] {
        let from = self.entries.partition_point(|e| e.parent < dir);
        let n = self.entries[from..].partition_point(|e| e.parent == dir);
        &self.entries[from..from + n]
    }

    pub fn link_of(&self, id: u64) -> Result<&str> {
        let i = self
            .links
            .binary_search_by_key(&id, |l| l.0)
            .ok()
            .context("a symbolic link without its target")?;
        Ok(&self.links[i].1)
    }
}

fn extent(data: u64, at: u64, v: &[u8]) -> Result<Extent> {
    Ok(Extent {
        data,
        at,
        len: int(v, 0, 8)? & ((1 << 56) - 1),
        disk: int(v, 8, 8)?,
    })
}

/// The records of a leaf of the file system tree
fn records(n: &Node, hashed: bool) -> Result<Volume> {
    let mut out = Volume::default();
    for i in 0..n.count {
        let (k, v) = n.get(i)?;
        let head = int(k, 0, 8)?;
        let (id, kind) = (head & ((1 << 60) - 1), head >> 60);
        match kind {
            3 => out.inodes.push(inode(id, v)?),
            4 => {
                let name = k.get(10..).context("a truncated APFS record")?;
                let name = name.strip_suffix(&[0]).unwrap_or(name);
                if name == b"com.apple.fs.symlink" {
                    ensure!(
                        int(v, 0, 2)? & 2 != 0,
                        "a symbolic link stored in a way not known here"
                    );
                    out.links.push((
                        id,
                        text(
                            v.get(4..4 + int(v, 2, 2)? as usize)
                                .context("a truncated link")?,
                        )?,
                    ));
                }
            }
            8 => out.extents.push(extent(id, int(k, 8, 8)?, v)?),
            9 => {
                let (len, at) = if hashed {
                    (int(k, 8, 4)? & 0x3ff, 12)
                } else {
                    (int(k, 8, 2)?, 10)
                };
                let name = text(k.get(at..at + len as usize).context("a truncated name")?)?;
                if name.is_empty() || name.contains('/') || &*name == "." || &*name == ".." {
                    bail!("a file named {name:?}");
                }
                out.entries.push(Entry {
                    parent: id,
                    id: int(v, 0, 8)?,
                    name,
                });
            }
            _ => {}
        }
    }
    Ok(out)
}

fn inode(id: u64, v: &[u8]) -> Result<Inode> {
    let mut size = 0;
    // extended fields: how many, the size of their data; then type, flags and size of each; then the data
    if v.len() > 92 {
        let count = int(v, 92, 2)? as usize;
        let mut at = 96 + count * 4;
        for f in 0..count {
            let len = int(v, 96 + f * 4 + 2, 2)? as usize;
            if int(v, 96 + f * 4, 1)? == 8 {
                size = int(v, at, 8)?;
            }
            at += len.next_multiple_of(8);
        }
    }
    Ok(Inode {
        id,
        data: int(v, 8, 8)?,
        mode: int(v, 80, 2)? as u32,
        size,
        modified: int(v, 24, 8)?,
        compressed: int(v, 68, 4)? & 0x20 != 0,
    })
}
