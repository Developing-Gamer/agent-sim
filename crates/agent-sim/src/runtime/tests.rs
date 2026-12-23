//! A small runtime archive, put together here the way Apple's are (an APFS volume in a disk image in two Apple Archives
//! in an encrypted one), and taken apart by the code setup uses.
use super::aea::{Archive, PROLOGUE, Part, tests::encrypt};
use super::apfs::Volume;
use super::image::{Image, ReadAt};
use super::remote::Remote;
use super::unpack::unpack;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

const BLOCK: usize = 4096;

fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}
fn le(numbers: &[u64]) -> Vec<u8> {
    numbers.iter().flat_map(|n| n.to_le_bytes()).collect()
}

type Record = (Vec<u8>, Vec<u8>);

/// A B-tree node with these records, which are sorted
fn node(level: u16, root: bool, fixed: bool, records: &[Record]) -> Vec<u8> {
    let mut b = vec![0; BLOCK];
    let flags = u16::from(root) | u16::from(level == 0) << 1 | u16::from(fixed) << 2;
    let table = records.len() * if fixed { 4 } else { 8 };
    put(&mut b, 32, &flags.to_le_bytes());
    put(&mut b, 34, &level.to_le_bytes());
    put(&mut b, 36, &(records.len() as u32).to_le_bytes());
    put(&mut b, 42, &(table as u16).to_le_bytes());
    let keys = 56 + table;
    let values = if root { BLOCK - 40 } else { BLOCK };
    let (mut k, mut v) = (keys, values);
    for (i, (key, value)) in records.iter().enumerate() {
        put(&mut b, k, key);
        v -= value.len();
        put(&mut b, v, value);
        let (at, len) = ([k - keys, values - v], [key.len(), value.len()]);
        let entry: Vec<usize> = if fixed {
            at.to_vec()
        } else {
            vec![at[0], len[0], at[1], len[1]]
        };
        for (j, n) in entry.into_iter().enumerate() {
            let size = if fixed { 4 } else { 8 };
            put(&mut b, 56 + i * size + j * 2, &(n as u16).to_le_bytes());
        }
        k += key.len();
    }
    b
}

/// An object map's two blocks: itself, then its tree
fn object_map(at: u64, objects: &[(u64, u64)]) -> [Vec<u8>; 2] {
    let mut map = vec![0; BLOCK];
    put(&mut map, 48, &le(&[at + 1]));
    let records: Vec<Record> = objects
        .iter()
        .map(|(object, block)| (le(&[*object, 1]), le(&[4096 << 32, *block])))
        .collect();
    [map, node(0, true, true, &records)]
}

const INODE: u64 = 3;
const XATTR: u64 = 4;
const ENTRY: u64 = 9;

fn inode(id: u64, mode: u16, size: Option<u64>, modified: u64) -> Record {
    let mut v = vec![0; 92];
    put(&mut v, 8, &le(&[id + 100])); // where its data is
    put(&mut v, 24, &le(&[modified * 1_000_000_000]));
    put(&mut v, 80, &mode.to_le_bytes());
    if let Some(size) = size {
        // two extended fields: a name, padded to 8 bytes, and the size
        v.extend([2, 0, 56, 0]);
        v.extend([4, 2, 3, 0, 8, 0x20, 40, 0]);
        v.extend(*b"ab\0\0\0\0\0\0");
        v.extend(le(&[size, 0, 0, 0, 0]));
    }
    (le(&[id | INODE << 60]), v)
}
fn entry(parent: u64, name: &str, id: u64) -> Record {
    let mut k = le(&[parent | ENTRY << 60]);
    // the length of the name, with its hash above it
    k.extend(((name.len() as u32 + 1) | 0xabcd_e400).to_le_bytes());
    k.extend(name.as_bytes());
    k.push(0);
    let mut v = le(&[id, 0]);
    v.extend([0, 0]);
    (k, v)
}
fn link(id: u64, target: &str) -> Record {
    let mut k = le(&[id | XATTR << 60]);
    k.extend(20u16.to_le_bytes());
    k.extend(b"com.apple.fs.symlink\0");
    let mut v = vec![2, 0, target.len() as u8 + 1, 0];
    v.extend(target.as_bytes());
    v.push(0);
    (k, v)
}

