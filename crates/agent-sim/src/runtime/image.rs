//! The disk image inside a decrypted runtime archive, read at any offset from any thread.
//!
//! It is wrapped three times: an Apple Archive ("AA01" entries) whose main entry is a pbzx stream (4 MB pieces, xz where
//! that helps), which is another Apple Archive with the .dmg as its only file, whose partitions are stored in runs of
//! 1 MB, LZFSE where that helps. Nothing is unwrapped onto the disk: a read decodes the pieces it touches, and the
//! threads share what was decoded last.
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Bytes at any offset, from any thread
pub trait ReadAt: Sync {
    fn fill(&self, at: u64, buf: &mut [u8]) -> Result<()>;

    fn bytes(&self, at: u64, len: usize) -> Result<Vec<u8>> {
        let mut b = vec![0; len];
        self.fill(at, &mut b)?;
        Ok(b)
    }

    /// Says that a reader that goes on from there has got to `at`: what is well before it need not be kept
    fn reached(&self, _at: u64) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl ReadAt for Vec<u8> {
    fn fill(&self, at: u64, buf: &mut [u8]) -> Result<()> {
        let from = self.get(at as usize..).and_then(|b| b.get(..buf.len()));
        buf.copy_from_slice(from.context("a read past the end")?);
        Ok(())
    }
}

/// A block, once the first thread that asked has decoded it
type Block = Arc<OnceLock<Result<Arc<Vec<u8>>, String>>>;

/// The blocks decoded last. A block is decoded once, by the first thread that asks; others that want it wait for it.
struct Cache {
    kept: Mutex<Kept>,
    most: usize,
}

#[derive(Default)]
struct Kept {
    /// how many times a block was asked for
    asked: u64,
    /// each block with when it was asked for last
    blocks: HashMap<usize, (u64, Block)>,
}

impl Cache {
    fn new(most: usize) -> Self {
        Cache {
            kept: Mutex::default(),
            most,
        }
    }

    fn get(&self, id: usize, decode: impl FnOnce() -> Result<Vec<u8>>) -> Result<Arc<Vec<u8>>> {
        let block = {
            let mut kept = self.kept.lock().unwrap();
            let Kept { asked, blocks } = &mut *kept;
            *asked += 1;
            if blocks.len() >= self.most && !blocks.contains_key(&id) {
                let oldest = blocks.iter().min_by_key(|(_, b)| b.0).map(|(id, _)| *id);
                blocks.remove(&oldest.expect("a full cache has an oldest block"));
            }
            let b = blocks.entry(id).or_default();
            b.0 = *asked;
            b.1.clone()
        };
        block
            .get_or_init(|| decode().map(Arc::new).map_err(|e| format!("{e:#}")))
            .clone()
            .map_err(|e| anyhow!(e))
    }
}

pub fn lzfse(data: &[u8], out: &mut Vec<u8>) -> Result<()> {
    lzfse_rust::decode_bytes(data, out).map_err(|e| anyhow!("LZFSE: {e}"))?;
    Ok(())
}

fn le(b: &[u8]) -> u64 {
    b.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b))
}
fn be(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, b| n << 8 | u64::from(*b))
}

/// Where an entry's data is, how long it is, and where the entry ends (more can follow its data)
type Data = (u64, u64, u64);

