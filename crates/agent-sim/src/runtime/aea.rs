//! Apple Encrypted Archive (AEA), profile 1: how Apple's CDN serves a simulator runtime.
//!
//! The file starts with a prologue (magic, profile, auth data, salt, the root header and its MAC, the first cluster's
//! MAC) and goes on in clusters. A cluster is an encrypted table of its segments' sizes, the next cluster's MAC, a MAC
//! for each segment, then the segments: 1 MB of plain data each, compressed when that made it smaller and encrypted
//! with a key of its own. So the tables, a few kilobytes each, say where every segment is, and the segments can be
//! downloaded in any order, each checked and decrypted by itself: what comes out is known to be what Apple encrypted.
use aes::cipher::{KeyIvInit, StreamCipher};
use anyhow::{Context, Result, bail, ensure};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::VecDeque;
use std::io::Read;

const MAC: usize = 32;
/// Segments in a part, which one connection downloads at a time: 32 MB
const PART: usize = 32;
/// prologue without its auth data: magic, profile and scrypt strength, length of the auth data, salt, the root
/// header's MAC, the root header, the first cluster's MAC
pub const PROLOGUE: usize = 12 + 32 + MAC + 48 + MAC;

fn hmac(key: &[u8], parts: &[&[u8]]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes a key of any length");
    for p in parts {
        m.update(p);
    }
    m
}

/// HKDF-SHA256 (RFC 5869)
fn derive<const N: usize>(key: &[u8], salt: &[u8], info: &[&[u8]]) -> [u8; N] {
    let prk = hmac(salt, &[key]).finalize().into_bytes();
    let mut out = [0; N];
    let mut last = Vec::new();
    for (i, chunk) in out.chunks_mut(32).enumerate() {
        let mut parts = vec![&last[..]];
        parts.extend_from_slice(info);
        let n = [i as u8 + 1];
        parts.push(&n);
        let t = hmac(&prk, &parts).finalize().into_bytes();
        chunk.copy_from_slice(&t[..chunk.len()]);
        last = t.to_vec();
    }
    out
}

/// Keys of one encrypted piece: 32 bytes for its MAC, 32 for AES-256 and 16 of initial counter
struct Keys([u8; 80]);

impl Keys {
    fn new(parent: &[u8], label: &[u8], index: Option<u32>) -> Self {
        let index = index.map(u32::to_le_bytes);
        let info: Vec<&[u8]> = match &index {
            Some(i) => vec![label, i],
            None => vec![label],
        };
        Keys(derive(parent, &[], &info))
    }

    /// Checks the MAC of `data` (`with` is authenticated along with it), then decrypts it in place
    fn open(&self, data: &mut [u8], with: &[&[u8]], mac: &[u8]) -> Result<()> {
        let extra: usize = with.iter().map(|w| w.len()).sum();
        let mut m = hmac(&self.0[..32], with);
        m.update(data);
        m.update(&(extra as u64).to_le_bytes());
        if m.verify_slice(mac).is_err() {
            bail!("the download is damaged (its checksum does not match)");
        }
        let mut aes =
            ctr::Ctr128BE::<aes::Aes256>::new((&self.0[32..64]).into(), (&self.0[64..]).into());
        aes.apply_keystream(data);
        Ok(())
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from(u32_at(b, at)) | u64::from(u32_at(b, at + 4)) << 32
}

/// Where a cluster starts in the encrypted file, and its MAC, which the cluster before it holds
#[derive(Clone)]
struct Position {
    cluster: u32,
    offset: u64,
    mac: [u8; MAC],
}

#[derive(Clone)]
struct Segment {
    index: u32,
    /// its size, and how much of the encrypted file it takes
    plain: usize,
    stored: usize,
    mac: [u8; MAC],
}

/// Some segments that lie next to each other. It says what is left of it, so another connection can go on with it.
#[derive(Clone)]
pub struct Part {
    key: [u8; 32],
    left: VecDeque<Segment>,
    /// where the first segment left starts, in the encrypted file and in the plain part
    pub from: u64,
    at: usize,
}

impl Part {
    /// Where it ends in the encrypted file
    pub fn end(&self) -> u64 {
        self.from + self.left.iter().map(|s| s.stored as u64).sum::<u64>()
    }

    /// Its size once it is decrypted
    pub fn size(&self) -> usize {
        self.at + self.left.iter().map(|s| s.plain).sum::<usize>()
    }

