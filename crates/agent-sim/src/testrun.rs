//! `agent-sim test` for CI: shards on pooled phones, retries, failure artifacts and one merged JUnit report (the
//! plan and merge are in shard.rs). Here are the phones: taken from the pool, watched while x86Sim tests on them,
//! replaced when they die, and given back.
//!
//! `AGENT_SIM_TEST_RUNNER`, when set, is run instead of `x86sim test` with the same arguments (and the phone's
//! directory in X86SIM_DEVICE): a stand-in that prints XCTest's lines and writes results.json, for trying the
//! sharding, phone replacement and artifacts on real phones without XCTest.

use crate::artifacts::{self, Collector};
use crate::cmd::{self, TestRun};
use crate::device::Device;
use crate::phone;
use crate::ring::KeepDrawing;
use crate::shard::{self, NoWatcher, RunExit, Runner, ShardBy, Watcher};
use crate::testenv;
use anyhow::{Context, Result, bail};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// What `agent-sim test` adds for CI.
#[derive(Debug, Clone, Default)]
pub struct Ci {
    pub shards: usize,
    pub shard_by: String,
    /// phones to use instead of the pool
    pub devices: Vec<String>,
    pub retry_failed: u32,
    pub artifacts: Option<PathBuf>,
    /// capture every test, not only failures
    pub artifacts_all: bool,
    pub bundle_id: Option<String>,
    /// a saved phone each shard's phone is restored from first
    pub snapshot: Option<String>,
    pub shard_timeout: Duration,
}

impl Ci {
    /// Whether anything beyond a plain `x86sim test` run was asked for.
    pub fn wanted(&self) -> bool {
        self.shards > 1
            || !self.devices.is_empty()
            || self.retry_failed > 0
            || self.artifacts.is_some()
            || self.snapshot.is_some()
    }
}

