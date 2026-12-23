//! Recordings of the screen: H.264 in an MP4, encoded by ffmpeg from the frames it is given.
//!
//! Each frame carries the time it appeared, so a screen that does not change costs nothing: it used to be sent,
//! converted and encoded again for every tick of the frame rate. Raw video through a pipe has no times, so the frames
//! go to ffmpeg as a Matroska stream (RFC 8794, RFC 9559) of the few elements that takes.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

/// An MP4 being written.
pub struct Mp4 {
    ffmpeg: Child,
    stdin: ChildStdin,
    fps: u32,
    /// What the first write that failed said: ffmpeg ended, and `finish` tells why.
    broken: Option<std::io::Error>,
}

impl Mp4 {
    /// Starts one of `w`x`h` BGRA frames, at times in steps of 1/`fps` s, turned upright as a screenshot is.
    pub fn start(out: &Path, w: usize, h: usize, fps: u32, orientation: &str) -> Result<Self> {
        let fps = fps.max(1);
        // H.264 in yuv420p wants even sides
        let mut vf = String::from("scale=trunc(iw/2)*2:trunc(ih/2)*2");
        if let Some(turn) = upright(orientation) {
            vf = format!("{turn},{vf}");
        }
        let mut ffmpeg = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y"])
            // one frame says all there is to know about the stream: do not hold back more to look at
            .args(["-f", "matroska", "-probesize", "32", "-i", "-"])
            .args(["-vf", &vf, "-fps_mode", "vfr"])
            // no B-frames: an MP4's length is counted in decoding order, and with them comes out short when frames are
            // shown for unequal times
            .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "22"])
            .args(["-bf", "0"])
            .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(out)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running ffmpeg (sudo apt install ffmpeg)")?;
        let mut stdin = ffmpeg.stdin.take().unwrap();
        let broken = stdin.write_all(&header(w, h, fps)).err();
        Ok(Self {
            ffmpeg,
            stdin,
            fps,
            broken,
        })
    }

    /// Shows `bgra` from step `at` on, until the next frame. Returns whether ffmpeg still takes frames.
    pub fn frame(&mut self, at: u64, bgra: &[u8]) -> bool {
        if self.broken.is_none() {
            let ms = (at * 1000 + u64::from(self.fps) / 2) / u64::from(self.fps);
            self.broken = self
                .stdin
                .write_all(&block(ms, bgra.len()))
                .and_then(|()| self.stdin.write_all(bgra))
                .err();
        }
        self.broken.is_none()
    }

    /// Ends the video with the last frame given.
    pub fn finish(self) -> Result<()> {
        drop(self.stdin);
        let o = self.ffmpeg.wait_with_output()?;
        if !o.status.success() {
            bail!("ffmpeg: {}", String::from_utf8_lossy(&o.stderr).trim());
        }
        match self.broken {
            Some(e) => Err(e).context("writing frames to ffmpeg"),
            None => Ok(()),
        }
    }
}

/// The ffmpeg filter that turns the panel's frames upright.
fn upright(orientation: &str) -> Option<&'static str> {
    match orientation {
        "landscapeLeft" => Some("transpose=2"),
        "landscapeRight" => Some("transpose=1"),
        "portraitUpsideDown" => Some("hflip,vflip"),
        _ => None,
    }
}

const EBML: u32 = 0x1a45_dfa3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_a966;
const TIMESTAMP_SCALE: u32 = 0x2a_d7b1;
const TRACKS: u32 = 0x1654_ae6b;
const TRACK_ENTRY: u32 = 0xae;
const TRACK_NUMBER: u32 = 0xd7;
const TRACK_UID: u32 = 0x73c5;
const TRACK_TYPE: u32 = 0x83;
const DEFAULT_DURATION: u32 = 0x23_e383;
const CODEC_ID: u32 = 0x86;
const VIDEO: u32 = 0xe0;
const PIXEL_WIDTH: u32 = 0xb0;
const PIXEL_HEIGHT: u32 = 0xba;
const COLOUR_SPACE: u32 = 0x2e_b524;
const CLUSTER: u32 = 0x1f43_b675;
const TIMESTAMP: u32 = 0xe7;
const SIMPLE_BLOCK: u32 = 0xa3;

/// An element's start: its ID, and the size of what follows in eight bytes.
fn open(id: u32, size: usize) -> Vec<u8> {
    let id = &id.to_be_bytes()[id.leading_zeros() as usize / 8..];
    [id, &(size as u64 | 1 << 56).to_be_bytes()].concat()
}

fn element(id: u32, body: &[u8]) -> Vec<u8> {
    [open(id, body.len()), body.to_vec()].concat()
}

fn number(id: u32, n: u64) -> Vec<u8> {
    element(id, &n.to_be_bytes())
}