/// Finds the first entry of the Apple Archive at `at` that has data and that `wanted` accepts, by its path and data.
///
/// An entry is "AA01", the header's length (16 bits), and fields of a three-letter key, a type and a value. The data
/// ("blobs") follows the header, in the order of their fields.
fn find_entry(
    r: &dyn ReadAt,
    mut at: u64,
    end: u64,
    wanted: &dyn Fn(&str, Data) -> Result<bool>,
) -> Result<Data> {
    while at + 6 <= end {
        let h = r.bytes(at, 6)?;
        ensure!(&h[..4] == b"AA01", "not an Apple archive entry at {at}");
        let len = le(&h[4..]) as usize;
        ensure!(len >= 6, "an Apple archive entry of {len} bytes");
        let h = r.bytes(at + 6, len - 6)?;
        let (mut path, mut data) = (String::new(), None);
        let mut blob = at + len as u64;
        let mut f = &h[..];
        while f.len() >= 4 {
            let (key, t) = (&f[..3], f[3]);
            let size = match t {
                b'*' => 0,
                b'1' | b'2' | b'4' | b'8' => usize::from(t - b'0'),
                b'A' => 2,
                b'B' => 4,
                b'C' | b'S' => 8,
                b'T' => 12,
                b'F' => 4,
                b'G' => 20,
                b'H' => 32,
                b'I' => 48,
                b'J' => 64,
                b'P' => 2 + le(f.get(4..6).context("truncated entry")?) as usize,
                _ => bail!("unknown field type {:?} in an Apple archive", t as char),
            };
            let v = f.get(4..4 + size).context("truncated entry")?;
            match t {
                b'A'..=b'C' => {
                    if key == b"DAT" {
                        data = Some((blob, le(v)));
                    }
                    blob += le(v);
                }
                b'P' if key == b"PAT" => path = String::from_utf8_lossy(&v[2..]).into_owned(),
                _ => {}
            }
            f = &f[4 + size..];
        }
        if let Some((from, len)) = data {
            ensure!(blob <= end, "truncated Apple archive");
            if wanted(&path, (from, len, blob))? {
                return Ok((from, len, blob));
            }
        }
        at = blob;
    }
    bail!("the Apple archive does not hold what was expected")
}

/// A pbzx stream: "pbzx", the piece size, then pieces: size, stored size, and xz data (or the bytes as they are).
struct Pbzx<'a> {
    file: &'a dyn ReadAt,
    piece: u64,
    /// bytes of what is in it
    size: u64,
    found: Mutex<Found>,
    /// held by the thread that looks for more pieces
    looking: Mutex<()>,
    cache: Cache,
}

/// The pieces found so far: where each is stored, and how many bytes. A piece only says where the next one is, and most
/// of the stream may not be here yet, so they are found from both ends as they are needed.
struct Found {
    first: Vec<(u64, usize)>,
    /// from the last one back
    last: Vec<(u64, usize)>,
    /// what is between the two
    from: u64,
    to: u64,
}

impl<'a> Pbzx<'a> {
    fn open(file: &'a dyn ReadAt, at: u64, len: u64, cache: Cache) -> Result<Self> {
        let h = file.bytes(at, 12)?;
        ensure!(&h[..4] == b"pbzx", "not a pbzx stream");
        let piece = be(&h[4..]);
        ensure!(
            (1..=1 << 30).contains(&piece),
            "odd pbzx piece size {piece}"
        );
        Ok(Pbzx {
            file,
            piece,
            size: u64::MAX,
            found: Mutex::new(Found {
                first: vec![],
                last: vec![],
                from: at + 12,
                to: at + len,
            }),
            looking: Mutex::default(),
            cache,
        })
    }

    /// Bytes in piece `id`: all pieces but the last are full
    fn plain(&self, id: usize) -> usize {
        self.piece.min(self.size - id as u64 * self.piece) as usize
    }