    /// Decrypts `input`, the encrypted file from `from` on, into its place in `out`, the plain part
    pub fn decrypt(&mut self, input: &mut dyn Read, out: &mut [u8]) -> Result<()> {
        while let Some(s) = self.left.front() {
            let out = &mut out[self.at..self.at + s.plain];
            let mut open = |data: &mut [u8]| {
                input.read_exact(data).context("the download stopped")?;
                Keys::new(&self.key, b"AEA_SK", Some(s.index)).open(data, &[], &s.mac)
            };
            if s.stored == s.plain {
                open(out)?;
            } else {
                let (mut packed, mut plain) = (vec![0; s.stored], Vec::with_capacity(s.plain));
                open(&mut packed)?;
                super::image::lzfse(&packed, &mut plain)?;
                ensure!(
                    plain.len() == s.plain,
                    "a segment has {} bytes, not {}",
                    plain.len(),
                    s.plain
                );
                out.copy_from_slice(&plain);
            }
            self.at += s.plain;
            self.from += s.stored as u64;
            self.left.pop_front();
        }
        Ok(())
    }
}

/// Segments in a part of a cluster: all parts have the same size, so that a byte's part can be told from where it is
fn per_part(per_cluster: usize) -> usize {
    if per_cluster.is_multiple_of(PART) {
        PART
    } else {
        per_cluster
    }
}

pub struct Archive {
    main_key: [u8; 32],
    /// size of the decrypted archive
    pub size: u64,
    /// size of a part of it; only the last one is smaller
    pub part: u64,
    segment: usize,
    per_cluster: usize,
    lzfse: bool,
    /// bytes a segment takes in the cluster's table: two sizes and a checksum of the plain data
    entry: usize,
    start: Position,
}

impl Archive {
    /// Reads the prologue. `head` is the start of the file: PROLOGUE bytes and the auth data (none in the runtimes)
    pub fn new(head: &[u8], key: &[u8]) -> Result<Self> {
        ensure!(
            head.len() >= PROLOGUE && &head[..4] == b"AEA1",
            "not an encrypted Apple archive"
        );
        let kind = &head[4..8];
        ensure!(
            kind[..3] == [1, 0, 0],
            "an encrypted Apple archive of profile {}, not 1",
            kind[0]
        );
        let auth = u32_at(head, 8) as usize;
        let rest = head
            .get(12 + auth..)
            .filter(|r| r.len() >= PROLOGUE - 12)
            .context("truncated prologue")?;
        let (salt, rest) = rest.split_at(32);
        let (root_mac, rest) = rest.split_at(MAC);
        let (root, rest) = rest.split_at(48);
        let first = &rest[..MAC];
        let main_key: [u8; 32] = derive(key, salt, &[b"AEA_AMK", kind]);
        let mut root = root.to_vec();
        Keys::new(&main_key, b"AEA_RHEK", None)
            .open(&mut root, &[first, &head[12..12 + auth]], root_mac)
            .context("the archive's key")?;
        let checksum = match root[25] {
            0 => 0,
            1 => 8,
            2 => 32,
            c => bail!("unknown checksum {c}"),
        };
        let lzfse = match root[24] {
            b'-' => false,
            b'e' => true,
            c => bail!("compressed with {:?}, not LZFSE", c as char),
        };
        let (segment, per_cluster) = (u32_at(&root, 16) as usize, u32_at(&root, 20) as usize);
        ensure!(
            (1..=64 << 20).contains(&segment) && (1..=1 << 16).contains(&per_cluster),
            "odd segment sizes"
        );
        Ok(Archive {
            main_key,
            size: u64_at(&root, 0),
            part: (segment * per_part(per_cluster)) as u64,
            segment,
            per_cluster,
            lzfse,
            entry: 8 + checksum,
            start: Position {
                cluster: 0,
                offset: (PROLOGUE + auth) as u64,
                mac: first.try_into()?,
            },
        })
    }

