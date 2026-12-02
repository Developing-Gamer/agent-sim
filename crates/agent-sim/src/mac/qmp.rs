//! A QMP client for a Mac's QEMU: screendumps, an absolute pointer and a keyboard, savevm/loadvm, and power.
//!
//! QMP is JSON lines over the VM's Unix socket (`qmp.sock` in the Mac's directory). Each connection starts with
//! QEMU's greeting and `qmp_capabilities`; events that arrive between replies are skipped.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub struct Qmp {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    pub fn connect(socket: &Path) -> Result<Self> {
        let s = UnixStream::connect(socket).with_context(|| {
            format!("connecting to QMP at {} (is the Mac up?)", socket.display())
        })?;
        // savevm of a large guest and screendumps waiting on the GPU can take a while
        s.set_read_timeout(Some(Duration::from_secs(600)))?;
        let writer = s.try_clone()?;
        let mut q = Self {
            reader: BufReader::new(s),
            writer,
        };
        let greeting = q.read()?;
        if greeting.get("QMP").is_none() {
            bail!("{} is not a QMP socket", socket.display());
        }
        q.execute("qmp_capabilities", None)?;
        Ok(q)
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("QEMU closed the QMP connection");
        }
        serde_json::from_str(&line).with_context(|| format!("QMP sent {line:?}"))
    }

    /// Runs a command and returns its `return` value; QMP's `error` becomes an Err.
    pub fn execute(&mut self, cmd: &str, args: Option<Value>) -> Result<Value> {
        let mut msg = json!({ "execute": cmd });
        if let Some(a) = args {
            msg["arguments"] = a;
        }
        let mut line = serde_json::to_vec(&msg)?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        loop {
            let v = self.read()?;
            if let Some(r) = v.get("return") {
                return Ok(r.clone());
            }
            if let Some(e) = v.get("error") {
                bail!(
                    "QMP {cmd}: {}",
                    e.get("desc").and_then(Value::as_str).unwrap_or("failed")
                );
            }
            // an event: keep reading
        }
    }

    /// Runs a human monitor command (savevm and loadvm exist there in every QEMU).
    pub fn hmp(&mut self, line: &str) -> Result<String> {
        let r = self.execute(
            "human-monitor-command",
            Some(json!({ "command-line": line })),
        )?;
        Ok(r.as_str().unwrap_or_default().to_string())
    }

    /// The guest's screen as a PPM file at `path` (QEMU writes it).
    pub fn screendump(&mut self, path: &Path) -> Result<()> {
        self.execute(
            "screendump",
            Some(json!({ "filename": path.to_string_lossy() })),
        )?;
        Ok(())
    }

    /// Moves the pointer to (x, y) in screen pixels of a `w` x `h` screen.
    pub fn move_to(&mut self, x: f64, y: f64, w: u32, h: u32) -> Result<()> {
        let (ax, ay) = abs(x, y, w, h);
        self.execute(
            "input-send-event",
            Some(json!({ "events": [
                { "type": "abs", "data": { "axis": "x", "value": ax } },
                { "type": "abs", "data": { "axis": "y", "value": ay } },
            ]})),
        )?;
        Ok(())
    }

    pub fn button(&mut self, button: &str, down: bool) -> Result<()> {
        self.execute(
            "input-send-event",
            Some(json!({ "events": [
                { "type": "btn", "data": { "down": down, "button": button } },
            ]})),
        )?;
        Ok(())
    }

    /// A left (or right) click at (x, y): move, settle, press, release.
    pub fn click(
        &mut self,
        x: f64,
        y: f64,
        w: u32,
        h: u32,
        button: &str,
        count: u32,
    ) -> Result<()> {
        self.move_to(x, y, w, h)?;
        std::thread::sleep(Duration::from_millis(60));
        for _ in 0..count.max(1) {
            self.button(button, true)?;
            std::thread::sleep(Duration::from_millis(50));
            self.button(button, false)?;
            std::thread::sleep(Duration::from_millis(60));
        }
        Ok(())
    }

    /// Vertical wheel: positive scrolls down.
    pub fn wheel(&mut self, clicks: i32) -> Result<()> {
        let b = if clicks > 0 { "wheel-down" } else { "wheel-up" };
        for _ in 0..clicks.unsigned_abs() {
            self.button(b, true)?;
            self.button(b, false)?;
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    /// Presses a chord (modifiers then a key), holds it briefly and releases it in reverse order.
    pub fn chord(&mut self, qcodes: &[&str]) -> Result<()> {
        let ev = |code: &str, down: bool| json!({ "type": "key", "data": { "down": down, "key": { "type": "qcode", "data": code } } });
        let downs: Vec<Value> = qcodes.iter().map(|c| ev(c, true)).collect();
        let ups: Vec<Value> = qcodes.iter().rev().map(|c| ev(c, false)).collect();
        self.execute("input-send-event", Some(json!({ "events": downs })))?;
        std::thread::sleep(Duration::from_millis(40));
        self.execute("input-send-event", Some(json!({ "events": ups })))?;
        std::thread::sleep(Duration::from_millis(25));
        Ok(())
    }
}

/// QEMU's absolute axes run 0..=0x7fff over the screen.
fn abs(x: f64, y: f64, w: u32, h: u32) -> (i64, i64) {
    let f = |v: f64, n: u32| -> i64 {
        let n = n.max(2) as f64;
        ((v.clamp(0.0, n - 1.0) / (n - 1.0)) * 32767.0).round() as i64
    };
    (f(x, w), f(y, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_map_to_the_axis_ends() {
        assert_eq!(abs(0.0, 0.0, 1920, 1080), (0, 0));
        assert_eq!(abs(1919.0, 1079.0, 1920, 1080), (32767, 32767));
        assert_eq!(abs(5000.0, -3.0, 1920, 1080), (32767, 0));
        let (x, _) = abs(959.5, 0.0, 1920, 1080);
        assert!((x - 16384).abs() <= 1);
    }
}
