//! Apple's iOS simulator runtime, downloaded from Apple and unpacked: what `agent-sim setup` does once.
//!
//! Xcode asks Apple's asset server (gdmf.apple.com) for a runtime by its build and gets an address on Apple's CDN and
//! the key of the encrypted archive there; no account is involved, here or there. The files are read straight out of the
//! disk image in that archive while it downloads (remote.rs, aea.rs, image.rs, apfs.rs) and written to their place
//! (unpack.rs). Nothing else of Apple's touches the disk.
mod aea;
mod apfs;
mod image;
mod remote;
#[cfg(test)]
mod tests;
mod unpack;

use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const CATALOGUE: &str =
    "https://devimages-cdn.apple.com/downloads/xcode/simulators/index2.dvtdownloadableindex";
const ASSETS: &str = "https://gdmf.apple.com/v2/assets";
/// gdmf's certificate is issued by Apple's own root, which systems other than Apple's do not have
const ROOT_CA: &str = "https://www.apple.com/appleca/AppleIncRootCertificate.cer";
/// The audience Xcode asks with for simulator runtimes
const AUDIENCE: &str = "02d8e57e-dd1c-4090-aa50-b4ed2aef0062";

fn curl(args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("curl")
        .args(["-sSfL", "--retry", "3", "--max-time", "120"])
        .args(args)
        .output()
        .context("running curl")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}

fn decode64(s: &str) -> Result<Vec<u8>> {
    // Apple's answers use both alphabets, with and without padding
    let s: String = s
        .trim_end_matches('=')
        .chars()
        .map(|c| {
            if c == '+' {
                '-'
            } else if c == '/' {
                '_'
            } else {
                c
            }
        })
        .collect();
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s)?)
}

/// Where a runtime is and how to read it
struct Asset {
    version: String,
    url: String,
    key: Vec<u8>,
    size: u64,
}

/// The iOS version of a runtime build, from the catalogue Xcode reads
fn version_of(build: &str) -> Result<String> {
    let c = plist::Value::from_reader(std::io::Cursor::new(curl(&[CATALOGUE])?))
        .context("Apple's catalogue of runtimes")?;
    let all = c
        .as_dictionary()
        .and_then(|d| d.get("downloadables")?.as_array())
        .context("Apple's catalogue is empty")?;
    all.iter()
        .filter_map(|r| r.as_dictionary())
        .filter(|r| {
            r.get("platform").and_then(|p| p.as_string()) == Some("com.apple.platform.iphoneos")
        })
        .filter_map(|r| r.get("simulatorVersion")?.as_dictionary())
        .find(|v| v.get("buildUpdate").and_then(|b| b.as_string()) == Some(build))
        .and_then(|v| Some(v.get("version")?.as_string()?.to_owned()))
        .with_context(|| format!("Apple has no iOS simulator runtime with the build {build}"))
}

fn asset(build: &str) -> Result<Asset> {
    let version = version_of(build)?;
    let dir = std::env::temp_dir().join(format!("agent-sim-runtime-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let answer = (|| {
        let der = curl(&[ROOT_CA])?;
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for line in base64::engine::general_purpose::STANDARD
            .encode(der)
            .as_bytes()
            .chunks(64)
        {
            pem.push_str(std::str::from_utf8(line)?);
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        let ca = dir.join("apple.pem");
        std::fs::write(&ca, pem)?;
        let ask = serde_json::json!({
            "AssetAudience": AUDIENCE,
            "AssetType": "com.apple.MobileAsset.iOSSimulatorRuntime",
            "ClientVersion": 2,
            "CertIssuanceDay": "2023-12-10",
            "RequestedBuild": build, "Build": build, "BuildVersion": build,
            "SimulatorVersion": version, "ProductVersion": version,
        });
        let ca = ca
            .to_str()
            .context("a temporary directory that is not UTF-8")?;
        curl(&[
            "--cacert",
            ca,
            "-H",
            "Content-Type: application/json",
            "--data",
            &ask.to_string(),
            ASSETS,
        ])
    })();
    let _ = std::fs::remove_dir_all(&dir);
    // a signed token: header.answer.signature
    let answer = String::from_utf8(answer.context("asking Apple for the runtime")?)?;
    let answer = decode64(
        answer
            .trim()
            .split('.')
            .nth(1)
            .context("an odd answer from Apple")?,
    )?;
    let answer: serde_json::Value =
        serde_json::from_slice(&answer).context("an odd answer from Apple")?;
    let found = answer["Assets"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["Build"] == build));
    let a = found.with_context(|| {
        format!(
            "Apple does not offer the runtime {build}: {}",
            answer["Message"]
        )
    })?;
    let text = |k: &str| {
        a[k].as_str()
            .with_context(|| format!("no {k} in Apple's answer"))
    };
    Ok(Asset {
        version,
        url: format!("{}{}", text("__BaseURL")?, text("__RelativePath")?),
        key: decode64(text("ArchiveDecryptionKey")?)?,
        size: a["_DownloadSize"]
            .as_u64()
            .context("no _DownloadSize in Apple's answer")?,
    })
}

/// Downloads the runtime `build` and unpacks it into `runtimes`/ios-<version>-<build>-arm64, where x86Sim looks for
/// it. The RuntimeRoot link in there is made last: with it, the runtime is complete.
pub fn fetch(build: &str, runtimes: &Path) -> Result<PathBuf> {
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let start = Instant::now();
    let a = asset(build)?;
    let dir = runtimes.join(format!("ios-{}-{build}-arm64", a.version));
    let link = dir.join("RuntimeRoot");
    if link.exists() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)?;
    println!(
        "iOS {} ({build}): {:.1} GB from {}",
        a.version,
        a.size as f64 / 1e9,
        a.url
    );
    let out = dir.join("extracted");
    if out.exists() {
        std::fs::remove_dir_all(&out).context("removing what an earlier try left")?;
    }
    let archive = remote::Remote::new(&a.url, &a.key, a.size)?;
    archive.serve(|| {
        let image = image::Image::open(&archive, archive.size(), workers)?;
        let volume = apfs::Volume::read(&image, workers)?;
        unpack::unpack(&image, &volume, &out, workers)
    })?;
    let root = format!(
        "extracted/Library/Developer/CoreSimulator/Profiles/Runtimes/iOS {}.simruntime/Contents/Resources/RuntimeRoot",
        a.version
    );
    if !dir.join(&root).is_dir() {
        bail!("the runtime has no {root}");
    }
    std::os::unix::fs::symlink(&root, &link)?;
    println!("  unpacked after {} s", start.elapsed().as_secs());
    Ok(dir)
}