    /// Where piece `id` is stored, and how many bytes
    fn piece(&self, id: usize) -> Result<(u64, usize)> {
        let count = self.size.div_ceil(self.piece) as usize;
        let known = |f: &Found| {
            let from_end = count.checked_sub(id + 1)?;
            f.first.get(id).or_else(|| f.last.get(from_end)).copied()
        };
        if let Some(p) = known(&self.found.lock().unwrap()) {
            return Ok(p);
        }
        let _looking = self.looking.lock().unwrap();
        loop {
            let (first, last, from, to) = {
                let f = self.found.lock().unwrap();
                if let Some(p) = known(&f) {
                    return Ok(p);
                }
                (f.first.len(), count - f.last.len(), f.from, f.to)
            };
            ensure!(id < count && from < to, "the archive has no piece {id}");
            if id - first <= last - id {
                let h = self.file.bytes(from, 16)?;
                let (plain, stored) = (be(&h[..8]), be(&h[8..]));
                let end = from + 16 + stored;
                ensure!(
                    plain == self.plain(first) as u64 && stored <= plain && end <= to,
                    "odd pbzx piece at {from}"
                );
                // the two ends have to meet
                ensure!(
                    (first + 1 == last) == (end == to),
                    "odd pbzx piece at {from}"
                );
                let mut f = self.found.lock().unwrap();
                f.first.push((from + 16, stored as usize));
                f.from = end;
            } else {
                // the piece before `to` begins with its size and the number of bytes up to there
                let plain = self.plain(last - 1) as u64;
                let most = (plain + 16).min(to - from);
                let b = self.file.bytes(to - most, most as usize)?;
                let i = b
                    .windows(16)
                    .enumerate()
                    .position(|(i, h)| {
                        be(&h[..8]) == plain && be(&h[8..]) == (b.len() - i - 16) as u64
                    })
                    .with_context(|| format!("no pbzx piece ends at {to}"))?;
                let stored = b.len() - i - 16;
                let mut f = self.found.lock().unwrap();
                f.last.push((to - stored as u64, stored));
                f.to = to - stored as u64 - 16;
            }
        }
    }
}

impl ReadAt for Pbzx<'_> {
    fn fill(&self, mut at: u64, mut buf: &mut [u8]) -> Result<()> {
        ensure!(
            at + buf.len() as u64 <= self.size,
            "a read past the end of the image"
        );
        while !buf.is_empty() {
            let id = (at / self.piece) as usize;
            let plain = self.plain(id);
            let skip = (at % self.piece) as usize;
            let n = buf.len().min(plain - skip);
            let (now, rest) = buf.split_at_mut(n);
            let (o, stored) = self.piece(id)?;
            if stored == plain {
                self.file.fill(o + skip as u64, now)?;
            } else {
                let b = self.cache.get(id, || {
                    let xz = self.file.bytes(o, stored)?;
                    let mut out = Vec::with_capacity(plain);
                    std::io::copy(&mut liblzma::read::XzDecoder::new(&xz[..]), &mut out)
                        .context("xz")?;
                    ensure!(
                        out.len() == plain,
                        "a pbzx piece has {} bytes, not {plain}",
                        out.len()
                    );
                    Ok(out)
                })?;
                now.copy_from_slice(&b[skip..skip + n]);
            }
            at += n as u64;
            buf = rest;
        }
        Ok(())
    }

    fn reached(&self, at: u64) -> Result<()> {
        self.file.reached(self.piece((at / self.piece) as usize)?.0)
    }
}

enum Stored {
    Zero,
    Raw,
    Lzfse,
}

struct Run {
    /// the bytes of the partition it holds
    start: u64,
    len: u64,
    /// where they are in the archive, and how many are stored
    at: u64,
    stored: usize,
    how: Stored,
}

/// The APFS partition of the .dmg in a runtime archive
pub struct Image<'a> {
    archive: Pbzx<'a>,
    runs: Vec<Run>,
    cache: Cache,
}

const SECTOR: u64 = 512;

