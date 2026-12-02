//! A test run spread over several phones at once (`agent-sim test --shards N`), with failed tests run again
//! (`--retry-failed`) and a phone that dies or hangs replaced.
//!
//! The run is planned and merged here; what runs the tests on a phone is a `Runner` (x86Sim's `x86sim test` in
//! `test_ci`, fakes in the tests below), so the splitting, retrying and merging are tested without XCTest.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// How tests are grouped into shards: a class (or Swift Testing suite) stays on one phone, or a whole test target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShardBy {
    Class,
    Bundle,
}

impl ShardBy {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "class" => Ok(Self::Class),
            "bundle" => Ok(Self::Bundle),
            _ => bail!("--shard-by is class or bundle"),
        }
    }
}

/// The `--only-testing` selector of the group a test identifier (`Target/Class/test()`) belongs to.
fn group_of(id: &str, by: ShardBy) -> String {
    let parts: Vec<&str> = id.split('/').filter(|p| !p.is_empty()).collect();
    let keep = match by {
        ShardBy::Bundle => 1,
        ShardBy::Class => parts.len().saturating_sub(1).max(1),
    };
    parts[..keep.min(parts.len())].join("/")
}

/// Splits tests into at most `n` shards of whole groups, balanced by test count (the largest group goes to the
/// emptiest shard). Each shard is the list of `--only-testing` selectors it runs, sorted.
pub fn partition(tests: &[String], by: ShardBy, n: usize) -> Vec<Vec<String>> {
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for t in tests {
        *groups.entry(group_of(t, by)).or_default() += 1;
    }
    let mut groups: Vec<(String, usize)> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let n = n.clamp(1, groups.len().max(1));
    let mut shards: Vec<(usize, Vec<String>)> = vec![(0, Vec::new()); n];
    for (sel, count) in groups {
        let emptiest = (0..n).min_by_key(|&i| shards[i].0).unwrap_or(0);
        shards[emptiest].0 += count;
        shards[emptiest].1.push(sel);
    }
    shards
        .into_iter()
        .map(|(_, mut s)| {
            s.sort();
            s
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// The tests an `x86sim test --enumerate-tests --enumeration-style flat --enumeration-format json` run would run.
pub fn parse_enumeration(json: &str) -> Result<Vec<String>> {
    let v: serde_json::Value = serde_json::from_str(json)?;
    let mut out = Vec::new();
    for val in v["values"].as_array().into_iter().flatten() {
        for t in val["enabledTests"].as_array().into_iter().flatten() {
            if let Some(id) = t["identifier"].as_str() {
                out.push(id.to_string());
            }
        }
    }
    Ok(out)
}

/// A failure as x86Sim's results.json records it.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Failure {
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub line: Option<serde_json::Value>,
    #[serde(default)]
    pub message: String,
}

impl Failure {
    pub fn located(&self) -> String {
        match (&self.file, &self.line) {
            (Some(f), Some(l)) => format!("{f}:{l}: {}", self.message),
            _ => self.message.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Attachment {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct TestJson {
    class: String,
    name: String,
    result: String,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    failures: Vec<Failure>,
    #[serde(default)]
    attachments: Vec<Attachment>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct TargetJson {
    name: String,
    #[serde(default)]
    tests: Vec<TestJson>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct SummaryJson {
    #[serde(default)]
    targets: Vec<TargetJson>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    Skipped,
    ExpectedFailure,
    /// failed, then passed when run again
    Flaky,
}

impl Status {
    fn of(result: &str) -> Self {
        match result {
            "passed" => Self::Passed,
            "skipped" => Self::Skipped,
            "expected_failure" => Self::ExpectedFailure,
            _ => Self::Failed,
        }
    }
}

/// One test's outcome over every attempt.
#[derive(Clone, Debug, Serialize)]
pub struct Case {
    pub target: String,
    /// as XCTest names it (`Module.Class` for Swift)
    pub class: String,
    pub name: String,
    pub status: Status,
    pub duration: f64,
    /// the last attempt's failures (a failed test)
    pub failures: Vec<Failure>,
    /// failures of the attempts before the one that passed (a flaky test)
    pub flaky_failures: Vec<Failure>,
    pub attempts: u32,
    pub shard: usize,
    pub phone: String,
    /// files x86Sim attached (a failed UI test's screen recording)
    pub attachments: Vec<PathBuf>,
}

impl Case {
    /// `Class.test` without a Swift module or `()`: how failure lines and artifacts name the test.
    pub fn key(&self) -> String {
        test_key(&self.class, &self.name)
    }

    /// The `--only-testing` selector for this one test.
    fn selector(&self) -> String {
        format!(
            "{}/{}/{}",
            self.target,
            self.class.rsplit('.').next().unwrap_or(&self.class),
            self.name
        )
    }
}

pub fn test_key(class: &str, name: &str) -> String {
    format!(
        "{}.{}",
        class.rsplit('.').next().unwrap_or(class),
        name.trim_end_matches("()")
    )
}

/// A test that finished, from a line of `x86sim test`'s output: its key and whether it failed. XCTest prints
/// `Test Case '-[Module.Class test]' failed (0.12 seconds).`; Swift Testing `✘ Test name() failed after 0.1 seconds`.
pub fn finished_test(line: &str) -> Option<(String, bool)> {
    let l = line.trim_start();
    if let Some(rest) = l.strip_prefix("Test Case '-[") {
        let (inner, tail) = rest.split_once("]' ")?;
        let (class, name) = inner.split_once(' ')?;
        let failed = tail.starts_with("failed (");
        if failed || tail.starts_with("passed (") {
            return Some((test_key(class, name), failed));
        }
        return None;
    }
    // Swift Testing: a symbol, then "Test NAME passed|failed after ..." (suites end in "with N test cases")
    let (_, rest) = l.split_once(" Test ")?;
    if rest.starts_with("run ") {
        return None;
    }
    for (word, failed) in [(" failed after ", true), (" passed after ", false)] {
        if let Some((name, _)) = rest.split_once(word) {
            if name.contains(" with ") {
                return None;
            }
            return Some((name.trim_end_matches("()").to_string(), failed));
        }
    }
    None
}

/// How a run of the runner ended.
#[derive(Clone, Debug, Default)]
pub struct RunExit {
    /// x86Sim's status: 0 passed, 1 a test failed, 2 nothing could run
    pub code: i32,
    /// stopped for running past the shard timeout
    pub hung: bool,
    /// stopped because the phone went down while it ran
    pub died: bool,
    /// the last lines of its error output, to say why nothing ran
    pub tail: String,
}

/// What runs tests on a phone.
pub trait Runner: Sync {
    /// Runs what `only` selects (everything when empty) on `phone`, writing x86Sim's JSON summary to `json` and its
    /// logs to `out`; `line` sees each line of output as it comes.
    fn run(
        &self,
        phone: &str,
        only: &[String],
        json: &Path,
        out: &Path,
        line: &mut dyn FnMut(&str),
    ) -> Result<RunExit>;
    /// The `Target/Class/test()` identifiers the run would run, `only` applied.
    fn enumerate(&self, phone: &str, only: &[String]) -> Result<Vec<String>>;
    /// Whether the phone is up and answering.
    fn alive(&self, phone: &str) -> bool;
    /// A working phone in place of one that died: another free one, or the same one restarted.
    fn replace(&self, dead: &str) -> Result<String>;
    /// Puts the phone in its starting state before a shard runs on it (restores a saved phone); nothing by default.
    fn prepare(&self, _phone: &str) -> Result<()> {
        Ok(())
    }
}

/// What watches a shard's phone while it runs (failure artifacts).
pub trait Watcher: Sync {
    fn shard_started(&self, _shard: usize, _phone: &str) {}
    /// A test finished on `phone` (as `finished_test` names it); `attempt` counts from 1.
    fn test_finished(&self, _phone: &str, _key: &str, _failed: bool, _attempt: u32) {}
    fn shard_finished(&self, _shard: usize, _phone: &str) {}
}

pub struct NoWatcher;
impl Watcher for NoWatcher {}

#[derive(Clone, Debug)]
pub struct Options {
    pub shards: usize,
    pub by: ShardBy,
    /// the user's --only-testing (what enumeration and a one-shard run select)
    pub only: Vec<String>,
    /// how many times failed tests run again
    pub retries: u32,
    /// where each run's JSON summary and logs go
    pub work: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShardReport {
    pub index: usize,
    pub phone: String,
    /// a phone that died or hung during the shard and was replaced by `phone`
    pub replaced: Option<String>,
    pub selectors: Vec<String>,
    pub seconds: f64,
    /// why the shard ran nothing (or ran only part of its tests)
    pub error: Option<String>,
    pub exit: i32,
}

impl ShardReport {
    /// What happened to the shard's phone, for the summaries: "" when nothing did.
    pub fn note(&self) -> String {
        match (&self.error, &self.replaced) {
            (Some(e), _) => format!("error: {}", e.lines().next().unwrap_or("")),
            (None, Some(d)) if *d == self.phone => format!("{d} died; restarted and run again"),
            (None, Some(d)) => format!("{d} died; run again on {}", self.phone),
            _ => String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub shards: Vec<ShardReport>,
    pub cases: Vec<Case>,
    pub seconds: f64,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub flaky: usize,
    pub skipped: usize,
}

impl Counts {
    fn of<'a>(cases: impl Iterator<Item = &'a Case>) -> Self {
        let mut c = Self::default();
        for x in cases {
            c.total += 1;
            match x.status {
                Status::Passed | Status::ExpectedFailure => c.passed += 1,
                Status::Failed => c.failed += 1,
                Status::Flaky => c.flaky += 1,
                Status::Skipped => c.skipped += 1,
            }
        }
        c
    }
}

impl Report {
    pub fn counts(&self) -> Counts {
        Counts::of(self.cases.iter())
    }

    pub fn shard_counts(&self, shard: usize) -> Counts {
        Counts::of(self.cases.iter().filter(|c| c.shard == shard))
    }

    /// 0 when every test passed (flaky ones included), 1 when a test failed or a shard could not run its tests, 2
    /// when nothing ran at all.
    pub fn exit_code(&self) -> i32 {
        let c = self.counts();
        if c.total == 0 {
            2
        } else if c.failed > 0 || self.shards.iter().any(|s| s.error.is_some()) {
            1
        } else {
            0
        }
    }

    /// A table of the shards and a total line, for the log.
    pub fn summary(&self) -> String {
        let mut out =
            String::from("shard  phone        tests  passed  failed  flaky  skipped  time\n");
        for s in &self.shards {
            let c = self.shard_counts(s.index);
            out.push_str(&format!(
                "{:<6} {:<12} {:>5}  {:>6}  {:>6}  {:>5}  {:>7}  {:>6.1}s{}\n",
                s.index,
                s.phone,
                c.total,
                c.passed,
                c.failed,
                c.flaky,
                c.skipped,
                s.seconds,
                match s.note().as_str() {
                    "" => String::new(),
                    n => format!("  ({n})"),
                }
            ));
        }
        let c = self.counts();
        let slowest = self.shards.iter().map(|s| s.seconds).fold(0.0, f64::max);
        out.push_str(&format!(
            "{} tests: {} passed, {} failed, {} flaky, {} skipped; {} shard{} in {:.1}s (slowest {:.1}s)",
            c.total,
            c.passed,
            c.failed,
            c.flaky,
            c.skipped,
            self.shards.len(),
            if self.shards.len() == 1 { "" } else { "s" },
            self.seconds,
            slowest
        ));
        for x in self.cases.iter().filter(|x| x.status == Status::Failed) {
            let why = x.failures.first().map(Failure::located).unwrap_or_default();
            out.push_str(&format!("\nFAILED {} ({}): {why}", x.selector(), x.phone));
        }
        for x in self.cases.iter().filter(|x| x.status == Status::Flaky) {
            out.push_str(&format!(
                "\nFLAKY  {}: failed {} time{}, then passed",
                x.selector(),
                x.attempts - 1,
                if x.attempts == 2 { "" } else { "s" }
            ));
        }
        out
    }

    /// The run as one JUnit XML file: a suite per target and class, flaky tests as passed with a `flakyFailure`
    /// per failed attempt (as Maven Surefire writes them) and a `flaky` property, a shard that could not run as an
    /// error.
    pub fn junit(&self) -> String {
        let c = self.counts();
        let errors = self.shards.iter().filter(|s| s.error.is_some()).count();
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str(&format!(
            "<testsuites name=\"agent-sim test\" tests=\"{}\" failures=\"{}\" errors=\"{errors}\" skipped=\"{}\" time=\"{:.3}\">\n",
            c.total + errors,
            c.failed,
            c.skipped,
            self.seconds
        ));
        let mut suites: BTreeMap<(String, String), Vec<&Case>> = BTreeMap::new();
        for x in &self.cases {
            suites
                .entry((x.target.clone(), x.class.clone()))
                .or_default()
                .push(x);
        }
        for ((target, class), cases) in &suites {
            let cc = Counts::of(cases.iter().copied());
            let time: f64 = cases.iter().map(|x| x.duration).sum();
            out.push_str(&format!(
                "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"0\" skipped=\"{}\" time=\"{time:.3}\">\n",
                xml(&format!("{target}.{}", class.rsplit('.').next().unwrap_or(class))),
                cc.total,
                cc.failed,
                cc.skipped
            ));
            for x in cases {
                out.push_str(&format!(
                    "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\">\n",
                    xml(class),
                    xml(&x.name),
                    x.duration
                ));
                out.push_str(&format!(
                    "      <properties><property name=\"shard\" value=\"{}\"/><property name=\"phone\" value=\"{}\"/><property name=\"attempts\" value=\"{}\"/>{}</properties>\n",
                    x.shard,
                    xml(&x.phone),
                    x.attempts,
                    if x.status == Status::Flaky {
                        "<property name=\"flaky\" value=\"true\"/>"
                    } else {
                        ""
                    }
                ));
                match x.status {
                    Status::Failed => {
                        let first = x.failures.first().cloned().unwrap_or(Failure {
                            message: "failed".into(),
                            ..Default::default()
                        });
                        out.push_str(&format!(
                            "      <failure message=\"{}\">{}</failure>\n",
                            xml(first.message.lines().next().unwrap_or("")),
                            xml(&joined(&x.failures))
                        ));
                    }
                    Status::Skipped => out.push_str("      <skipped/>\n"),
                    Status::Flaky => {
                        for f in &x.flaky_failures {
                            out.push_str(&format!(
                                "      <flakyFailure message=\"{}\">{}</flakyFailure>\n",
                                xml(f.message.lines().next().unwrap_or("")),
                                xml(&f.located())
                            ));
                        }
                    }
                    _ => {}
                }
                out.push_str("    </testcase>\n");
            }
            out.push_str("  </testsuite>\n");
        }
        for s in self.shards.iter().filter(|s| s.error.is_some()) {
            let e = s.error.as_deref().unwrap_or_default();
            out.push_str(&format!(
                "  <testsuite name=\"shard {}\" tests=\"1\" failures=\"0\" errors=\"1\" skipped=\"0\" time=\"{:.3}\">\n    <testcase classname=\"agent-sim.shard\" name=\"shard {} on {}\" time=\"0\">\n      <error message=\"{}\">{}</error>\n    </testcase>\n  </testsuite>\n",
                s.index,
                s.seconds,
                s.index,
                xml(&s.phone),
                xml(e.lines().next().unwrap_or("")),
                xml(&if s.selectors.is_empty() {
                    e.to_string()
                } else {
                    format!("{e}\nselected: {}", s.selectors.join(" "))
                })
            ));
        }
        out.push_str("</testsuites>\n");
        out
    }
}

fn joined(fs: &[Failure]) -> String {
    fs.iter()
        .map(Failure::located)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Text for an XML attribute or element: escaped, and without the control characters XML 1.0 cannot hold.
pub fn xml(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            '\t' | '\n' | '\r' => o.push(c),
            c if (c as u32) < 0x20 => {}
            c => o.push(c),
        }
    }
    o
}

fn read_summary(path: &Path) -> Option<SummaryJson> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Cases from a run's summary, and why the run ran nothing (a target that failed to start, or x86Sim's error).
fn cases_of(sum: &SummaryJson, shard: usize, phone: &str) -> (Vec<Case>, Option<String>) {
    let mut cases = Vec::new();
    let mut errors = Vec::new();
    if let Some(e) = &sum.error {
        errors.push(e.clone());
    }
    for t in &sum.targets {
        if let Some(e) = &t.error
            && t.tests.is_empty()
        {
            errors.push(format!("{}: {e}", t.name));
        }
        for x in &t.tests {
            cases.push(Case {
                target: t.name.clone(),
                class: x.class.clone(),
                name: x.name.clone(),
                status: Status::of(&x.result),
                duration: x.duration.unwrap_or(0.0),
                failures: x.failures.clone(),
                flaky_failures: Vec::new(),
                attempts: 1,
                shard,
                phone: phone.to_string(),
                attachments: x
                    .attachments
                    .iter()
                    .filter_map(|a| a.path.as_ref().map(PathBuf::from))
                    .collect(),
            });
        }
    }
    (cases, (!errors.is_empty()).then(|| errors.join("; ")))
}

/// Runs the tests: planned into shards, each on its own phone at once, failed tests run again, everything merged.
pub fn run(
    runner: &dyn Runner,
    watcher: &dyn Watcher,
    phones: &[String],
    opts: &Options,
) -> Result<Report> {
    if phones.is_empty() {
        bail!("no phone to test on");
    }
    let t0 = Instant::now();
    std::fs::create_dir_all(&opts.work)?;
    let plan: Vec<Vec<String>> = if opts.shards > 1 && phones.len() > 1 {
        // listing the tests needs a running phone, not a restored one: each shard's phone is prepared on its own
        let tests = runner.enumerate(&phones[0], &opts.only)?;
        if tests.is_empty() {
            bail!("the run selects no tests (x86sim test --enumerate-tests listed none)");
        }
        partition(&tests, opts.by, opts.shards.min(phones.len()))
    } else {
        vec![opts.only.clone()]
    };
    let shards = Mutex::new(Vec::new());
    let cases = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for (i, only) in plan.iter().enumerate() {
            let (shards, cases) = (&shards, &cases);
            let phone = phones[i].clone();
            s.spawn(move || {
                let (rep, mut got) = run_shard(runner, watcher, i + 1, phone, only, opts);
                shards.lock().unwrap().push(rep);
                cases.lock().unwrap().append(&mut got);
            });
        }
    });
    let mut shards = shards.into_inner().unwrap();
    shards.sort_by_key(|s| s.index);
    let mut cases = cases.into_inner().unwrap();
    cases.sort_by(|a, b| {
        (a.shard, &a.target, &a.class, &a.name).cmp(&(b.shard, &b.target, &b.class, &b.name))
    });
    Ok(Report {
        shards,
        cases,
        seconds: t0.elapsed().as_secs_f64(),
    })
}

fn run_shard(
    runner: &dyn Runner,
    watcher: &dyn Watcher,
    index: usize,
    mut phone: String,
    only: &[String],
    opts: &Options,
) -> (ShardReport, Vec<Case>) {
    let t0 = Instant::now();
    let mut rep = ShardReport {
        index,
        phone: phone.clone(),
        replaced: None,
        selectors: only.to_vec(),
        seconds: 0.0,
        error: None,
        exit: 2,
    };
    let dir = opts.work.join(format!("shard-{index}"));
    let mut cases = Vec::new();
    // the shard's run: once, and once more on another phone when its phone died or hung under it
    for attempt in 0..2 {
        let json = dir.join(format!("run-{attempt}.json"));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_file(&json);
        if let Err(e) = runner.prepare(&phone) {
            rep.error = Some(format!("preparing {phone}: {e:#}"));
            break;
        }
        watcher.shard_started(index, &phone);
        let p = phone.clone();
        let exit = runner.run(
            &phone,
            only,
            &json,
            &dir.join(format!("out-{attempt}")),
            &mut |l| {
                if let Some((key, failed)) = finished_test(l) {
                    watcher.test_finished(&p, &key, failed, 1);
                }
            },
        );
        let exit = match exit {
            Ok(x) => x,
            Err(e) => {
                rep.error = Some(format!("{e:#}"));
                break;
            }
        };
        rep.exit = exit.code;
        let sum = read_summary(&json).unwrap_or_default();
        let (got, err) = cases_of(&sum, index, &phone);
        // a phone that went down or stopped answering: not the tests' fault; run them again on a working one
        let dead = exit.died || exit.hung || (exit.code != 0 && !runner.alive(&phone));
        if dead && attempt == 0 {
            let why = if exit.hung { "hung" } else { "died" };
            watcher.shard_finished(index, &phone);
            eprintln!("agent-sim test: shard {index}: {phone} {why}; replacing it");
            match runner.replace(&phone) {
                Ok(next) => {
                    eprintln!("agent-sim test: shard {index}: running again on {next}");
                    rep.replaced = Some(phone.clone());
                    phone = next;
                    rep.phone = phone.clone();
                    continue;
                }
                Err(e) => {
                    rep.error = Some(format!(
                        "{phone} {why} and no phone could replace it: {e:#}"
                    ));
                    rep.seconds = t0.elapsed().as_secs_f64();
                    return (rep, got);
                }
            }
        }
        if dead {
            rep.error = Some(format!(
                "{phone} {} again",
                if exit.hung { "hung" } else { "died" }
            ));
        } else if got.is_empty() {
            let tail = exit.tail.trim();
            rep.error = Some(
                err.or_else(|| (!tail.is_empty()).then(|| tail.to_string()))
                    .unwrap_or_else(|| format!("x86sim test ran nothing (exit {})", exit.code)),
            );
        }
        cases = got;
        break;
    }
    if rep.error.is_none() {
        retry_failed(runner, watcher, index, &phone, &mut cases, opts, &dir);
    }
    watcher.shard_finished(index, &phone);
    rep.seconds = t0.elapsed().as_secs_f64();
    (rep, cases)
}

/// Runs the shard's failed tests again, up to `opts.retries` times; one that passes becomes flaky.
fn retry_failed(
    runner: &dyn Runner,
    watcher: &dyn Watcher,
    index: usize,
    phone: &str,
    cases: &mut [Case],
    opts: &Options,
    dir: &Path,
) {
    for attempt in 2..=opts.retries + 1 {
        let failed: Vec<usize> = (0..cases.len())
            .filter(|&i| cases[i].status == Status::Failed)
            .collect();
        if failed.is_empty() {
            return;
        }
        let only: Vec<String> = failed.iter().map(|&i| cases[i].selector()).collect();
        eprintln!(
            "agent-sim test: shard {index}: running {} failed test{} again (attempt {attempt})",
            only.len(),
            if only.len() == 1 { "" } else { "s" }
        );
        let json = dir.join(format!("retry-{attempt}.json"));
        let _ = std::fs::remove_file(&json);
        let p = phone.to_string();
        let r = runner.run(
            phone,
            &only,
            &json,
            &dir.join(format!("retry-{attempt}")),
            &mut |l| {
                if let Some((key, failed)) = finished_test(l) {
                    watcher.test_finished(&p, &key, failed, attempt);
                }
            },
        );
        if r.is_err() {
            return;
        }
        let (again, _) = cases_of(&read_summary(&json).unwrap_or_default(), index, phone);
        if again.is_empty() {
            return;
        }
        for &i in &failed {
            let c = &mut cases[i];
            let Some(n) = again
                .iter()
                .find(|n| n.target == c.target && n.key() == c.key())
            else {
                continue;
            };
            c.attempts = attempt;
            c.duration += n.duration;
            c.attachments.extend(n.attachments.iter().cloned());
            match n.status {
                Status::Passed => {
                    c.status = Status::Flaky;
                    c.flaky_failures.append(&mut c.failures);
                }
                Status::Failed => {
                    c.flaky_failures.append(&mut c.failures);
                    c.failures = n.failures.clone();
                }
                _ => {}
            }
        }
    }
    // a test that failed every time keeps only its last attempt's failures as the failure
    for c in cases.iter_mut().filter(|c| c.status == Status::Failed) {
        c.flaky_failures.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn groups_by_class_and_bundle() {
        assert_eq!(
            group_of("AppTests/LoginTests/testOK()", ShardBy::Class),
            "AppTests/LoginTests"
        );
        assert_eq!(
            group_of("AppTests/LoginTests/testOK()", ShardBy::Bundle),
            "AppTests"
        );
        // Swift Testing: a nested suite stays with its tests
        assert_eq!(
            group_of("AppTests/Outer/Inner/t()", ShardBy::Class),
            "AppTests/Outer/Inner"
        );
        assert_eq!(group_of("AppTests/free()", ShardBy::Class), "AppTests");
    }

    #[test]
    fn partition_balances_whole_groups() {
        let tests = ids(&[
            "T/A/a1", "T/A/a2", "T/A/a3", "T/A/a4", "T/B/b1", "T/B/b2", "T/C/c1", "T/C/c2",
            "T/D/d1",
        ]);
        let p = partition(&tests, ShardBy::Class, 2);
        assert_eq!(p, vec![ids(&["T/A", "T/D"]), ids(&["T/B", "T/C"])]);
        // more shards than groups: one per group
        assert_eq!(partition(&tests, ShardBy::Class, 9).len(), 4);
        assert_eq!(partition(&tests, ShardBy::Bundle, 3), vec![ids(&["T"])]);
        assert!(partition(&[], ShardBy::Class, 3).is_empty());
    }

    #[test]
    fn reads_flat_json_enumeration() {
        let j = r#"{ "errors" : [], "values" : [ { "disabledTests" : [ { "identifier" : "T/A/off()" } ],
            "enabledTests" : [ { "identifier" : "T/A/a()" }, { "identifier" : "T/B/b()" } ], "testPlan" : "T" } ] }"#;
        assert_eq!(parse_enumeration(j).unwrap(), ids(&["T/A/a()", "T/B/b()"]));
    }

    #[test]
    fn finished_lines() {
        assert_eq!(
            finished_test(
                "Test Case '-[AppUITests.LoginTests testSignIn]' failed (3.210 seconds)."
            ),
            Some(("LoginTests.testSignIn".into(), true))
        );
        assert_eq!(
            finished_test("Test Case '-[LoginTests testOK]' passed (0.010 seconds)."),
            Some(("LoginTests.testOK".into(), false))
        );
        assert_eq!(
            finished_test("Test Case '-[LoginTests testOK]' started."),
            None
        );
        assert_eq!(
            finished_test("✘ Test parsesDates() failed after 0.002 seconds with 1 issue."),
            Some(("parsesDates".into(), true))
        );
        assert_eq!(
            finished_test("✔ Test run with 3 tests passed after 0.1 seconds."),
            None
        );
        assert_eq!(
            finished_test("✔ Suite Parser with 3 test cases passed after 0.1 seconds."),
            None
        );
        assert_eq!(finished_test("random output"), None);
    }

    #[test]
    fn xml_escapes_and_drops_control_characters() {
        assert_eq!(xml("a<b & \"c\"\u{1}\n"), "a&lt;b &amp; &quot;c&quot;\n");
    }

    /// A fake phone farm: tests with scripted results per attempt, phones that can die.
    struct Fake {
        /// test id -> result per attempt ("passed"/"failed"); the last one repeats
        script: HashMap<String, Vec<&'static str>>,
        attempts: Mutex<HashMap<String, usize>>,
        /// phones that die the first time they run
        dies: Vec<String>,
        died: Mutex<Vec<String>>,
        spare: Mutex<Vec<String>>,
        runs: AtomicUsize,
        /// a phone on which nothing can run (exit 2, phone fine)
        broken: Option<String>,
    }

    impl Fake {
        fn new(script: &[(&str, &[&'static str])]) -> Self {
            Self {
                script: script
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_vec()))
                    .collect(),
                attempts: Mutex::default(),
                dies: vec![],
                died: Mutex::default(),
                spare: Mutex::default(),
                runs: AtomicUsize::new(0),
                broken: None,
            }
        }

        fn selected(&self, only: &[String]) -> Vec<String> {
            let mut v: Vec<String> = self
                .script
                .keys()
                .filter(|id| {
                    only.is_empty()
                        || only.iter().any(|o| {
                            let o = o.trim_end_matches("()");
                            let id = id.trim_end_matches("()");
                            id == o || id.starts_with(&format!("{o}/"))
                        })
                })
                .cloned()
                .collect();
            v.sort();
            v
        }
    }

    impl Runner for Fake {
        fn run(
            &self,
            phone: &str,
            only: &[String],
            json: &Path,
            _out: &Path,
            line: &mut dyn FnMut(&str),
        ) -> Result<RunExit> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            if self.broken.as_deref() == Some(phone) {
                return Ok(RunExit {
                    code: 2,
                    tail: "x86sim test: XCTest is not set up".into(),
                    ..Default::default()
                });
            }
            if self.dies.iter().any(|d| d == phone)
                && !self.died.lock().unwrap().iter().any(|d| d == phone)
            {
                self.died.lock().unwrap().push(phone.to_string());
                return Ok(RunExit {
                    code: 1,
                    ..Default::default()
                });
            }
            let mut targets: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
            let mut any_failed = false;
            for id in self.selected(only) {
                let n = {
                    let mut a = self.attempts.lock().unwrap();
                    let n = a.entry(id.clone()).or_default();
                    *n += 1;
                    *n
                };
                let plan = &self.script[&id];
                let result = plan[(n - 1).min(plan.len() - 1)];
                any_failed |= result == "failed";
                let p: Vec<&str> = id.split('/').collect();
                line(&format!(
                    "Test Case '-[{}.{} {}]' {result} (0.5 seconds).",
                    p[0], p[1], p[2]
                ));
                targets.entry(p[0].to_string()).or_default().push(serde_json::json!({
                    "class": format!("{}.{}", p[0], p[1]), "name": p[2], "result": result, "duration": 0.5,
                    "failures": if result == "failed" {
                        serde_json::json!([{"file": "T.swift", "line": n, "message": format!("boom {n}")}])
                    } else { serde_json::json!([]) }
                }));
            }
            let sum = serde_json::json!({"targets": targets.into_iter()
                .map(|(name, tests)| serde_json::json!({"name": name, "tests": tests})).collect::<Vec<_>>()});
            std::fs::write(json, sum.to_string())?;
            Ok(RunExit {
                code: i32::from(any_failed),
                ..Default::default()
            })
        }

        fn enumerate(&self, _phone: &str, only: &[String]) -> Result<Vec<String>> {
            Ok(self.selected(only))
        }

        fn alive(&self, phone: &str) -> bool {
            !self.died.lock().unwrap().iter().any(|d| d == phone)
        }

        fn replace(&self, _dead: &str) -> Result<String> {
            self.spare
                .lock()
                .unwrap()
                .pop()
                .ok_or_else(|| anyhow::anyhow!("no free phone"))
        }
    }

    #[derive(Default)]
    struct Seen(Mutex<Vec<(String, String, bool, u32)>>);
    impl Watcher for Seen {
        fn test_finished(&self, phone: &str, key: &str, failed: bool, attempt: u32) {
            self.0
                .lock()
                .unwrap()
                .push((phone.into(), key.into(), failed, attempt));
        }
    }

    fn opts(shards: usize, retries: u32) -> (Options, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "agent-sim-shard-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        (
            Options {
                shards,
                by: ShardBy::Class,
                only: vec![],
                retries,
                work: dir.clone(),
            },
            dir,
        )
    }
    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn phones(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("pool{i}")).collect()
    }

    #[test]
    fn shards_run_and_merge() {
        let fake = Fake::new(&[
            ("T/A/a1", &["passed"]),
            ("T/A/a2", &["passed"]),
            ("T/B/b1", &["failed"]),
            ("U/C/c1", &["passed"]),
        ]);
        let (o, dir) = opts(3, 0);
        let seen = Seen::default();
        let r = run(&fake, &seen, &phones(3), &o).unwrap();
        assert_eq!(r.shards.len(), 3);
        assert_eq!(
            r.counts(),
            Counts {
                total: 4,
                passed: 3,
                failed: 1,
                flaky: 0,
                skipped: 0
            }
        );
        assert_eq!(r.exit_code(), 1);
        // every test ran once, on the shard that holds its class
        assert_eq!(fake.runs.load(Ordering::SeqCst), 3);
        let b1 = r.cases.iter().find(|c| c.name == "b1").unwrap();
        assert_eq!(r.shards[b1.shard - 1].selectors, vec!["T/B"]);
        assert!(
            seen.0
                .lock()
                .unwrap()
                .iter()
                .any(|(_, k, f, _)| k == "B.b1" && *f)
        );
        let x = r.junit();
        assert!(x.contains(
            "<testsuites name=\"agent-sim test\" tests=\"4\" failures=\"1\" errors=\"0\""
        ));
        assert!(x.contains("<testsuite name=\"T.B\" tests=\"1\" failures=\"1\""));
        assert!(x.contains("<failure message=\"boom 1\">T.swift:1: boom 1</failure>"));
        assert!(r.summary().contains("FAILED T/B/b1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_tests_run_again_and_turn_flaky() {
        let fake = Fake::new(&[
            ("T/A/ok", &["passed"]),
            ("T/A/flaky", &["failed", "failed", "passed"]),
            ("T/B/broken", &["failed"]),
        ]);
        let (o, dir) = opts(1, 2);
        let seen = Seen::default();
        let r = run(&fake, &seen, &phones(1), &o).unwrap();
        let flaky = r.cases.iter().find(|c| c.name == "flaky").unwrap();
        assert_eq!(flaky.status, Status::Flaky);
        assert_eq!(flaky.attempts, 3);
        assert_eq!(flaky.flaky_failures.len(), 2);
        let broken = r.cases.iter().find(|c| c.name == "broken").unwrap();
        assert_eq!(broken.status, Status::Failed);
        assert_eq!(broken.attempts, 3);
        assert_eq!(broken.failures[0].message, "boom 3");
        assert_eq!(
            r.counts(),
            Counts {
                total: 3,
                passed: 1,
                failed: 1,
                flaky: 1,
                skipped: 0
            }
        );
        assert_eq!(r.exit_code(), 1);
        // the passing test ran once; the retries ran only the failed ones
        assert_eq!(fake.attempts.lock().unwrap()["T/A/ok"], 1);
        assert!(
            seen.0
                .lock()
                .unwrap()
                .iter()
                .any(|(_, k, f, a)| k == "A.flaky" && !*f && *a == 3)
        );
        let x = r.junit();
        assert_eq!(x.matches("<flakyFailure").count(), 2);
        assert!(x.contains("<property name=\"flaky\" value=\"true\"/>"));
        assert!(
            r.summary()
                .contains("FLAKY  T/A/flaky: failed 2 times, then passed")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_flaky_failures_pass_the_run() {
        let fake = Fake::new(&[
            ("T/A/ok", &["passed"]),
            ("T/A/flaky", &["failed", "passed"]),
        ]);
        let (o, dir) = opts(1, 1);
        let r = run(&fake, &NoWatcher, &phones(1), &o).unwrap();
        assert_eq!(r.exit_code(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dead_phone_is_replaced_and_its_shard_runs_again() {
        let mut fake = Fake::new(&[("T/A/a", &["passed"]), ("T/B/b", &["passed"])]);
        fake.dies = vec!["pool2".into()];
        fake.spare = Mutex::new(vec!["pool9".into()]);
        let (o, dir) = opts(2, 0);
        let r = run(&fake, &NoWatcher, &phones(2), &o).unwrap();
        assert_eq!(r.exit_code(), 0, "{}", r.summary());
        let s2 = &r.shards[1];
        assert_eq!(s2.replaced.as_deref(), Some("pool2"));
        assert_eq!(s2.phone, "pool9");
        assert!(r.cases.iter().any(|c| c.phone == "pool9"));
        assert!(r.summary().contains("(pool2 died; run again on pool9)"));
        assert_eq!(
            ShardReport {
                replaced: Some("pool9".into()),
                ..s2.clone()
            }
            .note(),
            "pool9 died; restarted and run again"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dead_phone_without_a_spare_is_an_error_not_a_test_failure() {
        let mut fake = Fake::new(&[("T/A/a", &["passed"]), ("T/B/b", &["passed"])]);
        fake.dies = vec!["pool1".into()];
        let (o, dir) = opts(2, 0);
        let r = run(&fake, &NoWatcher, &phones(2), &o).unwrap();
        assert_eq!(r.counts().failed, 0);
        assert!(r.shards[0].error.as_deref().unwrap().contains("pool1 died"));
        // the other shard's tests ran: a failed run, not "nothing could run"
        assert_eq!(r.exit_code(), 1);
        assert!(
            r.junit()
                .contains("<error message=\"pool1 died and no phone could replace it")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_ran_is_exit_2() {
        let mut fake = Fake::new(&[("T/A/a", &["passed"])]);
        fake.broken = Some("pool1".into());
        let (o, dir) = opts(1, 3);
        let r = run(&fake, &NoWatcher, &phones(1), &o).unwrap();
        assert_eq!(r.exit_code(), 2);
        assert_eq!(
            r.shards[0].error.as_deref(),
            Some("x86sim test: XCTest is not set up")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn one_shard_passes_the_users_selection_through() {
        let fake = Fake::new(&[("T/A/a", &["passed"]), ("T/B/b", &["passed"])]);
        let (mut o, dir) = opts(1, 0);
        o.only = vec!["T/B".into()];
        let r = run(&fake, &NoWatcher, &phones(3), &o).unwrap();
        assert_eq!(r.shards.len(), 1);
        assert_eq!(r.counts().total, 1);
        assert_eq!(r.cases[0].name, "b");
        let _ = std::fs::remove_dir_all(dir);
    }
}