/// Records in the order of a tree: by object, then kind
fn sorted(mut records: Vec<Record>) -> Vec<Record> {
    records.sort_by_key(|(k, _)| {
        let head = u64::from_le_bytes(k[..8].try_into().unwrap());
        (head & ((1 << 60) - 1), head >> 60)
    });
    records
}

/// What is in the file `Library/big`: a hole of one block, then two pieces that are apart on the disk
fn big() -> Vec<u8> {
    let mut b = vec![0; BLOCK];
    b.extend((0..2 * BLOCK as u32 - 10).map(|i| (i % 251) as u8));
    b
}

/// The partition: a sealed volume, as in Apple's runtimes
fn partition() -> Vec<u8> {
    let (dir, file, symlink) = (0o040755, 0o100000, 0o120755);
    let first = sorted(vec![
        inode(2, dir, None, 1000),
        entry(2, "RuntimeRoot", 10),
        inode(10, 0o040555, None, 2000),
        entry(10, "Library", 11),
        entry(10, "tmp", 12),
        inode(11, dir, None, 3000),
        entry(11, "big", 20),
        entry(11, "tool", 21),
    ]);
    let second = sorted(vec![
        entry(11, "tool2", 21),
        entry(11, "void", 22),
        inode(12, symlink, None, 4000),
        link(12, "/Library/big"),
        inode(20, file | 0o664, Some(big().len() as u64), 5000),
        inode(21, file | 0o4775, Some(5), 6000),
        inode(22, file | 0o444, Some(0), 7000),
    ]);
    let at = |n: u64| (Vec::new(), le(&[n]));
    let extent = |file: u64, at: u64, len: u64, block: u64| -> Record {
        (le(&[file + 100, at]), le(&[len, block, 0]))
    };
    let b = BLOCK as u64;

    let mut container = vec![0; BLOCK];
    put(&mut container, 16, &le(&[7]));
    put(&mut container, 32, b"NXSB");
    put(&mut container, 36, &(BLOCK as u32).to_le_bytes());
    put(&mut container, 104, &1u32.to_le_bytes());
    put(&mut container, 112, &le(&[1]));
    let mut latest = container.clone();
    put(&mut latest, 16, &le(&[8]));
    put(&mut latest, 160, &le(&[2]));
    put(&mut latest, 184, &le(&[1026]));

    let mut volume = vec![0; BLOCK];
    put(&mut volume, 32, b"APSB");
    put(&mut volume, 56, &le(&[0x21]));
    put(&mut volume, 128, &le(&[5, 500]));
    put(&mut volume, 184, &le(&[3, 2, 1]));
    put(&mut volume, 1032, &le(&[10, 0x4000_0000]));

    let data = big();
    let mut tool = vec![0; BLOCK];
    put(&mut tool, 0, b"hello");
    let [map, map_tree] = object_map(2, &[(1026, 4)]);
    let [objects, objects_tree] = object_map(5, &[(500, 7), (501, 8), (502, 9)]);
    let blocks = [
        container,
        latest,
        map,
        map_tree,
        volume,
        objects,
        objects_tree,
        node(1, true, false, &[at(1), at(2)]),
        node(0, false, false, &first),
        node(0, false, false, &second),
        node(
            0,
            true,
            true,
            &[
                extent(20, b, b, 13),
                extent(20, 2 * b, b, 11),
                extent(21, 0, b, 12),
            ],
        ),
        {
            let mut last = data[2 * BLOCK..].to_vec();
            last.resize(BLOCK, 0);
            last
        },
        tool,
        data[BLOCK..2 * BLOCK].to_vec(),
        vec![0; 4 * BLOCK],
    ];
    blocks.concat()
}

fn be(numbers: &[u64]) -> Vec<u8> {
    numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
}