impl<'a> Image<'a> {
    /// `archive` is the plain archive, `size` bytes of it. This keeps enough of what it decoded for `readers` threads
    /// that read through it in order.
    pub fn open(archive: &'a dyn ReadAt, size: u64, readers: usize) -> Result<Self> {
        let (at, len, _) = find_entry(archive, 0, size, &|_, (at, len, _)| {
            Ok(len > 12 && archive.bytes(at, 4)? == b"pbzx")
        })
        .context("the archive's main entry")?;
        let mut archive = Pbzx::open(archive, at, len, Cache::new(readers + 12))?;
        let (at, len, end) = find_entry(&archive, 0, archive.size, &|path, _| {
            Ok(path.ends_with(".dmg"))
        })
        .context("the disk image")?;
        // It is the archive's last entry, so this is how much there is. (If it were not, the last piece would not have
        // the size this says, and is not found.)
        archive.size = end;
        // the image ends with a trailer that says where its property list is, and that has the table of runs of every
        // partition
        let t = archive.bytes(at + len.checked_sub(512).context("a tiny disk image")?, 512)?;
        ensure!(&t[..4] == b"koly", "the disk image has no trailer");
        let (data, xml, xml_len) = (be(&t[24..32]), be(&t[216..224]), be(&t[224..232]));
        ensure!(xml_len < 1 << 28, "odd property list");
        let xml = plist::Value::from_reader_xml(&archive.bytes(at + xml, xml_len as usize)?[..])?;
        let blkx = xml.as_dictionary().and_then(|d| {
            d.get("resource-fork")?
                .as_dictionary()?
                .get("blkx")?
                .as_array()
        });
        let apfs = blkx
            .context("the disk image has no partitions")?
            .iter()
            .filter_map(|b| b.as_dictionary());
        let table = apfs
            .filter(|b| {
                b.get("Name")
                    .and_then(|n| n.as_string())
                    .is_some_and(|n| n.contains("Apple_APFS"))
            })
            .find_map(|b| b.get("Data")?.as_data())
            .context("the disk image has no APFS partition")?;
        ensure!(
            table.len() >= 204 && &table[..4] == b"mish",
            "odd partition table"
        );
        let base = at + data + be(&table[24..32]);
        let mut runs = Vec::new();
        let (entries, _) = table[204..].as_chunks::<40>();
        for r in entries.iter().take(be(&table[200..204]) as usize) {
            let how = match be(&r[..4]) {
                0 | 2 => Stored::Zero,
                1 => Stored::Raw,
                0x8000_0007 => Stored::Lzfse,
                0x7fff_fffe => continue, // a comment
                0xffff_ffff => break,
                t => bail!("the disk image is compressed in a way not known here ({t:#x})"),
            };
            let run = Run {
                start: be(&r[8..16]) * SECTOR,
                len: be(&r[16..24]) * SECTOR,
                at: base + be(&r[24..32]),
                stored: be(&r[32..40]) as usize,
                how,
            };
            ensure!(
                runs.last()
                    .is_none_or(|l: &Run| l.start + l.len == run.start),
                "a gap in the disk image"
            );
            runs.push(run);
        }
        Ok(Image {
            archive,
            runs,
            cache: Cache::new(4 * readers + 16),
        })
    }

    /// Which run a byte is in
    fn run_of(&self, at: u64) -> usize {
        self.runs.partition_point(|r| r.start + r.len <= at)
    }
}

impl ReadAt for Image<'_> {
    fn fill(&self, mut at: u64, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            let id = self.run_of(at);
            let run = self
                .runs
                .get(id)
                .context("a read past the end of the partition")?;
            let skip = (at - run.start) as usize;
            let n = buf.len().min(run.len as usize - skip);
            let (now, rest) = buf.split_at_mut(n);
            match run.how {
                Stored::Zero => now.fill(0),
                Stored::Raw => self.archive.fill(run.at + skip as u64, now)?,
                Stored::Lzfse => {
                    let b = self.cache.get(id, || {
                        let mut out = Vec::with_capacity(run.len as usize);
                        lzfse(&self.archive.bytes(run.at, run.stored)?, &mut out)?;
                        ensure!(
                            out.len() as u64 == run.len,
                            "a run has {} bytes, not {}",
                            out.len(),
                            run.len
                        );
                        Ok(out)
                    })?;
                    now.copy_from_slice(&b[skip..skip + n]);
                }
            }
            at += n as u64;
            buf = rest;
        }
        Ok(())
    }

    fn reached(&self, at: u64) -> Result<()> {
        match self.runs.get(self.run_of(at)) {
            Some(run) if run.stored > 0 => self.archive.reached(run.at),
            _ => Ok(()),
        }
    }
}
