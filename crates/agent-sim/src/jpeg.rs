//! A small baseline JPEG encoder (JFIF, 4:2:0, the example tables of ITU T.81 Annex K) for screenshots that agents
//! read: a phone's screen at one pixel per point is about a twentieth of the full-size PNG.
//!
//! Written from the standard: colour conversion as JFIF gives it, a separable floating-point DCT, quantisation tables
//! scaled by quality as is usual, and the Annex K Huffman tables. The arithmetic goes eight values at a time, in loops
//! the compiler turns into vector instructions: most of an agent's screenshot used to be spent here.

use crate::wide::wide;

/// Annex K.1 luminance and chrominance quantisation tables, in natural (row by row) order.
const Q_LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const Q_CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// ZIGZAG[i] is the natural index of the i-th coefficient in zigzag order.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Annex K.3 Huffman tables: code counts per length 1..16, then the symbols.
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

/// A Huffman table as (code, length) per symbol.
struct Huff([(u16, u8); 256]);

impl Huff {
    /// The canonical codes of a table given as counts per length and symbols (T.81 Annex C).
    fn new(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut t = [(0u16, 0u8); 256];
        let mut code = 0u16;
        let mut k = 0;
        for (i, &n) in bits.iter().enumerate() {
            for _ in 0..n {
                t[vals[k] as usize] = (code, i as u8 + 1);
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        Self(t)
    }
}

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    /// Writes the low `len` (at most 32) bits of `code`.
    #[inline(always)]
    fn put(&mut self, code: u64, len: u32) {
        self.acc = (self.acc << len) | (code & ((1 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            let b = (self.acc >> (self.n - 8)) as u8;
            self.out.push(b);
            if b == 0xff {
                self.out.push(0); // stuffed so it is not read as a marker
            }
            self.n -= 8;
        }
        self.acc &= (1 << self.n) - 1;
    }
    fn flush(&mut self) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad); // pad with ones, as T.81 F.1.2.3 says
        }
    }
}

/// A quantisation table scaled for `quality` (1-100), in natural order.
fn scaled(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let q = quality.clamp(1, 100) as u32;
    let s = if q < 50 { 5000 / q } else { 200 - 2 * q };
    base.map(|v| ((v as u32 * s + 50) / 100).clamp(1, 255) as u16)
}

/// An 8x8 block of samples or coefficients.
type Block = [[f32; 8]; 8];

/// The DCT of T.81 A.3.3 over the rows of `b`, for its eight columns at once: `b[u][i]` becomes the sum over x of
/// c(u)/2 * cos((2x+1)uπ/16) * `b[x][i]`, with c(0) = 1/√2, else 1. Samples 7-x and x share their cosines, up to the
/// sign, so their sums give the even coefficients and their differences the odd ones.
#[inline(always)]
fn dct(b: &mut Block) {
    // half the cosine of uπ/16; c4 / 2 is also c(0)/2
    const C1: f32 = 0.490_392_64;
    const C2: f32 = 0.461_939_77;
    const C3: f32 = 0.415_734_8;
    const C4: f32 = 0.353_553_4;
    const C5: f32 = 0.277_785_12;
    const C6: f32 = 0.191_341_72;
    const C7: f32 = 0.097_545_16;
    #[allow(clippy::needless_range_loop)] // `i` goes over columns, not over `b`
    for i in 0..8 {
        let s = [0, 1, 2, 3].map(|x| b[x][i] + b[7 - x][i]);
        let d = [0, 1, 2, 3].map(|x| b[x][i] - b[7 - x][i]);
        let (outer, inner) = (s[0] + s[3], s[1] + s[2]);
        let (e, f) = (s[0] - s[3], s[1] - s[2]);
        b[0][i] = C4 * (outer + inner);
        b[4][i] = C4 * (outer - inner);
        b[2][i] = C2 * e + C6 * f;
        b[6][i] = C6 * e - C2 * f;
        b[1][i] = C1 * d[0] + C3 * d[1] + C5 * d[2] + C7 * d[3];
        b[3][i] = C3 * d[0] - C7 * d[1] - C1 * d[2] - C5 * d[3];
        b[5][i] = C5 * d[0] - C1 * d[1] + C7 * d[2] + C3 * d[3];
        b[7][i] = C7 * d[0] - C5 * d[1] + C3 * d[2] - C1 * d[3];
    }
}