/// The disk image, in runs of three blocks: compressed, as they are, or left out when they are empty
fn dmg(partition: &[u8]) -> Vec<u8> {
    const SECTOR: usize = 512;
    let mut out = b"what comes before".to_vec();
    let data = out.len();
    let mut table = vec![0; 204];
    put(&mut table, 0, b"mish");
    let mut runs = Vec::new();
    for (i, run) in partition.chunks(3 * BLOCK).enumerate() {
        let mut packed = Vec::new();
        lzfse_rust::encode_bytes(run, &mut packed).unwrap();
        let (kind, stored) = match i {
            _ if run.iter().all(|b| *b == 0) => (2u32, &[][..]),
            1 => (1, run),
            _ => (0x8000_0007, &packed[..]),
        };
        runs.push((
            kind,
            i * 3 * BLOCK / SECTOR,
            run.len() / SECTOR,
            out.len() - data,
            stored.len(),
        ));
        out.extend(stored);
    }
    put(&mut table, 200, &(runs.len() as u32 + 1).to_be_bytes());
    for (kind, start, len, at, stored) in runs {
        table.extend(kind.to_be_bytes());
        table.extend([0; 4]);
        table.extend(be(&[start as u64, len as u64, at as u64, stored as u64]));
    }
    table.extend([0xff; 40]);
    let part = |name: &str, table: Vec<u8>| {
        let mut d = plist::Dictionary::new();
        d.insert("Name".into(), name.into());
        d.insert("Data".into(), plist::Value::Data(table));
        plist::Value::Dictionary(d)
    };
    let parts = vec![
        part("Protective Master Boot Record (MBR : 0)", vec![0; 204]),
        part("disk image (Apple_APFS : 1)", table),
    ];
    let mut fork = plist::Dictionary::new();
    fork.insert("blkx".into(), plist::Value::Array(parts));
    let mut all = plist::Dictionary::new();
    all.insert("resource-fork".into(), plist::Value::Dictionary(fork));
    let mut xml = Vec::new();
    plist::Value::Dictionary(all)
        .to_writer_xml(&mut xml)
        .unwrap();
    let mut trailer = vec![0; 512];
    put(&mut trailer, 0, b"koly");
    put(&mut trailer, 24, &be(&[data as u64]));
    put(
        &mut trailer,
        216,
        &be(&[out.len() as u64, xml.len() as u64]),
    );
    out.extend(xml);
    out.extend(trailer);
    out
}

/// An Apple Archive with these files
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, data) in files {
        let mut h = b"TYP1FPATP".to_vec();
        h.extend((path.len() as u16).to_le_bytes());
        h.extend(path.as_bytes());
        h.extend(b"DATB");
        h.extend((data.len() as u32).to_le_bytes());
        out.extend(b"AA01");
        out.extend((h.len() as u16 + 6).to_le_bytes());
        out.extend(h);
        out.extend(*data);
    }
    out
}

/// A pbzx stream of 5000-byte pieces, every other one compressed
fn pbzx(data: &[u8]) -> Vec<u8> {
    let mut out = b"pbzx".to_vec();
    out.extend(be(&[5000]));
    for (i, piece) in data.chunks(5000).enumerate() {
        let mut xz = liblzma::write::XzEncoder::new(Vec::new(), 0);
        xz.write_all(piece).unwrap();
        let xz = xz.finish().unwrap();
        let stored = if i % 2 == 0 && xz.len() < piece.len() {
            &xz[..]
        } else {
            piece
        };
        out.extend(be(&[piece.len() as u64, stored.len() as u64]));
        out.extend(stored);
    }
    out
}

