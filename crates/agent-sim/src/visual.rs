//! Screenshots compared with a baseline (`agent-sim screenshot --compare BASELINE.png`): a pixel differs when one of
//! its channels differs by more than a threshold, and the screen matches when the differing share is within a
//! tolerance. Masked rectangles (a clock, an animation) are not compared.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// An 8-bit RGB image.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

impl Image {
    pub fn decode(png_bytes: &[u8]) -> Result<Self> {
        let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = dec.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size().context("PNG too large")?];
        let info = reader.next_frame(&mut buf)?;
        let (w, h) = (info.width as usize, info.height as usize);
        let px = &buf[..info.buffer_size()];
        let rgb = match info.color_type {
            png::ColorType::Rgb => px.to_vec(),
            png::ColorType::Rgba => px
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect(),
            png::ColorType::Grayscale => px.iter().flat_map(|&g| [g, g, g]).collect(),
            png::ColorType::GrayscaleAlpha => px
                .chunks_exact(2)
                .flat_map(|p| [p[0], p[0], p[0]])
                .collect(),
            png::ColorType::Indexed => bail!("indexed PNG left unexpanded"),
        };
        Ok(Self {
            width: w,
            height: h,
            rgb,
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::decode(&std::fs::read(path).with_context(|| format!("reading {}", path.display()))?)
            .with_context(|| format!("decoding {}", path.display()))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, self.width as u32, self.height as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header()?.write_image_data(&self.rgb)?;
        Ok(out)
    }
}

/// A rectangle in image pixels: x,y,w,h.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    pub fn parse(s: &str) -> Result<Self> {
        let n: Vec<usize> = s
            .split(',')
            .map(|p| p.trim().parse::<usize>())
            .collect::<Result<_, _>>()
            .with_context(|| format!("--mask {s}: four whole numbers, X,Y,W,H in pixels"))?;
        let [x, y, w, h] = n[..] else {
            bail!("--mask {s}: X,Y,W,H in pixels");
        };
        Ok(Self { x, y, w, h })
    }

    fn holds(&self, x: usize, y: usize) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Debug)]
pub struct Diff {
    pub differing: usize,
    /// pixels compared (masked ones left out)
    pub compared: usize,
    /// the baseline in gray, differing pixels red, masked ones blue
    pub image: Image,
}

impl Diff {
    pub fn percent(&self) -> f64 {
        if self.compared == 0 {
            0.0
        } else {
            self.differing as f64 * 100.0 / self.compared as f64
        }
    }
}

/// Compares two images of the same size. `threshold` is the largest channel difference (0-255) still counted as the
/// same pixel: rendering on the CPU is deterministic, but text antialiasing can move a step between runs.
pub fn compare(actual: &Image, baseline: &Image, threshold: u8, masks: &[Rect]) -> Result<Diff> {
    if (actual.width, actual.height) != (baseline.width, baseline.height) {
        bail!(
            "the screenshot is {}x{} and the baseline {}x{}",
            actual.width,
            actual.height,
            baseline.width,
            baseline.height
        );
    }
    let (w, h) = (actual.width, actual.height);
    let mut out = Vec::with_capacity(w * h * 3);
    let (mut differing, mut compared) = (0, 0);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 3;
            let (a, b) = (&actual.rgb[i..i + 3], &baseline.rgb[i..i + 3]);
            if masks.iter().any(|m| m.holds(x, y)) {
                out.extend_from_slice(&[60, 90, 200]);
                continue;
            }
            compared += 1;
            if a.iter().zip(b).any(|(p, q)| p.abs_diff(*q) > threshold) {
                differing += 1;
                out.extend_from_slice(&[255, 0, 0]);
            } else {
                // the baseline, gray and faded, so the red stands out
                let g = ((b[0] as u32 * 3 + b[1] as u32 * 6 + b[2] as u32) / 10) as u8;
                let g = 128 + g / 2;
                out.extend_from_slice(&[g, g, g]);
            }
        }
    }
    Ok(Diff {
        differing,
        compared,
        image: Image {
            width: w,
            height: h,
            rgb: out,
        },
    })
}

/// `screenshot --compare`'s settings.
pub struct Check {
    pub baseline: PathBuf,
    /// percent of the compared pixels that may differ
    pub tolerance: f64,
    pub threshold: u8,
    pub diff: Option<PathBuf>,
    pub masks: Vec<Rect>,
    /// write the screenshot as the baseline when there is none
    pub update: bool,
}