#[inline(always)]
fn transpose(b: &Block) -> Block {
    std::array::from_fn(|y| std::array::from_fn(|x| b[x][y]))
}

/// What one colour component is encoded with.
struct Tables {
    /// One over each quantisation step, for coefficients in rows of v (`block` leaves them turned that way).
    steps: [f32; 64],
    dc: Huff,
    ac: Huff,
}

impl Tables {
    fn new(q: &[u16; 64], dc: &[u8; 16], ac: (&[u8; 16], &[u8])) -> Self {
        Self {
            steps: std::array::from_fn(|i| 1.0 / f32::from(q[i % 8 * 8 + i / 8])),
            dc: Huff::new(dc, &DC_VALS),
            ac: Huff::new(ac.0, ac.1),
        }
    }
}

/// Transforms, quantises and writes one block (level-shifted samples, `b[y][x]`); returns its DC value.
#[inline(always)]
fn block(bits: &mut Bits, t: &Tables, mut b: Block, prev_dc: i32) -> i32 {
    dct(&mut b);
    let mut c = transpose(&b);
    dct(&mut c);
    let mut q = [0i32; 64];
    for (q, (c, step)) in q.iter_mut().zip(c.as_flattened().iter().zip(&t.steps)) {
        let v = c * step;
        *q = (v + 0.5f32.copysign(v)) as i32;
    }
    // a value as its size category, after the code for it, and the bits that follow
    let mut put = |h: &Huff, run: u32, v: i32| {
        let size = 32 - v.unsigned_abs().leading_zeros();
        let (code, len) = h.0[(run << 4 | size) as usize];
        let low = (if v < 0 { v - 1 } else { v }) as u64 & ((1 << size) - 1);
        bits.put(u64::from(code) << size | low, u32::from(len) + size);
    };
    put(&t.dc, 0, q[0] - prev_dc);
    // most of a screen is flat: nothing but the DC value
    let mut run = 0;
    if q[1..].iter().fold(0, |any, v| any | v) != 0 {
        for &n in &ZIGZAG[1..] {
            let v = q[n % 8 * 8 + n / 8];
            if v == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                put(&t.ac, 15, 0);
                run -= 16;
            }
            put(&t.ac, run, v);
            run = 0;
        }
    } else {
        run = 63;
    }
    if run > 0 {
        put(&t.ac, 0, 0);
    }
    q[0]
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// Encodes packed BGRA (`w * h * 4` bytes; the alpha is left out) as a baseline JPEG of `quality` 1-100.
pub fn encode(bgra: &[u8], w: usize, h: usize, quality: u8) -> Vec<u8> {
    assert!(w > 0 && h > 0 && w <= 65535 && h <= 65535 && bgra.len() >= w * h * 4);
    let mut out = Vec::with_capacity(w * h / 4);
    out.extend_from_slice(&[0xff, 0xd8]);
    segment(
        &mut out,
        0xe0,
        b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00",
    );
    let (qy, qc) = (scaled(&Q_LUMA, quality), scaled(&Q_CHROMA, quality));
    for (id, q) in [(0u8, &qy), (1, &qc)] {
        let mut body = vec![id];
        body.extend(ZIGZAG.iter().map(|&n| q[n] as u8));
        segment(&mut out, 0xdb, &body);
    }
    let mut sof = vec![8];
    sof.extend_from_slice(&(h as u16).to_be_bytes());
    sof.extend_from_slice(&(w as u16).to_be_bytes());
    sof.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    segment(&mut out, 0xc0, &sof);
    for (class_id, bits, vals) in [
        (0x00u8, &DC_LUMA_BITS, &DC_VALS[..]),
        (0x10, &AC_LUMA_BITS, &AC_LUMA_VALS[..]),
        (0x01, &DC_CHROMA_BITS, &DC_VALS[..]),
        (0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS[..]),
    ] {
        let mut body = vec![class_id];
        body.extend_from_slice(bits);
        body.extend_from_slice(vals);
        segment(&mut out, 0xc4, &body);
    }
    segment(&mut out, 0xda, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let luma = Tables::new(&qy, &DC_LUMA_BITS, (&AC_LUMA_BITS, &AC_LUMA_VALS));
    let chroma = Tables::new(&qc, &DC_CHROMA_BITS, (&AC_CHROMA_BITS, &AC_CHROMA_VALS));
    let mut bits = Bits { out, acc: 0, n: 0 };
    scan_wide(&mut bits, bgra, w, h, &luma, &chroma);
    bits.flush();
    let mut out = bits.out;
    out.extend_from_slice(&[0xff, 0xd9]);
    out
}

/// Writes all blocks of a picture, luma and chroma in turn.
#[inline(always)]
fn scan(bits: &mut Bits, bgra: &[u8], w: usize, h: usize, luma: &Tables, chroma: &Tables) {
    let (mut dy, mut dcb, mut dcr) = (0, 0, 0);
    // a row of 16x16 blocks at a time: its pixels, its luma, and its chroma at half size
    let (wide, half) = (w.next_multiple_of(16), w.next_multiple_of(16) / 2);
    let mut px = vec![0u32; wide * 16];
    let mut ys = vec![0f32; wide * 16];
    let (mut cbs, mut crs) = (vec![0f32; half * 8], vec![0f32; half * 8]);
    for my in (0..h).step_by(16) {
        for (y, line) in px.chunks_exact_mut(wide).enumerate() {
            // edge pixels repeat past the image's right and bottom, so partial blocks do not ring
            let row = &bgra[(my + y).min(h - 1) * w * 4..][..w * 4];
            for (p, b) in line.iter_mut().zip(row.as_chunks().0) {
                *p = u32::from_le_bytes(*b);
            }
            let edge = line[w - 1];
            line[w..].fill(edge);
        }
        for (out, p) in ys.iter_mut().zip(&px) {
            let [r, g, b] = [p >> 16 & 255, p >> 8 & 255, p & 255].map(|c| c as i32 as f32);
            *out = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
        }
        for y in 0..8 {
            let (top, bottom) = px[2 * y * wide..][..2 * wide].split_at(wide);
            let pairs = (top.as_chunks::<2>().0.iter()).zip(bottom.as_chunks::<2>().0);
            let out = cbs[y * half..].iter_mut().zip(&mut crs[y * half..]);
            for ((cb, cr), (t, u)) in out.zip(pairs) {
                let sum = |shift: u32| {
                    let c = |p: u32| p >> shift & 255;
                    (c(t[0]) + c(t[1]) + c(u[0]) + c(u[1])) as i32 as f32 / 4.0
                };
                let (r, g, b) = (sum(16), sum(8), sum(0));
                *cb = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                *cr = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
            }
        }
        let at = |plane: &[f32], stride: usize, x: usize, y: usize| -> Block {
            std::array::from_fn(|i| plane[(y + i) * stride + x..][..8].try_into().unwrap())
        };
        for x in (0..wide).step_by(16) {
            for (dx, dy_) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                dy = block(bits, luma, at(&ys, wide, x + dx, dy_), dy);
            }
            dcb = block(bits, chroma, at(&cbs, half, x / 2, 0), dcb);
            dcr = block(bits, chroma, at(&crs, half, x / 2, 0), dcr);
        }
    }
}