/// A directory of the test's own, removed at the end
struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("agent-sim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Temp(d)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The plain archive of this runtime
fn runtime() -> Vec<u8> {
    let inner = archive(&[("AssetData/some.dmg", &dmg(&partition()))]);
    archive(&[
        ("Info.plist", b"<plist/>, longer than 12 bytes"),
        ("payloadv2", &pbzx(&inner)),
        ("payload.bom", b"what comes after"),
    ])
}

const KEY: &[u8] = b"a key of thirty-two bytes, or so";

#[test]
fn unpacks_a_runtime() {
    let tmp = Temp::new("unpack");
    // curl reads files as it does servers
    let sealed = encrypt(&runtime(), KEY, 700, 4);
    let file = tmp.0.join("runtime.aea");
    std::fs::write(&file, &sealed).unwrap();
    let url = format!("file://{}", file.display());
    let remote = Remote::new(&url, KEY, sealed.len() as u64).unwrap();
    assert_eq!(remote.size(), runtime().len() as u64);
    let out = tmp.0.join("extracted");
    remote
        .serve(|| {
            let image = Image::open(&remote, remote.size(), 3)?;
            assert!(image.bytes(0, partition().len())? == partition());
            let volume = Volume::read(&image, 3)?;
            assert_eq!(volume.counts, [3, 2, 1]);
            unpack(&image, &volume, &out, 3)
        })
        .unwrap();

    let root = out.join("RuntimeRoot");
    let at = |p: &str| root.join(p).symlink_metadata().unwrap();
    assert_eq!(std::fs::read(root.join("Library/big")).unwrap(), big());
    assert_eq!(std::fs::read(root.join("Library/tool")).unwrap(), b"hello");
    assert_eq!(std::fs::read(root.join("Library/void")).unwrap(), b"");
    // the names of a file are one file
    assert_eq!(at("Library/tool").ino(), at("Library/tool2").ino());
    // an absolute link leads into the runtime
    assert_eq!(
        std::fs::read_link(root.join("tmp")).unwrap(),
        PathBuf::from("Library/big")
    );
    let modes = ["", "Library", "Library/big", "Library/tool", "Library/void"]
        .map(|p| at(p).mode() & 0o7777);
    assert_eq!(modes, [0o755, 0o755, 0o644, 0o755, 0o444]);
    let times = [
        "",
        "Library",
        "tmp",
        "Library/big",
        "Library/tool",
        "Library/void",
    ]
    .map(|p| at(p).mtime());
    assert_eq!(times, [2000, 3000, 4000, 5000, 6000, 7000]);
}

#[test]
fn finds_the_pieces_of_a_stream_from_both_ends() {
    let plain = runtime();
    let whole = Image::open(&plain, plain.len() as u64, 1).unwrap();
    let size = partition().len();
    // the end first, then what is before it, and the start
    for at in [size - 10, size / 2, 3 * BLOCK, 0] {
        assert!(whole.bytes(at as u64, 10).unwrap() == partition()[at..at + 10]);
    }
    // a stream that is cut short has no last piece
    let cut = plain.len() - 200;
    assert!(Image::open(&plain[..cut].to_vec(), cut as u64, 1).is_err());
}

#[test]
fn decrypts_a_part_over_several_connections() {
    // 5 clusters of 4 segments of 1000 bytes, the last of which are short
    let plain: Vec<u8> = (0..17_300u32)
        .map(|i| if i < 9000 { 7 } else { ((i * i) >> 3) as u8 })
        .collect();
    let sealed = encrypt(&plain, KEY, 1000, 4);
    let archive = Archive::new(&sealed[..PROLOGUE], KEY).unwrap();
    assert_eq!((archive.size, archive.part), (plain.len() as u64, 4000));
    assert!(Archive::new(&sealed[..PROLOGUE], b"another key of thirty-two bytes.").is_err());
    let mut parts: Vec<Part> = Vec::new();
    let read = |from: u64, len: usize| Ok(sealed[from as usize..][..len].to_vec());
    archive
        .parts(&read, &mut |part| {
            parts.push(part);
            Ok(())
        })
        .unwrap();
    assert_eq!(parts.len(), 5);

    let mut out = Vec::new();
    for part in &mut parts {
        // the first connection breaks before the end of the last segment, the second goes on with that
        let mut b = vec![0; part.size()];
        let (from, end) = (part.from as usize, part.end() as usize);
        let e = part.decrypt(&mut &sealed[from..end - 1], &mut b);
        assert!(e.unwrap_err().to_string().contains("the download stopped"));
        assert!(part.from as usize > from && part.size() == b.len());
        part.decrypt(&mut &sealed[part.from as usize..end], &mut b)
            .unwrap();
        assert_eq!(part.from, part.end());
        out.extend(b);
    }
    assert!(out == plain);

    let mut damaged = sealed.clone();
    let last = damaged.len() - 5;
    damaged[last] ^= 1;
    let mut part = None;
    archive
        .parts(&read, &mut |p| {
            part = Some(p);
            Ok(())
        })
        .unwrap();
    let mut part = part.unwrap();
    let e = part.decrypt(&mut &damaged[part.from as usize..], &mut out);
    assert!(e.unwrap_err().to_string().contains("damaged"));
}
