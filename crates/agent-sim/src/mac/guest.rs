//! Inside the Mac, over SSH: waiting for it, running commands, provisioning macOS for agents, and Xcode.

use super::vm::{self, Config};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The SSH key every Mac authorises: made once, kept in the Mac home.
pub fn key() -> Result<PathBuf> {
    let k = vm::home()?.join("id_ed25519");
    if !k.exists() {
        std::fs::create_dir_all(vm::home()?)?;
        let st = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "agent-sim-mac", "-f"])
            .arg(&k)
            .status()
            .context("running ssh-keygen")?;
        if !st.success() {
            bail!("ssh-keygen failed");
        }
    }
    Ok(k)
}

pub fn public_key() -> Result<String> {
    let k = key()?;
    Ok(std::fs::read_to_string(k.with_extension("pub"))?
        .trim()
        .to_string())
}

fn base(cfg: &Config) -> Result<Command> {
    let mut c = Command::new("ssh");
    c.arg("-i")
        .arg(key()?)
        .args([
            "-p",
            &cfg.ssh_port.to_string(),
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "LogLevel=ERROR",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "BatchMode=yes",
        ])
        .arg(format!("{}@127.0.0.1", cfg.user));
    Ok(c)
}

/// `script` as the command line bash runs on the Mac: under `pipefail`, so a pipeline fails when any of its commands
/// does (`xcodebuild ... | tail` fails with xcodebuild), not only when its last one does.
pub fn remote_command(script: &str) -> String {
    format!(
        "bash -c {}",
        shell_quote(&format!("set -o pipefail; {script}"))
    )
}

/// Runs `script` with bash on the Mac (`remote_command`), `input` on its stdin.
pub fn run(cfg: &Config, script: &str, input: &[u8]) -> Result<Output> {
    let mut c = base(cfg)?;
    c.arg(remote_command(script))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().context("running ssh")?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(input);
    }
    Ok(child.wait_with_output()?)
}