wide! {
    fn scan_wide = scan(
        bits: &mut Bits,
        bgra: &[u8],
        w: usize,
        h: usize,
        luma: &Tables,
        chroma: &Tables,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_hold_as_many_symbols_as_their_counts_say() {
        for (bits, n) in [
            (&DC_LUMA_BITS, DC_VALS.len()),
            (&DC_CHROMA_BITS, DC_VALS.len()),
            (&AC_LUMA_BITS, AC_LUMA_VALS.len()),
            (&AC_CHROMA_BITS, AC_CHROMA_VALS.len()),
        ] {
            assert_eq!(bits.iter().map(|&b| b as usize).sum::<usize>(), n);
        }
        let mut seen = [false; 64];
        for &z in &ZIGZAG {
            assert!(!seen[z]);
            seen[z] = true;
        }
    }

    #[test]
    fn dct_is_the_one_the_standard_gives() {
        // samples without any symmetry
        let b: Block =
            std::array::from_fn(|y| std::array::from_fn(|x| ((y * 37 + x * 101) % 256) as f32));
        let mut got = b;
        dct(&mut got);
        for (u, row) in got.iter().enumerate() {
            let c = if u == 0 { 0.5f64.sqrt() } else { 1.0 };
            for (i, got) in row.iter().enumerate() {
                let sum: f64 = (0..8)
                    .map(|x| {
                        let angle = (2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0;
                        c / 2.0 * angle.cos() * f64::from(b[x][i])
                    })
                    .sum();
                assert!((sum - f64::from(*got)).abs() < 1e-3, "{u} {i}");
            }
        }
    }

    #[test]
    fn stuffs_ff_bytes() {
        let mut b = Bits {
            out: Vec::new(),
            acc: 0,
            n: 0,
        };
        b.put(0xff, 8);
        b.put(0x1, 1);
        b.flush();
        assert_eq!(b.out, vec![0xff, 0x00, 0xff, 0x00]);
    }

    #[test]
    fn the_scan_is_the_same_with_wider_vectors() {
        // every coefficient there can be, and blocks that reach past the right and bottom
        let (w, h) = (70, 37);
        let bgra = crate::wide::noise(w * h * 4);
        let tables = |q, dc, ac| Tables::new(&scaled(q, 90), dc, ac);
        let luma = tables(&Q_LUMA, &DC_LUMA_BITS, (&AC_LUMA_BITS, &AC_LUMA_VALS));
        let chroma = tables(
            &Q_CHROMA,
            &DC_CHROMA_BITS,
            (&AC_CHROMA_BITS, &AC_CHROMA_VALS),
        );
        let [plain, wide] = [scan, scan_wide].map(|scan| {
            let mut bits = Bits {
                out: Vec::new(),
                acc: 0,
                n: 0,
            };
            scan(&mut bits, &bgra, w, h, &luma, &chroma);
            bits.flush();
            bits.out
        });
        assert!(plain.len() > 1000);
        assert_eq!(plain, wide);
    }

    #[test]
    fn a_frame_is_one_well_formed_jpeg() {
        // a gradient with an odd size, so the right and bottom blocks are partial
        let (w, h) = (37, 21);
        let bgra: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                [((x + y) * 4) as u8, (y * 12) as u8, (x * 6) as u8, 255]
            })
            .collect();
        let j = encode(&bgra, w, h, 80);
        assert_eq!(&j[..2], &[0xff, 0xd8]);
        assert_eq!(&j[j.len() - 2..], &[0xff, 0xd9]);
        // after the scan header, no marker but the end: every 0xff is stuffed
        let sos = j.windows(2).position(|p| p == [0xff, 0xda]).unwrap();
        let len = u16::from_be_bytes([j[sos + 2], j[sos + 3]]) as usize;
        let data = &j[sos + 2 + len..j.len() - 2];
        for (i, &b) in data.iter().enumerate() {
            if b == 0xff {
                assert_eq!(data[i + 1], 0);
            }
        }
        if let Some(p) = std::env::var_os("AGENT_SIM_JPEG_TEST_OUT") {
            std::fs::write(p, &j).unwrap();
        }
    }
}