    /// Calls `with` on every part of the archive, in order. `read` fetches the tables: so many bytes from an offset.
    pub fn parts(
        &self,
        read: &dyn Fn(u64, usize) -> Result<Vec<u8>>,
        with: &mut dyn FnMut(Part) -> Result<()>,
    ) -> Result<()> {
        let cluster_size = (self.segment * self.per_cluster) as u64;
        let sizes = self.entry * self.per_cluster;
        let mut pos = self.start.clone();
        while u64::from(pos.cluster) * cluster_size < self.size {
            let mut table = read(pos.offset, sizes + MAC + MAC * self.per_cluster)?;
            let mut from = pos.offset + table.len() as u64;
            let key: [u8; 32] = derive(
                &self.main_key,
                &[],
                &[b"AEA_CK", &pos.cluster.to_le_bytes()],
            );
            let (sizes, macs) = table
                .split_at_mut_checked(sizes)
                .context("the download stopped")?;
            Keys::new(&key, b"AEA_CHEK", None).open(sizes, &[macs], &pos.mac)?;
            let (next, macs) = macs.split_at(MAC);
            let mut segments = Vec::new();
            let mut left = self.size - u64::from(pos.cluster) * cluster_size;
            for (i, mac) in macs.as_chunks::<MAC>().0.iter().enumerate() {
                let e = &sizes[i * self.entry..][..self.entry];
                let (plain, stored) = (u32_at(e, 0) as usize, u32_at(e, 4) as usize);
                // all segments are full but the last one, and there may be fewer in the last cluster
                ensure!(
                    plain as u64 == left.min(self.segment as u64) && stored <= plain,
                    "odd segment sizes"
                );
                if left == 0 {
                    break;
                }
                left -= plain as u64;
                ensure!(
                    stored == plain || self.lzfse,
                    "a compressed segment in an uncompressed archive"
                );
                segments.push(Segment {
                    index: i as u32,
                    plain,
                    stored,
                    mac: *mac,
                });
            }
            pos.mac = next.try_into()?;
            for some in segments.chunks(per_part(self.per_cluster)) {
                let part = Part {
                    key,
                    left: some.to_vec().into(),
                    from,
                    at: 0,
                };
                from = part.end();
                with(part)?;
            }
            pos.cluster += 1;
            pos.offset = from;
        }
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn derives_keys_as_the_rfc_does() {
        // RFC 5869, test case 1
        let salt: Vec<u8> = (0..13).collect();
        let info: Vec<u8> = (0xf0..=0xf9).collect();
        let key: [u8; 42] = derive(&[0x0b; 22], &salt, &[&info[..4], &info[4..]]);
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );
    }

    /// Encrypts `plain` as Apple does: segments of `size` bytes, `per` of them in a cluster
    pub fn encrypt(plain: &[u8], key: &[u8], size: usize, per: usize) -> Vec<u8> {
        let seal = |keys: Keys, data: &mut [u8], with: &[&[u8]]| -> [u8; MAC] {
            let k = &keys.0;
            ctr::Ctr128BE::<aes::Aes256>::new((&k[32..64]).into(), (&k[64..]).into())
                .apply_keystream(data);
            let extra: usize = with.iter().map(|w| w.len()).sum();
            let mut m = hmac(&k[..32], with);
            m.update(data);
            m.update(&(extra as u64).to_le_bytes());
            m.finalize().into_bytes().into()
        };
        let (kind, salt) = ([1, 0, 0, 0], [9; 32]);
        let main: [u8; 32] = derive(key, &salt, &[b"AEA_AMK", &kind]);
        // from the last cluster back: each holds the MAC of the next
        let (mut clusters, mut next) = (Vec::new(), [0; MAC]);
        for (c, data) in plain.chunks(size * per).enumerate().rev() {
            let key: [u8; 32] = derive(&main, &[], &[b"AEA_CK", &(c as u32).to_le_bytes()]);
            let (mut table, mut macs, mut stored) = (Vec::new(), next.to_vec(), Vec::new());
            for (i, plain) in data.chunks(size).enumerate() {
                let mut packed = Vec::new();
                lzfse_rust::encode_bytes(plain, &mut packed).unwrap();
                if packed.len() >= plain.len() {
                    packed = plain.to_vec();
                }
                table.extend((plain.len() as u32).to_le_bytes());
                table.extend((packed.len() as u32).to_le_bytes());
                table.extend([0; 32]); // the checksum
                macs.extend(seal(
                    Keys::new(&key, b"AEA_SK", Some(i as u32)),
                    &mut packed,
                    &[],
                ));
                stored.extend(packed);
            }
            table.resize(40 * per, 0);
            macs.resize(MAC * (per + 1), 0);
            next = seal(Keys::new(&key, b"AEA_CHEK", None), &mut table, &[&macs]);
            clusters.push([table, macs, stored].concat());
        }
        clusters.reverse();
        let mut root = [0; 48];
        root[..8].copy_from_slice(&(plain.len() as u64).to_le_bytes());
        root[16..20].copy_from_slice(&(size as u32).to_le_bytes());
        root[20..24].copy_from_slice(&(per as u32).to_le_bytes());
        root[24..26].copy_from_slice(&[b'e', 2]);
        let mac = seal(
            Keys::new(&main, b"AEA_RHEK", None),
            &mut root,
            &[&next, &[]],
        );
        let mut out = b"AEA1".to_vec();
        out.extend(kind);
        out.extend([0; 4]); // no auth data
        out.extend([&salt[..], &mac, &root, &next].concat());
        out.extend(clusters.concat());
        out
    }
}