/// Compares a screenshot (PNG bytes) with the baseline: whether it matches, and a line that says how far apart they
/// are.
pub fn check(actual_png: &[u8], c: &Check) -> Result<(bool, String)> {
    if !c.baseline.exists() {
        if !c.update {
            bail!(
                "no baseline at {} (--update writes this screenshot there)",
                c.baseline.display()
            );
        }
        std::fs::write(&c.baseline, actual_png)
            .with_context(|| format!("writing {}", c.baseline.display()))?;
        return Ok((true, format!("baseline written: {}", c.baseline.display())));
    }
    let actual = Image::decode(actual_png).context("decoding the screenshot")?;
    let baseline = Image::load(&c.baseline)?;
    let d = match compare(&actual, &baseline, c.threshold, &c.masks) {
        Ok(d) => d,
        Err(e) => return Ok((false, format!("mismatch: {e:#}"))),
    };
    if let Some(p) = &c.diff {
        std::fs::write(p, d.image.encode()?).with_context(|| format!("writing {}", p.display()))?;
    }
    let ok = d.percent() <= c.tolerance;
    Ok((
        ok,
        format!(
            "{}: {:.3}% of pixels differ ({} of {}; tolerance {}%, threshold {}){}",
            if ok { "match" } else { "mismatch" },
            d.percent(),
            d.differing,
            d.compared,
            c.tolerance,
            c.threshold,
            c.diff
                .as_ref()
                .map(|p| format!("; diff in {}", p.display()))
                .unwrap_or_default()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_writes_a_missing_baseline_and_then_compares() {
        let dir = std::env::temp_dir().join(format!("agent-sim-visual-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.png");
        let _ = std::fs::remove_file(&base);
        let img = solid(10, 10, [50, 60, 70]);
        let png = img.encode().unwrap();
        let mut c = Check {
            baseline: base.clone(),
            tolerance: 1.0,
            threshold: 0,
            diff: Some(dir.join("diff.png")),
            masks: vec![],
            update: false,
        };
        assert!(check(&png, &c).is_err());
        c.update = true;
        assert!(check(&png, &c).unwrap().0);
        assert!(base.exists());
        let (ok, msg) = check(&png, &c).unwrap();
        assert!(ok, "{msg}");
        let mut changed = img.clone();
        for b in &mut changed.rgb[..6] {
            *b = 0;
        }
        // 2 of 100 pixels: over 1%
        let (ok, msg) = check(&changed.encode().unwrap(), &c).unwrap();
        assert!(!ok);
        assert!(
            msg.starts_with("mismatch: 2.000% of pixels differ (2 of 100"),
            "{msg}"
        );
        assert!(Image::load(&dir.join("diff.png")).is_ok());
        let (ok, msg) = check(&solid(5, 5, [0; 3]).encode().unwrap(), &c).unwrap();
        assert!(!ok && msg.contains("5x5"));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn solid(w: usize, h: usize, c: [u8; 3]) -> Image {
        Image {
            width: w,
            height: h,
            rgb: (0..w * h).flat_map(|_| c).collect(),
        }
    }

    #[test]
    fn identical_images_match() {
        let a = solid(4, 4, [10, 20, 30]);
        let d = compare(&a, &a, 0, &[]).unwrap();
        assert_eq!((d.differing, d.compared), (0, 16));
        assert_eq!(d.percent(), 0.0);
    }

    #[test]
    fn counts_pixels_past_the_threshold_and_skips_masks() {
        let base = solid(10, 10, [100, 100, 100]);
        let mut a = base.clone();
        // a 2x2 change of 50, and a 1-step change everywhere else on one row
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            a.rgb[(y * 10 + x) * 3] = 150;
        }
        for x in 2..10 {
            a.rgb[(5 * 10 + x) * 3 + 1] = 101;
        }
        let d = compare(&a, &base, 2, &[]).unwrap();
        assert_eq!(d.differing, 4);
        assert!((d.percent() - 4.0).abs() < 1e-9);
        assert_eq!(&d.image.rgb[0..3], &[255, 0, 0]);
        let d = compare(&a, &base, 0, &[]).unwrap();
        assert_eq!(d.differing, 12);
        let m = Rect::parse("0,0,2,2").unwrap();
        let d = compare(&a, &base, 2, &[m]).unwrap();
        assert_eq!((d.differing, d.compared), (0, 96));
    }

    #[test]
    fn different_sizes_do_not_compare() {
        let e = compare(&solid(2, 2, [0; 3]), &solid(2, 3, [0; 3]), 0, &[]).unwrap_err();
        assert!(e.to_string().contains("2x2"));
    }

    #[test]
    fn png_round_trip_and_rgba_input() {
        let a = solid(3, 2, [1, 2, 3]);
        assert_eq!(Image::decode(&a.encode().unwrap()).unwrap(), a);
        let mut rgba = Vec::new();
        let mut enc = png::Encoder::new(&mut rgba, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .unwrap()
            .write_image_data(&[9, 8, 7, 255])
            .unwrap();
        assert_eq!(Image::decode(&rgba).unwrap().rgb, vec![9, 8, 7]);
    }

    #[test]
    fn masks_parse() {
        assert_eq!(
            Rect::parse("0, 0, 804,108").unwrap(),
            Rect {
                x: 0,
                y: 0,
                w: 804,
                h: 108
            }
        );
        assert!(Rect::parse("1,2,3").is_err());
        assert!(Rect::parse("a,b,c,d").is_err());
    }
}
