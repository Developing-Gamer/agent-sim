//! A small baseline JPEG encoder (JFIF, 4:2:0, the example tables of ITU T.81 Annex K) for screenshots that agents
//! read: a phone's screen at one pixel per point is about a twentieth of the full-size PNG.
//!
//! Written from the standard: colour conversion as JFIF gives it, a separable floating-point DCT, quantisation tables
//! scaled by quality as is usual, and the Annex K Huffman tables.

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
    acc: u32,
    n: u32,
}

impl Bits {
    fn put(&mut self, code: u32, len: u32) {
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

/// cos table for the DCT: C[u][x] = c(u)/2 * cos((2x+1)uπ/16), c(0) = 1/√2, else 1.
fn dct_table() -> [[f32; 8]; 8] {
    let mut c = [[0f32; 8]; 8];
    for (u, row) in c.iter_mut().enumerate() {
        let cu = if u == 0 {
            std::f32::consts::FRAC_1_SQRT_2
        } else {
            1.0
        };
        for (x, v) in row.iter_mut().enumerate() {
            *v = cu / 2.0 * (((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI) / 16.0).cos();
        }
    }
    c
}

struct Encoder {
    bits: Bits,
    cos: [[f32; 8]; 8],
    qy: [u16; 64],
    qc: [u16; 64],
    dc_y: Huff,
    ac_y: Huff,
    dc_c: Huff,
    ac_c: Huff,
}

impl Encoder {
    /// Transforms, quantises and writes one 8x8 block (level-shifted samples, row by row); returns its DC value.
    fn block(&mut self, px: &[f32; 64], luma: bool, prev_dc: i32) -> i32 {
        let c = &self.cos;
        let mut tmp = [0f32; 64];
        for y in 0..8 {
            for u in 0..8 {
                tmp[y * 8 + u] = (0..8).map(|x| c[u][x] * px[y * 8 + x]).sum();
            }
        }
        let q = if luma { &self.qy } else { &self.qc };
        let mut zz = [0i32; 64];
        for (i, &nat) in ZIGZAG.iter().enumerate() {
            let (v, u) = (nat / 8, nat % 8);
            let f: f32 = (0..8).map(|y| c[v][y] * tmp[y * 8 + u]).sum();
            zz[i] = (f / q[nat] as f32).round() as i32;
        }
        let (dc, ac) = if luma {
            (&self.dc_y, &self.ac_y)
        } else {
            (&self.dc_c, &self.ac_c)
        };
        let put = |b: &mut Bits, h: &Huff, sym: u8| {
            let (code, len) = h.0[sym as usize];
            b.put(code as u32, len as u32);
        };
        // a value as its size category and the bits that follow it
        let magnitude = |v: i32| -> (u32, u32) {
            let size = 32 - v.unsigned_abs().leading_zeros();
            let bits = if v < 0 { (v - 1) as u32 } else { v as u32 };
            (size, bits)
        };
        let diff = zz[0] - prev_dc;
        let (s, b) = magnitude(diff);
        put(&mut self.bits, dc, s as u8);
        if s > 0 {
            self.bits.put(b, s);
        }
        let mut run = 0;
        for &v in &zz[1..] {
            if v == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                put(&mut self.bits, ac, 0xf0);
                run -= 16;
            }
            let (s, b) = magnitude(v);
            put(&mut self.bits, ac, ((run << 4) | s) as u8);
            self.bits.put(b, s);
            run = 0;
        }
        if run > 0 {
            put(&mut self.bits, ac, 0x00);
        }
        zz[0]
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// Encodes packed RGB (`w * h * 3` bytes) as a baseline JPEG of `quality` 1-100.
pub fn encode_rgb(rgb: &[u8], w: usize, h: usize, quality: u8) -> Vec<u8> {
    assert!(w > 0 && h > 0 && w <= 65535 && h <= 65535 && rgb.len() >= w * h * 3);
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

    let mut e = Encoder {
        bits: Bits { out, acc: 0, n: 0 },
        cos: dct_table(),
        qy,
        qc,
        dc_y: Huff::new(&DC_LUMA_BITS, &DC_VALS),
        ac_y: Huff::new(&AC_LUMA_BITS, &AC_LUMA_VALS),
        dc_c: Huff::new(&DC_CHROMA_BITS, &DC_VALS),
        ac_c: Huff::new(&AC_CHROMA_BITS, &AC_CHROMA_VALS),
    };
    // edge pixels repeat past the image's right and bottom, so partial blocks do not ring
    let at = |x: usize, y: usize| {
        let i = (y.min(h - 1) * w + x.min(w - 1)) * 3;
        (rgb[i] as f32, rgb[i + 1] as f32, rgb[i + 2] as f32)
    };
    let (mut dy, mut dcb, mut dcr) = (0, 0, 0);
    for my in (0..h).step_by(16) {
        for mx in (0..w).step_by(16) {
            let mut ys = [[0f32; 64]; 4];
            let mut cb = [0f32; 64];
            let mut cr = [0f32; 64];
            for y in 0..16 {
                for x in 0..16 {
                    let (r, g, b) = at(mx + x, my + y);
                    let blk = (y / 8) * 2 + x / 8;
                    ys[blk][(y % 8) * 8 + x % 8] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    let ci = (y / 2) * 8 + x / 2;
                    cb[ci] += (-0.168_736 * r - 0.331_264 * g + 0.5 * b) / 4.0;
                    cr[ci] += (0.5 * r - 0.418_688 * g - 0.081_312 * b) / 4.0;
                }
            }
            for blk in &ys {
                dy = e.block(blk, true, dy);
            }
            dcb = e.block(&cb, false, dcb);
            dcr = e.block(&cr, false, dcr);
        }
    }
    e.bits.flush();
    let mut out = e.bits.out;
    out.extend_from_slice(&[0xff, 0xd9]);
    out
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
    fn a_frame_is_one_well_formed_jpeg() {
        // a gradient with an odd size, so the right and bottom blocks are partial
        let (w, h) = (37, 21);
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                [(x * 6) as u8, (y * 12) as u8, ((x + y) * 4) as u8]
            })
            .collect();
        let j = encode_rgb(&rgb, w, h, 80);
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