/// The stream up to its first frame: one track of raw BGRA video, with times in milliseconds.
fn header(w: usize, h: usize, fps: u32) -> Vec<u8> {
    let video = [
        number(PIXEL_WIDTH, w as u64),
        number(PIXEL_HEIGHT, h as u64),
        element(COLOUR_SPACE, b"BGRA"),
    ];
    let track = [
        number(TRACK_NUMBER, 1),
        number(TRACK_UID, 1),
        number(TRACK_TYPE, 1), // video
        number(DEFAULT_DURATION, 1_000_000_000 / u64::from(fps)),
        element(CODEC_ID, b"V_UNCOMPRESSED"),
        element(VIDEO, &video.concat()),
    ];
    [
        element(EBML, &element(DOC_TYPE, b"matroska")),
        open(SEGMENT, (1 << 56) - 1), // all ones: as long as the stream
        element(INFO, &number(TIMESTAMP_SCALE, 1_000_000)),
        element(TRACKS, &element(TRACK_ENTRY, &track.concat())),
    ]
    .concat()
}

/// What goes before the `len` bytes of a frame at `ms`: a cluster of its own, up to the pixels of its one block.
fn block(ms: u64, len: usize) -> Vec<u8> {
    let time = number(TIMESTAMP, ms);
    // track 1, no time after the cluster's, a keyframe
    let frame = [open(SIMPLE_BLOCK, 4 + len), vec![0x81, 0, 0, 0x80]].concat();
    [open(CLUSTER, time.len() + frame.len() + len), time, frame].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The elements in `b`, as (ID, content).
    fn elements(mut b: &[u8]) -> Vec<(u32, &[u8])> {
        let mut out = Vec::new();
        while !b.is_empty() {
            let n = b[0].leading_zeros() as usize + 1;
            let id = b[..n].iter().fold(0, |v, &x| v << 8 | u32::from(x));
            assert_eq!(b[n], 1, "a size in eight bytes");
            let len = b[n + 1..n + 8]
                .iter()
                .fold(0, |v, &x| v << 8 | usize::from(x));
            let body = &b[n + 8..];
            // the segment goes on until the stream ends
            let len = if id == SEGMENT { 0 } else { len };
            out.push((id, &body[..len]));
            b = &body[len..];
        }
        out
    }

    #[test]
    fn sizes_nest() {
        let mut stream = header(4, 2, 30);
        stream.extend(block(1234, 32));
        stream.extend([7; 32]);
        let top = elements(&stream);
        let ids: Vec<u32> = top.iter().map(|e| e.0).collect();
        assert_eq!(
            ids,
            [
                0x1a45_dfa3,
                0x1853_8067,
                0x1549_a966,
                0x1654_ae6b,
                0x1f43_b675
            ]
        );
        let track = elements(elements(top[3].1)[0].1);
        assert_eq!(track[3].1, 33_333_333u64.to_be_bytes());
        assert_eq!(elements(track[5].1)[2].1, b"BGRA");
        let cluster = elements(top[4].1);
        assert_eq!(cluster[0].1, 1234u64.to_be_bytes());
        assert_eq!(cluster[1].1.len(), 4 + 32);
    }

    #[test]
    fn frames_keep_their_times() {
        let probe = Command::new("ffprobe").arg("-version").output();
        if probe.is_err() {
            eprintln!("no ffmpeg here: not checked");
            return;
        }
        let out = std::env::temp_dir().join(format!("agent-sim-mp4-{}.mp4", std::process::id()));
        let (w, h) = (64, 48);
        let mut mp4 = Mp4::start(&out, w, h, 10, "landscapeLeft").unwrap();
        for (at, colour) in [(0, 0), (3, 80), (4, 160), (19, 160)] {
            assert!(mp4.frame(at, &vec![colour; w * h * 4]));
        }
        mp4.finish().unwrap();
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-of", "csv=p=0"])
            .args([
                "-show_entries",
                "stream=width,height:format=duration:packet=pts_time",
            ])
            .arg(&out)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&out);
        let said = String::from_utf8_lossy(&probe.stdout);
        let mut lines: Vec<&str> = said.lines().map(|l| l.trim_end_matches(',')).collect();
        lines.sort_unstable();
        assert_eq!(
            lines,
            [
                "0.000000", "0.300000", "0.400000", "1.900000", "2.000000", "48,64"
            ]
        );
    }

    #[test]
    fn turns_as_a_screenshot_does() {
        assert_eq!(upright("portrait"), None);
        assert_eq!(upright("unknown"), None);
        assert_eq!(upright("landscapeLeft"), Some("transpose=2"));
        assert_eq!(upright("landscapeRight"), Some("transpose=1"));
        assert_eq!(upright("portraitUpsideDown"), Some("hflip,vflip"));
    }
}
