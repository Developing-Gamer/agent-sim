//! BGRA frames to H.264, one frame in and one access unit out, with no buffering in between.

use anyhow::{Context, Result};
use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, ColorPrimaries, Complexity, Encoder, EncoderConfig, FrameRate, FrameType,
    IntraFramePeriod, Profile, RateControlMode, SpsPpsStrategy, TransferCharacteristics, UsageType,
    VuiConfig,
};
use openh264::formats::YUVSlices;

use crate::wide::wide;

/// I420 planes of a frame scaled down by an integer factor.
#[derive(Default)]
pub struct Yuv {
    pub width: usize,
    pub height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Yuv {
    pub fn y_plane(&self) -> &[u8] {
        &self.y
    }

    /// All of the picture, in the order raw I420 has it.
    pub fn planes(&self) -> [&[u8]; 3] {
        [&self.y, &self.u, &self.v]
    }
}

/// BT.601 limited range, from 8-bit sums of `n` pixels.
#[inline(always)]
fn luma(r: u32, g: u32, b: u32, n: u32) -> u8 {
    (((66 * r + 129 * g + 25 * b) / n + 128) >> 8) as u8 + 16
}
#[inline(always)]
fn chroma(r: u32, g: u32, b: u32, n: u32) -> (u8, u8) {
    let (r, g, b) = ((r / n) as i32, (g / n) as i32, (b / n) as i32);
    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    (u.clamp(0, 255) as u8, v.clamp(0, 255) as u8)
}

/// A frame with more pixels than this is split between threads, up to four. A 2x phone's has fewer: one thread takes
/// 0.6 ms for it, and four would save a third of that time for half as much CPU time again.
const PIXELS_PER_THREAD: usize = 2_000_000;

/// Converts packed BGRA to I420, averaging `scale` x `scale` blocks; output sizes are rounded down to even. The planes
/// go into `yuv`, over what it had, so a stream does not need new memory for every frame.
pub fn bgra_to_i420(bgra: &[u8], width: usize, height: usize, scale: usize, yuv: &mut Yuv) {
    match scale {
        0 | 1 => convert::<1>(bgra, width, height, yuv),
        2 => convert::<2>(bgra, width, height, yuv),
        3 => convert::<3>(bgra, width, height, yuv),
        _ => convert::<4>(bgra, width, height, yuv),
    }
}

fn convert<const S: usize>(bgra: &[u8], width: usize, height: usize, yuv: &mut Yuv) {
    let ow = (width / S) & !1;
    let oh = (height / S) & !1;
    (yuv.width, yuv.height) = (ow, oh);
    yuv.y.resize(ow * oh, 0);
    yuv.u.resize(ow / 2 * (oh / 2), 0);
    yuv.v.resize(ow / 2 * (oh / 2), 0);
    if ow == 0 || oh == 0 {
        return;
    }
    let convert = match S {
        1 => convert_full_wide,
        2 => convert_half_wide,
        _ => convert_band::<S>,
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min((width * height).div_ceil(PIXELS_PER_THREAD))
        .clamp(1, 4);
    // bands of whole 2-row blocks
    let band = (oh / 2).div_ceil(threads) * 2;
    std::thread::scope(|s| {
        let mut bands = (yuv.y.chunks_mut(band * ow))
            .zip(yuv.u.chunks_mut(band / 2 * (ow / 2)))
            .zip(yuv.v.chunks_mut(band / 2 * (ow / 2)))
            .enumerate()
            .map(|(i, ((y, u), v))| move || convert(bgra, width, ow, i * band, y, u, v));
        let first = bands.next();
        for band in bands {
            s.spawn(band);
        }
        if let Some(mut first) = first {
            first(); // on this thread
        }
    });
}

/// Converts output rows from `first` on into this band's slices of the three planes.
fn convert_band<const S: usize>(
    bgra: &[u8],
    width: usize,
    ow: usize,
    first: usize,
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
) {
    let n = (S * S) as u32;
    let rows = y.len() / ow;
    for by in (0..rows).step_by(2) {
        for bx in (0..ow).step_by(2) {
            let (mut cr, mut cg, mut cb) = (0u32, 0u32, 0u32);
            for dy in 0..2 {
                let oy = first + by + dy;
                for dx in 0..2 {
                    let ox = bx + dx;
                    let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                    for sy in 0..S {
                        let row = ((oy * S + sy) * width + ox * S) * 4;
                        let px = &bgra[row..row + S * 4];
                        for sx in 0..S {
                            b += px[sx * 4] as u32;
                            g += px[sx * 4 + 1] as u32;
                            r += px[sx * 4 + 2] as u32;
                        }
                    }
                    y[(by + dy) * ow + ox] = luma(r, g, b, n);
                    cr += r;
                    cg += g;
                    cb += b;
                }
            }
            let (cu, cv) = chroma(cr, cg, cb, n * 4);
            let i = by / 2 * (ow / 2) + bx / 2;
            u[i] = cu;
            v[i] = cv;
        }
    }
}

/// `convert_band` for a frame at full size, which is how a 2x phone streams: the same planes, from loops the compiler
/// can turn into vector instructions.
#[inline(always)]
fn convert_full(
    bgra: &[u8],
    width: usize,
    ow: usize,
    first: usize,
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
) {
    let rows = bgra.chunks_exact(2 * width * 4).skip(first / 2);
    let planes = (y.chunks_exact_mut(2 * ow))
        .zip(u.chunks_exact_mut(ow / 2))
        .zip(v.chunks_exact_mut(ow / 2));
    for (rows, ((y, u), v)) in rows.zip(planes) {
        let (top, bottom) = rows.split_at(width * 4);
        for (y, row) in y.chunks_exact_mut(ow).zip([top, bottom]) {
            for (y, px) in y.iter_mut().zip(row.as_chunks::<4>().0) {
                // `luma` of one pixel, whose sum fits 16 bits: twice as many at a time as with 32
                let [b, g, r] = [px[0], px[1], px[2]].map(u16::from);
                *y = ((66 * r + 129 * g + 25 * b + 128) >> 8) as u8 + 16;
            }
        }
        let fours = (top.as_chunks::<8>().0.iter()).zip(bottom.as_chunks::<8>().0);
        for ((u, v), (t, b)) in u.iter_mut().zip(v).zip(fours) {
            let at = |px: &[u8]| u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
            let four = [at(t), at(&t[4..]), at(b), at(&b[4..])];
            let sum = |shift: u32| four.iter().map(|px| px >> shift & 255).sum();
            (*u, *v) = chroma(sum(16), sum(8), sum(0), 4);
        }
    }
}

wide! {
    fn convert_full_wide = convert_full(
        bgra: &[u8],
        width: usize,
        ow: usize,
        first: usize,
        y: &mut [u8],
        u: &mut [u8],
        v: &mut [u8],
    )
}

/// `convert_band` for a frame at half size, which is how a 3x phone streams: as in `convert_full`, the same planes from
/// loops for vector instructions.
#[inline(always)]
fn convert_half(
    bgra: &[u8],
    width: usize,
    ow: usize,
    first: usize,
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
) {
    // two output rows: for each of their pixels, blue and red of the four pixels behind it, summed in one number, and
    // green in another
    let (mut br, mut ga) = (vec![0u32; 2 * ow], vec![0u32; 2 * ow]);
    let rows = bgra.chunks_exact(4 * width * 4).skip(first / 2);
    let planes = (y.chunks_exact_mut(2 * ow))
        .zip(u.chunks_exact_mut(ow / 2))
        .zip(v.chunks_exact_mut(ow / 2));
    for (rows, ((y, u), v)) in rows.zip(planes) {
        let sums = br.chunks_exact_mut(ow).zip(ga.chunks_exact_mut(ow));
        for (rows, (br, ga)) in rows.chunks_exact(2 * width * 4).zip(sums) {
            let (top, bottom) = rows.split_at(width * 4);
            let fours = (top.as_chunks::<8>().0.iter()).zip(bottom.as_chunks::<8>().0);
            for ((br, ga), (t, b)) in br.iter_mut().zip(ga).zip(fours) {
                let at = |px: &[u8]| u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let four = [at(t), at(&t[4..]), at(b), at(&b[4..])];
                let two = |shift: u32| four.iter().map(|px| px >> shift & 0x00ff_00ff).sum();
                (*br, *ga) = (two(0), two(8));
            }
        }
        for (y, (br, ga)) in y.iter_mut().zip(br.iter().zip(&ga)) {
            *y = luma(br >> 16, ga & 0xffff, br & 0xffff, 4);
        }
        let ((br0, br1), (ga0, ga1)) = (br.split_at(ow), ga.split_at(ow));
        let br = br0.as_chunks::<2>().0.iter().zip(br1.as_chunks::<2>().0);
        let ga = ga0.as_chunks::<2>().0.iter().zip(ga1.as_chunks::<2>().0);
        for ((u, v), ((br0, br1), (ga0, ga1))) in u.iter_mut().zip(v).zip(br.zip(ga)) {
            let br = br0[0] + br0[1] + br1[0] + br1[1];
            let ga = ga0[0] + ga0[1] + ga1[0] + ga1[1];
            (*u, *v) = chroma(br >> 16, ga & 0xffff, br & 0xffff, 16);
        }
    }
}

wide! {
    fn convert_half_wide = convert_half(
        bgra: &[u8],
        width: usize,
        ow: usize,
        first: usize,
        y: &mut [u8],
        u: &mut [u8],
        v: &mut [u8],
    )
}

pub struct Encoded {
    pub keyframe: bool,
    pub annexb: Vec<u8>,
}

/// An OpenH264 encoder tuned for low latency. Its camera mode encodes a phone screen about three times faster than
/// its screen-content mode, and sharper (measured with `agent-sim encode-bench`).
pub struct VideoEncoder {
    encoder: Encoder,
    size: (usize, usize),
}

impl VideoEncoder {
    pub fn new(bitrate_bps: u32) -> Result<Self> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::CameraVideoRealTime)
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(60.0))
            .skip_frames(false)
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            // sRGB, turned into BT.601's limited range by `bgra_to_i420`. A viewer that is not told takes a picture of
            // this size for BT.709, and shows other colours
            .vui(
                VuiConfig::bt601()
                    .color_primaries(ColorPrimaries::Bt709)
                    .transfer_characteristics(TransferCharacteristics::Srgb),
            )
            .intra_frame_period(IntraFramePeriod::from_num_frames(0));
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .context("starting the H.264 encoder")?;
        Ok(Self {
            encoder,
            size: (0, 0),
        })
    }

    /// The next frame is a keyframe (a new viewer, or a decoder that lost its place).
    pub fn force_keyframe(&mut self) {
        self.encoder.force_intra_frame();
    }

    pub fn encode(&mut self, yuv: &Yuv) -> Result<Encoded> {
        if self.size != (yuv.width, yuv.height) {
            self.size = (yuv.width, yuv.height);
            self.encoder.force_intra_frame();
        }
        let slices = YUVSlices::new(
            (&yuv.y, &yuv.u, &yuv.v),
            (yuv.width, yuv.height),
            (yuv.width, yuv.width / 2, yuv.width / 2),
        );
        let stream = self.encoder.encode(&slices).context("encoding a frame")?;
        Ok(Encoded {
            keyframe: matches!(stream.frame_type(), FrameType::IDR | FrameType::I),
            annexb: stream.to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_and_black_map_to_limited_range() {
        let mut yuv = Yuv::default();
        bgra_to_i420(&[255; 4 * 4 * 4], 4, 4, 2, &mut yuv);
        assert_eq!((yuv.width, yuv.height), (2, 2));
        assert_eq!(yuv.y[0], 235);
        assert_eq!((yuv.u[0], yuv.v[0]), (128, 128));
        bgra_to_i420(&[0; 4 * 4 * 4], 4, 4, 2, &mut yuv);
        assert_eq!(yuv.y[0], 16);
    }

    type Convert = fn(&[u8], usize, usize, usize, &mut [u8], &mut [u8], &mut [u8]);

    /// What `convert`, one of the fast loops, makes of a whole frame, and what `convert_band` does.
    fn both<const S: usize>(convert: Convert) -> [[Vec<u8>; 3]; 2] {
        // an odd width, so that each row leaves something over, and enough pixels for the widest vectors
        let (width, height) = (S * 74 + 1, S * 26);
        let bgra = crate::wide::noise(width * height * 4);
        [convert, convert_band::<S>].map(|convert| {
            let (mut y, mut u, mut v) = (vec![0; 74 * 26], vec![0; 37 * 13], vec![0; 37 * 13]);
            // in two parts, as threads do
            let ((y0, y1), (u0, u1), (v0, v1)) = (
                y.split_at_mut(74 * 12),
                u.split_at_mut(37 * 6),
                v.split_at_mut(37 * 6),
            );
            convert(&bgra, width, 74, 0, y0, u0, v0);
            convert(&bgra, width, 74, 12, y1, u1, v1);
            [y, u, v]
        })
    }

    #[test]
    fn the_fast_loops_give_the_same_colours() {
        for [fast, plain] in [
            both::<1>(convert_full),
            both::<1>(convert_full_wide),
            both::<2>(convert_half),
            both::<2>(convert_half_wide),
        ] {
            assert_eq!(fast, plain);
        }
    }

    #[test]
    fn a_frames_bands_come_together() {
        // wide enough for more than one thread, then a small one into the same planes
        let bgra = crate::wide::noise(2001 * 1102 * 4);
        let mut got = Yuv::default();
        for (width, height, oh) in [(2001, 1102, 1102), (37, 27, 26)] {
            bgra_to_i420(&bgra, width, height, 1, &mut got);
            let ow = width - 1;
            assert_eq!((got.width, got.height), (ow, oh));
            let (mut y, mut u) = (vec![0; ow * oh], vec![0; ow / 2 * (oh / 2)]);
            let mut v = u.clone();
            convert_band::<1>(&bgra, width, ow, 0, &mut y, &mut u, &mut v);
            assert!((&got.y, &got.u, &got.v) == (&y, &u, &v));
        }
    }

    #[test]
    fn encodes_a_keyframe_first() {
        let frame = vec![128u8; 64 * 64 * 4];
        let mut yuv = Yuv::default();
        bgra_to_i420(&frame, 64, 64, 1, &mut yuv);
        let mut enc = VideoEncoder::new(1_000_000).unwrap();
        let out = enc.encode(&yuv).unwrap();
        assert!(out.keyframe);
        assert!(out.annexb.starts_with(&[0, 0, 0, 1]));
    }
}
