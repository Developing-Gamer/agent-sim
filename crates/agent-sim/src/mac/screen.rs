//! The Mac's screen: QEMU's PPM screendumps as RGB and PNG, and the text on it read with Tesseract OCR, as lines with
//! references (`@e3`) that `agent-sim mac click` accepts.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::{Command, Stdio};

/// An RGB image, 3 bytes a pixel.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Decodes a binary PPM (P6, maxval 255), what QEMU's screendump writes.
pub fn decode_ppm(data: &[u8]) -> Result<Image> {
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        // skip whitespace and comments
        while i < data.len() && (data[i].is_ascii_whitespace() || data[i] == b'#') {
            if data[i] == b'#' {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
        let start = i;
        while i < data.len() && !data[i].is_ascii_whitespace() {
            i += 1;
        }
        if start == i {
            bail!("truncated PPM header");
        }
        fields.push(std::str::from_utf8(&data[start..i])?.to_string());
    }
    i += 1; // the single whitespace before the pixels
    if fields[0] != "P6" || fields[3] != "255" {
        bail!("not a P6 PPM with maxval 255 ({} {})", fields[0], fields[3]);
    }
    let width: u32 = fields[1].parse()?;
    let height: u32 = fields[2].parse()?;
    let need = width as usize * height as usize * 3;
    let rgb = data
        .get(i..i + need)
        .context("PPM is shorter than its size says")?
        .to_vec();
    Ok(Image { width, height, rgb })
}

pub fn encode_png(img: &Image) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.width, img.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header()?.write_image_data(&img.rgb)?;
    }
    Ok(out)
}

/// A line of text on screen, in screen pixels.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextLine {
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
    /// x, y, width, height
    pub frame: [u32; 4],
    /// Tesseract's mean word confidence, 0-100
    pub conf: f32,
}

impl TextLine {
    pub fn center(&self) -> (f64, f64) {
        (
            self.frame[0] as f64 + self.frame[2] as f64 / 2.0,
            self.frame[1] as f64 + self.frame[3] as f64 / 2.0,
        )
    }
}

/// How much the image is enlarged before OCR: macOS draws 13-point text at 1x, smaller than Tesseract reads well.
const OCR_SCALE: u32 = 2;

/// Reads the text on `img` with `tesseract` (sparse text, page segmentation mode 11), grouped into lines. A second
/// pass reads a black-and-white copy (light pixels white, the rest black), which finds labels the first misses: dark
/// text on light buttons over a grey bar. Its lines that overlap none of the first pass's are added.
pub fn ocr(img: &Image) -> Result<Vec<TextLine>> {
    let mut lines = tesseract(img, None)?;
    let more = tesseract(img, Some(200))?;
    for l in more {
        if !lines.iter().any(|k| overlaps(&k.frame, &l.frame)) {
            lines.push(l);
        }
    }
    lines.sort_by_key(|l| (l.frame[1] / 8, l.frame[0]));
    for (i, l) in lines.iter_mut().enumerate() {
        l.reference = format!("e{}", i + 1);
    }
    Ok(lines)
}