/// Like run, failing with the script's stderr.
pub fn run_ok(cfg: &Config, script: &str, input: &[u8]) -> Result<String> {
    let out = run(cfg, script, input)?;
    if !out.status.success() {
        bail!(
            "on the Mac: {}",
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .chain(String::from_utf8_lossy(&out.stdout).lines())
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("failed")
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `agent-sim mac ssh`: a terminal, or a command, with the user's own stdio.
pub fn ssh_interactive(cfg: &Config, command: &[String]) -> Result<i32> {
    let mut c = base(cfg)?;
    c.arg("-o").arg("BatchMode=no");
    if command.is_empty() {
        c.arg("-t");
    } else {
        c.arg(command.join(" "));
    }
    Ok(c.status()?.code().unwrap_or(255))
}

/// Whether SSH answers within 20 seconds (a guest booting can accept the connection and send no banner).
pub fn probe(cfg: &Config) -> bool {
    let Ok(mut c) = base(cfg) else { return false };
    let Ok(mut child) = c
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        if let Ok(Some(st)) = child.try_wait() {
            return st.success();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// Waits until `true` runs over SSH.
pub fn wait_ssh(cfg: &Config, timeout: Duration) -> Result<()> {
    let t = Instant::now();
    loop {
        if probe(cfg) {
            return Ok(());
        }
        if t.elapsed() > timeout {
            bail!(
                "SSH on 127.0.0.1:{} did not answer in {}s (`agent-sim mac screenshot` shows the screen)",
                cfg.ssh_port,
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// macOS's /etc/kcpassword for automatic login: the password XORed with the key loginwindow uses, padded to a multiple
/// of 12 bytes.
pub fn kcpassword(password: &str) -> Vec<u8> {
    const KEY: [u8; 11] = [
        0x7d, 0x89, 0x52, 0x23, 0xd2, 0xbc, 0xdd, 0xea, 0xa3, 0xb9, 0x1f,
    ];
    let mut b = password.as_bytes().to_vec();
    b.push(0);
    while !b.len().is_multiple_of(12) {
        b.push(0);
    }
    b.iter()
        .enumerate()
        .map(|(i, c)| c ^ KEY[i % KEY.len()])
        .collect()
}

/// The provisioning script; idempotent, run as root.
const PROVISION: &str = include_str!("provision.sh");

/// Provisions macOS for agents. With the user's password once (sudo), then passwordless sudo for the rest.
pub fn provision(cfg: &Config) -> Result<()> {
    let pw_file = vm::mac_dir(&cfg.name)?.join("password");
    let golden_pw = match &cfg.golden {
        Some(g) => PathBuf::from(g),
        None => super::golden::current()?,
    }
    .join("password");
    let pw = std::fs::read_to_string(&pw_file)
        .or_else(|_| std::fs::read_to_string(&golden_pw))
        .unwrap_or_default();
    let pw = pw.trim_end_matches('\n');
    // passwordless sudo first (needs the password once, on stdin)
    let has = run(cfg, "sudo -n true", b"")?.status.success();
    if !has {
        if pw.is_empty() {
            bail!(
                "sudo asks for a password and none is saved for {}",
                cfg.name
            );
        }
        let script = format!(
            "sudo -S -p '' sh -c 'echo \"{u} ALL=(ALL) NOPASSWD: ALL\" > /etc/sudoers.d/agent-sim && chmod 440 /etc/sudoers.d/agent-sim && visudo -cf /etc/sudoers.d/agent-sim >/dev/null'",
            u = cfg.user
        );
        run_ok(cfg, &script, format!("{pw}\n").as_bytes())?;
    }
    let mut env = format!("AGENT_SIM_USER={} ", shell_quote(&cfg.user));
    if !pw.is_empty() {
        use std::fmt::Write as _;
        let kc: String = kcpassword(pw).iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        env.push_str(&format!(
            "AGENT_SIM_KCPASSWORD={kc} AGENT_SIM_PASSWORD={} ",
            shell_quote(pw)
        ));
    }
    let out = run_ok(
        cfg,
        &format!("sudo -n env {env} bash -s"),
        PROVISION.as_bytes(),
    )?;
    for l in out.lines().filter(|l| l.starts_with("provision:")) {
        println!("{l}");
    }
    Ok(())
}

/// Copies a file to the Mac with scp.
pub fn copy_to(cfg: &Config, from: &Path, to: &str) -> Result<()> {
    let st = Command::new("scp")
        .arg("-i")
        .arg(key()?)
        .args([
            "-P",
            &cfg.ssh_port.to_string(),
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "LogLevel=ERROR",
            "-o",
            "BatchMode=yes",
        ])
        .arg(from)
        .arg(format!("{}@127.0.0.1:{to}", cfg.user))
        .status()?;
    if !st.success() {
        bail!("copying {} to the Mac failed", from.display());
    }
    Ok(())
}

const XCODE: &str = include_str!("xcode.sh");

/// Installs Xcode from a .xip: copies it in, expands it, moves it to /Applications, accepts the license, runs the
/// first launch, and downloads the iOS Simulator runtime (from Apple, through xcodebuild).
pub fn xcode(cfg: &Config, xip: &Path) -> Result<()> {
    if xip.extension().and_then(|e| e.to_str()) != Some("xip") {
        bail!(
            "{} is not a .xip (download Xcode's from developer.apple.com/download/all)",
            xip.display()
        );
    }
    if !xip.is_file() {
        bail!("{} does not exist", xip.display());
    }
    wait_ssh(cfg, Duration::from_secs(30))?;
    let name = xip
        .file_name()
        .context("a .xip file")?
        .to_string_lossy()
        .to_string();
    run_ok(cfg, "mkdir -p ~/agent-sim/downloads", b"")?;
    println!("copying {name} to the Mac");
    copy_to(cfg, xip, &format!("agent-sim/downloads/{name}"))?;
    let mut c = base(cfg)?;
    c.arg(format!(
        "sudo -n env XIP=\"$HOME/agent-sim/downloads/{}\" bash -s",
        name.replace('"', "")
    ))
    .stdin(Stdio::piped());
    let mut child = c.spawn()?;
    child
        .stdin
        .take()
        .context("ssh's stdin")?
        .write_all(XCODE.as_bytes())?;
    if !child.wait()?.success() {
        bail!("installing Xcode failed (its output is above)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kcpassword_pads_and_xors() {
        let k = kcpassword("a");
        assert_eq!(k.len(), 12);
        assert_eq!(k[0], b'a' ^ 0x7d);
        assert_eq!(k[1], 0x89);
        assert_eq!(kcpassword("abcdefghijk").len(), 12);
        assert_eq!(kcpassword("abcdefghijkl").len(), 24);
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    /// The command line keeps a failing first command's status through a pipe (bash runs it here as on the Mac).
    #[test]
    fn remote_pipelines_fail_with_their_first_command() {
        let cmd = remote_command("false | tail -1");
        assert!(cmd.starts_with("bash -c 'set -o pipefail; "));
        let run = |c: &str| {
            Command::new("sh")
                .arg("-c")
                .arg(c)
                .status()
                .map(|s| s.success())
        };
        if let Ok(ok) = run(&cmd) {
            assert!(!ok, "false | tail must fail under pipefail");
            assert_eq!(run(&remote_command("true | tail -1")).ok(), Some(true));
        }
    }
}