fn pool(args: &[&str]) -> Result<String> {
    let out = Command::new(phone::scripts()?.join("pool.sh"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("running pool.sh")?;
    if !out.status.success() {
        bail!(
            "pool.sh {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Runs tests with x86Sim's `x86sim test` (or AGENT_SIM_TEST_RUNNER) on phones by name.
struct X86Runner {
    /// `test ...` without --only-testing, --junit, --json or --out
    base: Vec<String>,
    timeout: Duration,
    snapshot: Option<String>,
    /// replacements come from the pool (the phones were taken from it)
    from_pool: bool,
    /// pool phones this run holds, given back at the end
    held: Mutex<Vec<String>>,
}

impl X86Runner {
    fn command(&self, dev: &Device, args: &[String]) -> Result<Command> {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        Ok(match std::env::var_os("AGENT_SIM_TEST_RUNNER") {
            Some(r) => {
                let mut c = Command::new(r);
                c.args(&a[1..]).env("X86SIM_DEVICE", &dev.dir);
                c
            }
            None => phone::x86sim_command(dev, &a)?,
        })
    }
}

/// Keeps the last lines of a stream (to say why a run ran nothing).
fn push_tail(tail: &Mutex<VecDeque<String>>, line: &str) {
    let mut t = tail.lock().unwrap();
    t.push_back(line.to_string());
    if t.len() > 15 {
        t.pop_front();
    }
}

impl Runner for X86Runner {
    fn run(
        &self,
        phone_name: &str,
        only: &[String],
        json: &Path,
        out: &Path,
        line: &mut dyn FnMut(&str),
    ) -> Result<RunExit> {
        let dev = Device::find(phone_name)?;
        if !phone::is_running(&dev) {
            return Ok(RunExit {
                code: 2,
                died: true,
                tail: format!("{phone_name} is not running"),
                ..Default::default()
            });
        }
        let mut args = self.base.clone();
        for o in only {
            args.extend(["--only-testing".into(), o.clone()]);
        }
        args.extend([
            "--json".into(),
            json.to_string_lossy().into_owned(),
            "--out".into(),
            out.to_string_lossy().into_owned(),
        ]);
        let _drawing = KeepDrawing::on(&dev);
        let mut child = self
            .command(&dev, &args)?
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // its own process group: a hung run is ended with everything it started
            .process_group(0)
            .spawn()
            .context("running x86sim test")?;
        let pid = child.id();
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let done = AtomicBool::new(false);
        let (hung, died) = (AtomicBool::new(false), AtomicBool::new(false));
        let tail = Mutex::new(VecDeque::new());
        let prefix = format!("[{phone_name}] ");
        let unknown = AtomicBool::new(false);
        let code = std::thread::scope(|s| {
            s.spawn(|| {
                for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if l.contains("unknown command") {
                        unknown.store(true, Ordering::Relaxed);
                    }
                    eprintln!("{prefix}{l}");
                    push_tail(&tail, &l);
                }
            });
            // the phone is watched while the tests run: one that goes down ends the run at once instead of at
            // x86Sim's per-target timeout
            s.spawn(|| {
                let t0 = Instant::now();
                let mut last_check = Instant::now();
                // two checks in a row: SpringBoard restarting on its own is gone for a moment
                let mut down = 0;
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(250));
                    if t0.elapsed() > self.timeout {
                        hung.store(true, Ordering::Relaxed);
                        phone::kill_group(pid);
                        break;
                    }
                    if last_check.elapsed() > Duration::from_secs(4) {
                        last_check = Instant::now();
                        down = if phone::health(&dev) == phone::Health::Running {
                            0
                        } else {
                            down + 1
                        };
                        if down >= 2 {
                            died.store(true, Ordering::Relaxed);
                            phone::kill_group(pid);
                            break;
                        }
                    }
                }
            });
            for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                println!("{prefix}{l}");
                line(&l);
                push_tail(&tail, &l);
            }
            let status = child.wait();
            done.store(true, Ordering::Relaxed);
            status
        })?;
        if unknown.load(Ordering::Relaxed) {
            bail!(
                "running tests needs x86Sim 0.7 or later (`agent-sim setup` installs a current release)"
            );
        }
        if !died.load(Ordering::Relaxed) {
            phone::after_tests(&dev);
        }
        Ok(RunExit {
            code: code.code().unwrap_or(2),
            hung: hung.load(Ordering::Relaxed),
            died: died.load(Ordering::Relaxed),
            tail: tail
                .into_inner()
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>()
                .join("\n"),
        })
    }

    fn enumerate(&self, phone_name: &str, only: &[String]) -> Result<Vec<String>> {
        let dev = Device::find(phone_name)?;
        let file =
            std::env::temp_dir().join(format!("agent-sim-enumerate-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut args = self.base.clone();
        for o in only {
            args.extend(["--only-testing".into(), o.clone()]);
        }
        args.extend(
            [
                "--enumerate-tests",
                "--enumeration-style",
                "flat",
                "--enumeration-format",
                "json",
                "--enumeration-output",
            ]
            .map(String::from),
        );
        args.push(file.to_string_lossy().into_owned());
        let out = self.command(&dev, &args)?.stdin(Stdio::null()).output()?;
        let text = std::fs::read_to_string(&file);
        let _ = std::fs::remove_file(&file);
        match text {
            Ok(t) if out.status.success() => shard::parse_enumeration(&t),
            _ => {
                let err = String::from_utf8_lossy(&out.stderr);
                bail!(
                    "listing the tests (x86sim test --enumerate-tests) failed: {}",
                    err.lines()
                        .rfind(|l| !l.trim().is_empty())
                        .unwrap_or("no output")
                )
            }
        }
    }

    fn alive(&self, phone_name: &str) -> bool {
        Device::find(phone_name)
            .is_ok_and(|d| phone::is_running(&d) && phone::springboard_answers(&d) != Some(false))
    }

    fn replace(&self, dead: &str) -> Result<String> {
        if self.from_pool
            && let Ok(next) = pool(&["take", "--pid", &std::process::id().to_string()])
        {
            self.held.lock().unwrap().push(next.clone());
            let mut held = self.held.lock().unwrap();
            if let Some(i) = held.iter().position(|h| h == dead) {
                held.remove(i);
                // given back: the pool makes it anew in the background for the next taker
                let _ = pool(&["release", dead]);
            }
            drop(held);
            self.prepare(&next)?;
            return Ok(next);
        }
        // no spare: the same phone, restarted
        eprintln!("agent-sim test: restarting {dead}");
        cmd::up(dead)?;
        Ok(dead.to_string())
    }

    fn prepare(&self, phone_name: &str) -> Result<()> {
        if let Some(s) = &self.snapshot {
            eprintln!("agent-sim test: {}", testenv::restore(phone_name, s, true)?);
        }
        Ok(())
    }
}

/// The phones to test on: `--devices`, else up to `shards` free phones from the pool, else the one phone.
fn acquire(ci: &Ci, default: &str) -> Result<(Vec<String>, bool)> {
    if !ci.devices.is_empty() {
        return Ok((ci.devices.clone(), false));
    }
    if ci.shards <= 1 {
        return Ok((vec![default.to_string()], false));
    }
    let mut got = Vec::new();
    while got.len() < ci.shards {
        match pool(&["take", "--pid", &std::process::id().to_string()]) {
            Ok(p) => got.push(p),
            Err(_) => break,
        }
    }
    if got.is_empty() {
        bail!(
            "no free phone in the pool for {} shards (`agent-sim pool up {}` boots them)",
            ci.shards,
            ci.shards
        );
    }
    if got.len() < ci.shards {
        eprintln!(
            "agent-sim test: {} free phone{} in the pool; running {} shard{}",
            got.len(),
            if got.len() == 1 { "" } else { "s" },
            got.len(),
            if got.len() == 1 { "" } else { "s" }
        );
    }
    Ok((got, true))
}

/// Runs the tests as `ci` asks and returns the exit status: 0 every test passed (flaky ones included), 1 one failed
/// or a shard could not run, 2 nothing ran.
pub fn run(default: &str, t: &TestRun, ci: &Ci) -> Result<i32> {
    if t.spm.is_some() && ci.shards > 1 {
        bail!(
            "--shards with --spm would build the package once per phone at the same time: build it with \
             `x86sim test --spm DIR --build-only` and test the products, or run without --shards"
        );
    }
    let by = ShardBy::parse(&ci.shard_by)?;
    // the selection goes to the listing and to a one-shard run; each shard gets its own
    let base = cmd::test_args(&TestRun {
        only_testing: vec![],
        junit: None,
        ..t.clone()
    })?;
    let bundle = ci.bundle_id.clone().or_else(|| {
        t.app
            .as_deref()
            .and_then(|a| artifacts::bundle_id_of(Path::new(a)))
    });
    let work = match &ci.artifacts {
        Some(a) => a.join("runs"),
        None => std::env::temp_dir().join(format!("agent-sim-test-{}", std::process::id())),
    };
    let collector = match &ci.artifacts {
        Some(dir) => Some(Collector::new(dir, ci.artifacts_all, true, bundle)?),
        None => None,
    };
    let (phones, from_pool) = acquire(ci, default)?;
    let runner = X86Runner {
        base,
        timeout: ci.shard_timeout,
        snapshot: ci.snapshot.clone(),
        from_pool,
        held: Mutex::new(if from_pool { phones.clone() } else { vec![] }),
    };
    let watcher: &dyn Watcher = match &collector {
        Some(c) => c,
        None => &NoWatcher,
    };
    let opts = shard::Options {
        // --devices a,b,c alone means a shard on each
        shards: if ci.shards <= 1 {
            phones.len()
        } else {
            ci.shards
        },
        by,
        only: t.only_testing.clone(),
        retries: ci.retry_failed,
        work: work.clone(),
    };
    let report = shard::run(&runner, watcher, &phones, &opts);
    for p in runner.held.lock().unwrap().iter() {
        let _ = pool(&["release", p]);
    }
    let report = report?;
    println!("\n{}", report.summary());
    if let Some(j) = &t.junit {
        std::fs::write(j, report.junit()).with_context(|| format!("writing {j}"))?;
        println!("JUnit: {j}");
    }
    if let Some(c) = &collector {
        c.finish(&report)?;
        println!("artifacts: {}", c.root.join("index.html").display());
    }
    // a GitHub Actions job shows this on the run's page
    if let Some(p) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        use std::io::Write;
        let cap = match &collector {
            Some(c) => c.captured.lock().unwrap().clone(),
            None => Default::default(),
        };
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(p)
        {
            let _ = writeln!(f, "{}", artifacts::markdown(&report, &cap));
        }
    }
    if ci.artifacts.is_none() {
        let _ = std::fs::remove_dir_all(&work);
    }
    Ok(report.exit_code())
}