fn overlaps(a: &[u32; 4], b: &[u32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// One tesseract pass over `img` enlarged and in grey, or thresholded at `threshold`.
fn tesseract(img: &Image, threshold: Option<u8>) -> Result<Vec<TextLine>> {
    let (w, h) = (img.width * OCR_SCALE, img.height * OCR_SCALE);
    let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
    pgm.reserve((w * h) as usize);
    for y in 0..h {
        let sy = (y / OCR_SCALE) as usize;
        for x in 0..w {
            let p = (sy * img.width as usize + (x / OCR_SCALE) as usize) * 3;
            let (r, g, b) = (
                img.rgb[p] as u32,
                img.rgb[p + 1] as u32,
                img.rgb[p + 2] as u32,
            );
            let v = ((r * 299 + g * 587 + b * 114) / 1000) as u8;
            pgm.push(match threshold {
                Some(t) => {
                    if v >= t {
                        255
                    } else {
                        0
                    }
                }
                None => v,
            });
        }
    }
    // through a pipe: a file would be the same one for every command that reads this Mac's screen
    let mut child = Command::new("tesseract")
        .args(["-", "-", "--psm", "11", "tsv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running tesseract (sudo apt-get install tesseract-ocr)")?;
    // it reads all of its input before it writes; if it quits early, its own message says why
    let sent = child.stdin.take().map(|mut i| i.write_all(&pgm));
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "tesseract failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    sent.transpose().context("giving tesseract the screen")?;
    Ok(parse_tsv(&String::from_utf8_lossy(&out.stdout), OCR_SCALE))
}

/// Groups Tesseract's TSV words into lines (its block, paragraph and line numbers), scaled back by `scale`. Words
/// far apart on one line (more than a few characters' gap) become separate lines: two buttons side by side.
pub fn parse_tsv(tsv: &str, scale: u32) -> Vec<TextLine> {
    struct Word {
        key: (u32, u32, u32),
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        conf: f32,
        text: String,
    }
    let mut words = Vec::new();
    for line in tsv.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 12 || f[0] != "5" {
            continue;
        }
        let n = |i: usize| f[i].parse::<u32>().unwrap_or(0);
        let text = f[11].trim();
        let conf = f[10].parse::<f32>().unwrap_or(-1.0);
        if text.is_empty() || conf < 0.0 {
            continue;
        }
        words.push(Word {
            key: (n(2), n(3), n(4)),
            x: n(6),
            y: n(7),
            w: n(8),
            h: n(9),
            conf,
            text: text.to_string(),
        });
    }
    type Line<'a> = (Vec<&'a Word>, (u32, u32, u32));
    let mut lines: Vec<Line> = Vec::new();
    for w in &words {
        let joins = lines.last().is_some_and(|(ws, key)| {
            let prev = ws.last().expect("a line has a word");
            let gap = w.x as i64 - (prev.x + prev.w) as i64;
            *key == w.key && gap < (prev.h.max(w.h) as i64 * 2)
        });
        if joins {
            lines.last_mut().expect("checked").0.push(w);
        } else {
            lines.push((vec![w], w.key));
        }
    }
    lines
        .into_iter()
        .filter_map(|(ws, _)| {
            let text = ws
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            // single characters of noise (icons read as letters)
            if text.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
                return None;
            }
            let x0 = ws.iter().map(|w| w.x).min()?;
            let y0 = ws.iter().map(|w| w.y).min()?;
            let x1 = ws.iter().map(|w| w.x + w.w).max()?;
            let y1 = ws.iter().map(|w| w.y + w.h).max()?;
            let conf = ws.iter().map(|w| w.conf).sum::<f32>() / ws.len() as f32;
            Some(TextLine {
                reference: String::new(),
                text,
                frame: [x0 / scale, y0 / scale, (x1 - x0) / scale, (y1 - y0) / scale],
                conf,
            })
        })
        .enumerate()
        .map(|(i, mut l)| {
            l.reference = format!("e{}", i + 1);
            l
        })
        .collect()
}

/// Normalises text for matching: lowercase letters and digits, everything else one space.
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.trim().to_string()
}

/// The line that best matches `text`: an exact (normalised) match first, then the shortest line containing it.
pub fn find<'a>(lines: &'a [TextLine], text: &str) -> Option<&'a TextLine> {
    let want = norm(text);
    if want.is_empty() {
        return None;
    }
    lines.iter().find(|l| norm(&l.text) == want).or_else(|| {
        lines
            .iter()
            .filter(|l| {
                let n = norm(&l.text);
                n.split(' ')
                    .collect::<Vec<_>>()
                    .windows(want.split(' ').count())
                    .any(|w| w.join(" ") == want)
            })
            .min_by_key(|l| l.text.len())
    })
}

/// Whether any line contains one of `needles` (normalised).
pub fn contains_any(lines: &[TextLine], needles: &[&str]) -> bool {
    let all = lines
        .iter()
        .map(|l| norm(&l.text))
        .collect::<Vec<_>>()
        .join(" | ");
    needles.iter().any(|n| all.contains(&norm(n)))
}

/// The lines as `agent-sim mac snapshot` prints them: `@e3 "Disk Utility" (x,y)` with the line's center.
pub fn format(lines: &[TextLine]) -> String {
    let mut s = String::new();
    for l in lines {
        let (x, y) = l.center();
        s.push_str(&format!(
            "@{} \"{}\" ({:.0},{:.0})\n",
            l.reference, l.text, x, y
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppm_round_trip() {
        let mut data = b"P6\n# qemu\n2 1\n255\n".to_vec();
        data.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let img = decode_ppm(&data).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.rgb, [1, 2, 3, 4, 5, 6]);
        assert!(encode_png(&img).unwrap().starts_with(b"\x89PNG"));
        assert!(decode_ppm(b"P6\n2 2\n255\n\0").is_err());
    }

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
5\t1\t1\t1\t1\t1\t100\t40\t60\t20\t95\tDisk
5\t1\t1\t1\t1\t2\t170\t40\t100\t20\t91\tUtility
5\t1\t1\t1\t1\t3\t900\t40\t80\t20\t90\tContinue
5\t1\t2\t1\t1\t1\t10\t10\t10\t10\t30\tx
5\t1\t3\t1\t1\t1\t10\t300\t120\t22\t-1\t
";

    #[test]
    fn words_group_into_lines_and_split_on_gaps() {
        let l = parse_tsv(TSV, 2);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].text, "Disk Utility");
        assert_eq!(l[0].frame, [50, 20, 85, 10]);
        assert_eq!(l[0].reference, "e1");
        assert_eq!(l[1].text, "Continue");
        assert_eq!(find(&l, "continue").unwrap().reference, "e2");
        assert_eq!(find(&l, "utility").unwrap().reference, "e1");
        assert!(find(&l, "util").is_none());
        assert!(contains_any(&l, &["disk utility"]));
        assert!(format(&l).contains("@e1 \"Disk Utility\" (92,25)"));
    }
}
