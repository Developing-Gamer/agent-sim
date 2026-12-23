mod artifacts;
mod ax;
mod cmd;
mod device;
mod doctor;
mod encode_bench;
mod files;
mod hook;
mod idle;
mod input;
mod ipa;
mod job;
mod jpeg;
mod last;
mod mac;
mod mcp;
mod mp4;
mod phone;
mod refs;
mod reinstall;
mod ring;
mod rpc;
mod runtime;
mod serve;
mod shard;
mod sockets;
mod testenv;
mod testrun;
mod video;
mod visual;
mod watch;
mod wide;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::io::Read;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// iOS simulators for AI agents, on Linux.
///
/// A typical loop: `agent-sim up`, `agent-sim install MyApp.ipa`, `agent-sim launch com.me.app`, then
/// `agent-sim snapshot` to read the screen and `agent-sim tap @e3` / `type` / `scroll` to act on it.
#[derive(Parser)]
#[command(name = "agent-sim", version, about, long_about)]
struct Cli {
    /// The phone: its name (setup-vm.sh makes `p`; pool.sh `pool1`...), or $AGENT_SIM_DEVICE.
    #[arg(long, short = 'd', global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set this machine up: x86Sim, Apple's iOS runtime (about 8 GB, from Apple) and a phone. Re-runnable; with
    /// --device, adds another phone.
    Setup {
        /// fast: drawn at 2x with Reduce Transparency and Reduce Motion (scrolls faster). high: the model's own 3x
        /// and every visual effect, as Apple's simulator shows it. compact: fast's effects drawn at 1x, a quarter of
        /// the pixels, for many phones animating at once.
        #[arg(long, default_value = "fast", value_parser = ["fast", "high", "compact"])]
        fidelity: String,
        /// Device model, e.g. "iPhone 17 Pro" (`x86sim device models` lists them).
        #[arg(long)]
        model: Option<String>,
    },
    /// Visual effects (blur, transparency, motion): full, as on a device, or reduced, which draws faster. Restarts
    /// the phone if it runs.
    Effects {
        #[arg(value_parser = ["full", "reduced"])]
        mode: String,
    },
    /// Check what a phone needs on this machine (systemd, namespaces, Vulkan, the runtime, the hooks, the phone) and
    /// say what is missing. Exits 1 when something blocks.
    Doctor,
    /// Boot the phone and wait for its home screen.
    Up {
        /// Restore the phone from this saved phone first (`agent-sim snapshot-phone save NAME`).
        #[arg(long)]
        snapshot: Option<String>,
    },
    /// Shut the phone down.
    Down,
    /// List the phones on this machine and whether they run.
    Status,
    /// Read the screen: one line per element, with references (@e3) that tap accepts.
    Snapshot {
        /// Everything as JSON (frames, ids, hints, states).
        #[arg(long)]
        json: bool,
        /// Include elements occluded by opaque sibling views (disables opaque-sibling pruning).
        #[arg(long)]
        no_occlusion: bool,
        /// Only what changed since the last snapshot this command printed (all of it when that is another screen). An
        /// element keeps its reference from one to the next; without --diff they begin at @e1 each time.
        #[arg(long, conflicts_with = "json")]
        diff: bool,
    },
    /// Save the screen as a PNG (a JPEG when the file ends in .jpg), or compare it with a baseline (--compare): exit 1
    /// when more than --tolerance percent of the pixels differ.
    Screenshot {
        /// Output file (with --compare: also save the screenshot here).
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Image pixels per screen point: 1 makes the image's coordinates the points `tap` takes.
        #[arg(long, conflicts_with = "compare")]
        scale: Option<f64>,
        /// Only this rectangle: X,Y,W,H in screen points.
        #[arg(long, conflicts_with = "compare")]
        region: Option<String>,
        /// JPEG quality (1-100), for a .jpg file.
        #[arg(long, default_value_t = 80, conflicts_with = "compare")]
        quality: u8,
        /// A baseline PNG to compare the screen with.
        #[arg(long)]
        compare: Option<PathBuf>,
        /// Percent of the pixels that may differ.
        #[arg(long, default_value_t = 0.1, requires = "compare")]
        tolerance: f64,
        /// Largest difference in a color channel (0-255) that still counts as the same pixel.
        #[arg(long, default_value_t = 8, requires = "compare")]
        threshold: u8,
        /// Write the difference as a PNG: the baseline in gray, differing pixels red, masked ones blue.
        #[arg(long, requires = "compare")]
        diff: Option<PathBuf>,
        /// Leave a rectangle out: X,Y,W,H in image pixels (repeatable), e.g. a clock or an animation.
        #[arg(long, requires = "compare")]
        mask: Vec<String>,
        /// Compare this PNG instead of the phone's screen.
        #[arg(long, requires = "compare")]
        image: Option<PathBuf>,
        /// Write the screenshot as the baseline when there is none yet, and pass.
        #[arg(long, requires = "compare")]
        update: bool,
    },
    /// Tap an element (@e3 from the last snapshot), a point (x y, in screen points), or the first element whose
    /// text matches.
    Tap {
        #[arg(required = true, num_args = 1..)]
        target: Vec<String>,
        /// Hold for this long (a long press).
        #[arg(long, default_value_t = 80)]
        hold_ms: u64,
    },
    /// Type text into the focused field (\n is Return).
    Type {
        text: String,
        /// Send key presses instead of inserting the text (for apps that watch keystrokes).
        #[arg(long, conflicts_with = "into")]
        keys: bool,
        /// The field to type into (@e3, its text, or "x y"): the app focuses it itself, with no tap.
        #[arg(long)]
        into: Option<String>,
        /// Replace what the field holds (with --into).
        #[arg(long, requires = "into")]
        replace: bool,
    },
    /// Scroll the content: down shows what is below.
    Scroll {
        #[arg(value_parser = ["up", "down", "left", "right"])]
        direction: String,
        /// How far, in screen heights times 0.35 (1 by default).
        #[arg(long, default_value_t = 1.0)]
        amount: f64,
    },
    /// Drag from one point to another (screen points).
    Swipe {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        #[arg(long, default_value_t = 300)]
        ms: u64,
    },
    /// Two-finger pinch centered at (cx, cy) in screen points: finger half-spacing goes from r1 to r2 (r2 > r1 zooms in).
    Pinch {
        cx: f64,
        cy: f64,
        r1: f64,
        r2: f64,
        #[arg(long, default_value_t = 500)]
        ms: u64,
    },
    /// Print or set the device orientation (portrait, portraitUpsideDown, landscapeLeft, landscapeRight, faceUp, faceDown).
    Orientation {
        #[arg(value_parser = ["portrait", "portraitUpsideDown", "landscapeLeft", "landscapeRight", "faceUp", "faceDown"])]
        name: Option<String>,
    },
    /// Rotate the phone 90 degrees left or right.
    Rotate {
        #[arg(value_parser = ["left", "right"])]
        direction: String,
    },
    /// Press a button: home, lock, volup, voldown, siri, action...; `unlock` wakes and opens a locked phone
    Press {
        button: String,
        /// How long to hold it (home, lock, volup, voldown), in ms.
        #[arg(long, default_value_t = 100)]
        ms: u64,
    },
    /// Press a hardware keyboard key: a character, or return, escape, backspace, tab, space, up, down, left, right,
    /// shift, control, option, command; `--down` / `--up` for one half (to hold keys across commands).
    Key {
        name: String,
        #[arg(long, conflicts_with = "up")]
        down: bool,
        #[arg(long)]
        up: bool,
        /// How long to hold it, in ms.
        #[arg(long, default_value_t = 60)]
        ms: u64,
    },
    /// Install an app: an .ipa (device builds are converted for the simulator), a simulator .app, an archive holding
    /// one (.tar.gz, .zip, as EAS Build and CI artifacts come), or an http(s) URL of any of these.
    Install { path: PathBuf },
    /// Remove an installed app.
    Uninstall { bundle_id: String },
    /// Start an app.
    Launch {
        bundle_id: String,
        /// Capture its os_log messages (read them with `agent-sim logs`); restarts it if it runs.
        #[arg(long)]
        logs: bool,
        /// Environment variable for the app, as KEY=VALUE (repeatable).
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// Arguments passed to the app (after `--`).
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Run XCTest and XCUITest bundles on the phone, as `xcodebuild test-without-building` does (x86Sim's
    /// `x86sim test`, 0.7 or later; XCTest's frameworks come from Xcode, see docs/PARITY.md). Exit status: 0 when
    /// every test passed, 1 when one failed, 2 when nothing could run.
    Test {
        /// An .xctestrun from `xcodebuild build-for-testing` (its products next to it).
        #[arg(long)]
        xctestrun: Option<String>,
        /// The app: its unit tests (PlugIns/*.xctest), or the app a UI test runner drives.
        #[arg(long)]
        app: Option<String>,
        /// A test bundle (.xctest): logic tests, or one of the app's.
        #[arg(long)]
        test_bundle: Option<String>,
        /// An XCUITest runner (<Name>UITests-Runner.app); give the app with --app.
        #[arg(long)]
        ui_test_runner: Option<String>,
        /// A Swift package directory: its tests are built here and run.
        #[arg(long)]
        spm: Option<String>,
        /// Run only this test (Target/Class/test; repeatable).
        #[arg(long)]
        only_testing: Vec<String>,
        /// Skip this test (repeatable).
        #[arg(long)]
        skip_testing: Vec<String>,
        /// Also write a JUnit report here (with --shards, one report for every phone).
        #[arg(long)]
        junit: Option<String>,
        /// Split the run over this many phones from the pool at once (`agent-sim pool up N` first).
        #[arg(long, default_value_t = 1)]
        shards: usize,
        /// What stays together on one phone: a test class, or a whole test target.
        #[arg(long, default_value = "class", value_parser = ["class", "bundle"])]
        shard_by: String,
        /// Phones to test on instead of the pool (comma-separated); a shard on each unless --shards says fewer.
        #[arg(long, value_delimiter = ',')]
        devices: Vec<String>,
        /// Run failed tests again up to N times; one that then passes is reported flaky and does not fail the run.
        #[arg(long, default_value_t = 0)]
        retry_failed: u32,
        /// Write what a CI job uploads here: per failed test a screenshot and video of the failure, the UI snapshot,
        /// the app's logs and crash report and the phone's state; index.html, summary.md, junit.xml.
        #[arg(long)]
        artifacts: Option<PathBuf>,
        /// Capture artifacts for every test, not only failed ones.
        #[arg(long, requires = "artifacts")]
        artifacts_all: bool,
        /// The app whose logs go into the artifacts (default: --app's bundle id).
        #[arg(long)]
        bundle_id: Option<String>,
        /// Restore each phone from this saved phone (`agent-sim snapshot-phone save NAME`) before its tests.
        #[arg(long)]
        snapshot: Option<String>,
        /// Seconds a shard may run before its phone counts as hung: it is replaced and the shard runs again once.
        #[arg(long, default_value_t = 3600)]
        shard_timeout: u64,
    },
    /// Set the phone up for a test run in one go: appearance, language and region, time zone, text size, status
    /// bar, location, permissions, keychain. With nothing given, prints the current settings. The phone's clock cannot
    /// be set (it reads this machine's time); --status-bar-time fixes the time screenshots show.
    Env {
        #[arg(long, value_parser = ["light", "dark"])]
        appearance: Option<String>,
        /// Preferred languages, e.g. fr-CA,en (apps take them at their next start).
        #[arg(long)]
        language: Option<String>,
        /// Region format, e.g. fr_CA.
        #[arg(long)]
        locale: Option<String>,
        /// Time zone, e.g. Europe/Paris, or host (applies at the next boot; see --restart).
        #[arg(long)]
        timezone: Option<String>,
        /// Dynamic Type size: extra-small ... extra-extra-extra-large, accessibility-medium ... accessibility-extra-extra-extra-large.
        #[arg(long)]
        content_size: Option<String>,
        /// Status bar time, e.g. 9:41.
        #[arg(long)]
        status_bar_time: Option<String>,
        /// Status bar battery percentage.
        #[arg(long)]
        battery: Option<u8>,
        /// Simulated location, LAT,LON.
        #[arg(long, allow_hyphen_values = true)]
        location: Option<String>,
        /// Grant a permission without a prompt: SERVICE=BUNDLE_ID (repeatable), e.g. photos=com.example.app.
        #[arg(long)]
        grant: Vec<String>,
        /// Delete every keychain item.
        #[arg(long)]
        keychain_reset: bool,
        /// Reboot the phone so a new time zone and language apply now.
        #[arg(long)]
        restart: bool,
    },
    /// Save the phone's state (apps, data, settings) and go back to it: a copy made with x86Sim's clone while the
    /// phone is off (about 15 s).
    SnapshotPhone {
        #[command(subcommand)]
        action: SnapAction,
    },
    /// What a CI job uploads when something fails: `artifacts collect DIR`.
    Artifacts {
        #[command(subcommand)]
        action: ArtifactsAction,
    },
    /// An app's os_log messages and the report of its last run (a crash's cause and backtrace).
    Logs {
        bundle_id: String,
        #[arg(long, default_value_t = 100)]
        lines: usize,
        /// Only lines containing this text.
        #[arg(long)]
        grep: Option<String>,
    },
    /// Stop an app.
    Terminate { bundle_id: String },
    /// List installed apps (yours; --all for the system's too).
    Apps {
        #[arg(long)]
        all: bool,
    },
    /// Light or dark mode.
    Appearance {
        #[arg(value_parser = ["light", "dark"])]
        mode: String,
    },
    /// Print the phone's clipboard (x86Sim 0.6 or later), or set it to TEXT.
    Clipboard { text: Option<String> },
    /// Override the status bar for clean screenshots (time, battery), or --clear.
    StatusBar {
        /// Shown time, e.g. 9:41.
        #[arg(long)]
        time: Option<String>,
        /// Battery percentage.
        #[arg(long)]
        battery: Option<u8>,
        #[arg(long)]
        charging: bool,
        #[arg(long, conflicts_with_all = ["time", "battery", "charging"])]
        clear: bool,
    },
    /// Simulate the phone's GPS location (`location set LAT,LON` or `location clear`).
    Location {
        #[command(subcommand)]
        action: LocationAction,
    },
    /// Add photos or videos to the Photos library (as `simctl addmedia`).
    Addmedia {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Put files in the Files app's On My iPhone, list them and remove them.
    Files {
        #[command(subcommand)]
        action: FilesAction,
    },
    /// Grant, revoke or reset app permissions without a prompt (as `simctl privacy`).
    Privacy {
        #[arg(value_parser = ["grant", "revoke", "reset"])]
        action: String,
        /// Service: all, location, location-always, calendar, contacts, contacts-limited, photos,
        /// photos-add, media-library, microphone, motion, reminders, siri, camera, homekit.
        service: String,
        /// App bundle id (required for grant/revoke, and for reset location/location-always).
        bundle_id: Option<String>,
    },
    /// Send a simulated push notification (`push [BUNDLE_ID] PAYLOAD.json|-`).
    Push {
        #[arg(required = true, num_args = 1..=2)]
        args: Vec<String>,
    },
    /// Record the screen to an MP4.
    Record {
        #[arg(short, long, default_value = "recording.mp4")]
        out: PathBuf,
        /// Seconds.
        #[arg(long, default_value_t = 10.0)]
        secs: f64,
        #[arg(long, default_value_t = 30)]
        fps: u32,
    },
    /// Start the phone over: apps, data and settings gone (as `simctl erase`).
    Erase,
    /// Open a URL (web pages in Safari, or an app's deep link).
    Open { url: String },
    /// Wait until text is on screen (or, with --gone, no longer is).
    /// With no text: wait until the screen stops changing (an animation, a page loading).
    Wait {
        text: Option<String>,
        /// Seconds.
        #[arg(long, default_value_t = 20.0)]
        timeout: f64,
        #[arg(long)]
        gone: bool,
    },
    /// Keep phones booted for agents: `pool up 3`, `pool take [--wait SECS] [--lease SECS] [--pid PID]`,
    /// `pool renew NAME`, `pool release NAME [--keep]`, `pool status`, `pool down`. A phone nobody holds is paused (no
    /// CPU) and woken when taken or named; a released one is made anew from the pool's base phone.
    Pool {
        #[arg(required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Serve agent-sim's tools over MCP (stdio), for Claude Code, Cursor and other MCP clients.
    Mcp {
        /// Actions (tap, type, scroll...) answer with what changed on the screen since the last snapshot the client was
        /// shown, not with all of it: fewer tokens. The snapshot tool still gives the whole screen.
        #[arg(long)]
        diff: bool,
    },
    /// A real macOS 26 VM on this host, for Xcode and Apple's iOS Simulator (docs/MAC.md): doctor, build, install,
    /// create, up, down, status, ssh, screenshot, snapshot, click, type, key, checkpoint, provision, xcode, sims.
    Mac {
        /// The Mac: its name, else $AGENT_SIM_MAC, else `mac`.
        #[arg(long, short = 'm', global = true)]
        mac: Option<String>,
        #[command(subcommand)]
        command: mac::MacCmd,
    },
    /// Stream a running phone to a browser and take input back.
    Serve {
        /// Address to listen on.
        #[arg(long, default_value = "127.0.0.1:7979")]
        listen: SocketAddr,
        /// Access token in the URL path; random when not given.
        #[arg(long, env = "AGENT_SIM_TOKEN")]
        token: Option<String>,
        /// Stream at 1/N of the device's pixel size in each direction; 0 picks the largest size up to 900 pixels
        /// wide.
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=4))]
        scale: u8,
        /// Video bitrate in kbit/s.
        #[arg(long, default_value_t = 4000)]
        bitrate: u32,
    },
    /// Answer agent-device clients over HTTP: a script or an agent written for agent-device drives the phones here
    /// (docs/AGENT_DEVICE.md).
    ServeRpc {
        /// Address to listen on.
        #[arg(long, default_value = "127.0.0.1:7980")]
        listen: SocketAddr,
        /// Access token a client has to send; random, and printed, when not given.
        #[arg(long, env = "AGENT_SIM_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// Look after a phone: pause it while nobody uses it, bring it back when it stops (scripts/phone.sh starts this).
    #[command(hide = true)]
    Watch,
    /// Download an iOS simulator runtime from Apple and unpack it (scripts/setup-vm.sh runs this).
    #[command(hide = true)]
    RuntimeFetch {
        /// The runtime's build, e.g. 24B8117.
        build: String,
        /// The directory runtimes are kept in, each in one of its own.
        runtimes: PathBuf,
    },
    /// Time the streaming path on synthetic frames (for tuning).
    #[command(hide = true)]
    EncodeBench {
        #[arg(long, default_value_t = 804)]
        width: usize,
        #[arg(long, default_value_t = 1748)]
        height: usize,
        #[arg(long, default_value_t = 1)]
        scale: usize,
        #[arg(long, default_value_t = 120)]
        frames: usize,
        #[arg(long, default_value_t = 4000)]
        bitrate: u32,
    },
}

#[derive(Subcommand)]
enum SnapAction {
    /// Save the phone as NAME (a running phone is stopped for the copy and booted again).
    Save { name: String },
    /// Make the phone a copy of NAME again, and boot it.
    Restore {
        name: String,
        /// Leave it off.
        #[arg(long)]
        no_boot: bool,
    },
    /// List the saved phones.
    List,
    /// Delete a saved phone.
    Delete { name: String },
}

#[derive(Subcommand)]
enum ArtifactsAction {
    /// The screen (screenshot.png, snapshot.txt), the phone's state (device.txt), an app's logs and crash report
    /// (logs.txt, with --bundle-id) and an index.html and summary.md, into DIR.
    Collect {
        dir: PathBuf,
        #[arg(long)]
        bundle_id: Option<String>,
        /// Also record the next SECS seconds of the screen (video.mp4).
        #[arg(long, default_value_t = 0.0)]
        video: f64,
    },
}

#[derive(Subcommand)]
enum LocationAction {
    /// Fix the simulated location to LAT,LON (e.g. `51.5074,-0.1278`).
    Set {
        #[arg(allow_hyphen_values = true)]
        coords: String,
    },
    /// Stop simulating a location.
    Clear,
}

#[derive(Subcommand)]
enum FilesAction {
    /// Copy files or folders into On My iPhone (`files push book.pdf Scores/ --to Library`).
    Push {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Folder inside On My iPhone to copy into, created if missing.
        #[arg(long)]
        to: Option<String>,
    },
    /// List a folder of On My iPhone (its top when none is given).
    Ls { dir: Option<String> },
    /// Remove a file or folder from On My iPhone.
    Rm { path: String },
}

fn random_token() -> Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .context("reading /dev/urandom")?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// The token `serve` and `serve-rpc` let callers in with: the given one, else a random one.
fn access_token(given: Option<String>) -> Result<String> {
    match given {
        Some(t) if t.len() >= 16 && t.chars().all(|c| c.is_ascii_alphanumeric()) => Ok(t),
        Some(_) => anyhow::bail!("--token must be at least 16 letters or digits"),
        None => random_token(),
    }
}

fn say(r: Result<String>) -> Result<()> {
    println!("{}", r?);
    Ok(())
}

fn main() -> Result<()> {
    // piped into `head` and the like: stop quietly when the reader goes away, as command-line tools do
    // SAFETY: setting a signal's disposition to its default before any other thread exists
    #[allow(unsafe_code)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    let name = phone::pick_device(cli.device.as_deref());
    // a simulator inside a Mac (`-d mac:m1/agent-sim 1`): the phone commands go to Apple's Simulator there
    if mac::sim::parse(&name).is_some()
        && !matches!(
            cli.command,
            Command::Mac { .. }
                | Command::Mcp { .. }
                | Command::Setup { .. }
                | Command::Doctor
                | Command::Serve { .. }
                | Command::ServeRpc { .. }
        )
    {
        return say(mac::sim::phone_command(&name, &cli.command));
    }
    let dev = || device::Device::find(&name);
    match cli.command {
        Command::Setup { fidelity, model } => {
            let mut env = vec![("DEVICE", name.as_str()), ("FIDELITY", fidelity.as_str())];
            if let Some(m) = &model {
                env.push(("MODEL", m.as_str()));
            }
            phone::script("setup-vm.sh", &[], &env)
        }
        Command::Test {
            xctestrun,
            app,
            test_bundle,
            ui_test_runner,
            spm,
            only_testing,
            skip_testing,
            junit,
            shards,
            shard_by,
            devices,
            retry_failed,
            artifacts,
            artifacts_all,
            bundle_id,
            snapshot,
            shard_timeout,
        } => {
            let run = cmd::TestRun {
                xctestrun,
                app,
                test_bundle,
                ui_test_runner,
                spm,
                only_testing,
                skip_testing,
                junit,
            };
            let ci = testrun::Ci {
                shards,
                shard_by,
                devices,
                retry_failed,
                artifacts,
                artifacts_all,
                bundle_id,
                snapshot,
                shard_timeout: Duration::from_secs(shard_timeout.max(1)),
            };
            let code = if ci.wanted() {
                // no phone, or the tests could not be listed: nothing ran
                testrun::run(&name, &run, &ci).unwrap_or_else(|e| {
                    eprintln!("agent-sim test: {e:#}");
                    2
                })
            } else {
                cmd::test_streamed(&dev()?, &cmd::test_args(&run)?)?
            };
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Doctor => {
            let checks = doctor::run(&name);
            println!("{}", doctor::format(&checks));
            if checks.iter().any(|c| c.level == doctor::Level::Fail) {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Effects { mode } => say(cmd::effects(&name, &mode)),
        Command::Pool { args } => {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            phone::script("pool.sh", &a, &[])
        }
        Command::Mcp { diff } => mcp::run(&name, diff),
        Command::Mac { mac: m, command } => mac::run(&mac::vm::pick(m.as_deref()), command),
        Command::Up { snapshot } => match snapshot {
            Some(s) => say(testenv::restore(&name, &s, true)),
            None => cmd::up(&name),
        },
        Command::Env {
            appearance,
            language,
            locale,
            timezone,
            content_size,
            status_bar_time,
            battery,
            location,
            grant,
            keychain_reset,
            restart,
        } => say(testenv::apply(
            &name,
            &testenv::Settings {
                appearance,
                language,
                locale,
                timezone,
                content_size,
                status_bar_time,
                battery,
                location,
                grant,
                keychain_reset,
            },
            restart,
        )),
        Command::SnapshotPhone { action } => say(match action {
            SnapAction::Save { name: snap } => testenv::save(&name, &snap),
            SnapAction::Restore {
                name: snap,
                no_boot,
            } => testenv::restore(&name, &snap, !no_boot),
            SnapAction::List => testenv::list(),
            SnapAction::Delete { name: snap } => testenv::delete(&snap),
        }),
        Command::Artifacts { action } => match action {
            ArtifactsAction::Collect {
                dir,
                bundle_id,
                video,
            } => say(artifacts::collect(
                &dev()?,
                &dir,
                bundle_id.as_deref(),
                video.clamp(0.0, 600.0),
            )),
        },
        Command::Erase => cmd::erase(&name),
        Command::Appearance { mode } => say(cmd::appearance(&dev()?, &mode)),
        Command::StatusBar {
            time,
            battery,
            charging,
            clear,
        } => say(cmd::status_bar(
            &dev()?,
            time.as_deref(),
            battery,
            charging,
            clear,
        )),
        Command::Location { action } => match action {
            LocationAction::Set { coords } => {
                let (lat, lon) = cmd::parse_lat_lon(&coords)?;
                say(cmd::location_set(&dev()?, lat, lon))
            }
            LocationAction::Clear => say(cmd::location_clear(&dev()?)),
        },
        Command::Addmedia { paths } => say(cmd::addmedia(&dev()?, &paths)),
        Command::Files { action } => match action {
            FilesAction::Push { paths, to } => say(files::push(&dev()?, &paths, to.as_deref())),
            FilesAction::Ls { dir } => say(files::ls(&dev()?, dir.as_deref())),
            FilesAction::Rm { path } => say(files::rm(&dev()?, &path)),
        },
        Command::Privacy {
            action,
            service,
            bundle_id,
        } => say(cmd::privacy(
            &dev()?,
            &action,
            &service,
            bundle_id.as_deref(),
        )),
        Command::Push { args } => say(cmd::push_cli(&dev()?, &args)),
        Command::Clipboard { text } => say(cmd::clipboard(&dev()?, text.as_deref())),
        Command::Record { out, secs, fps } => say(cmd::record(
            &dev()?,
            &out,
            secs.clamp(0.1, 3600.0),
            fps.clamp(1, 60),
        )),
        Command::Down => cmd::down(&name),
        Command::Watch => watch::run(&name),
        Command::Status => cmd::status(),
        Command::Snapshot {
            json,
            no_occlusion,
            diff,
        } => say(cmd::snapshot(&dev()?, json, no_occlusion, diff)),
        Command::Screenshot {
            out,
            compare: None,
            scale,
            region,
            quality,
            ..
        } => {
            let region = region.as_deref().map(cmd::parse_region).transpose()?;
            say(cmd::screenshot(&dev()?, out, scale, region, quality))
        }
        Command::Screenshot {
            out,
            compare: Some(baseline),
            tolerance,
            threshold,
            diff,
            mask,
            image,
            update,
            ..
        } => {
            let actual = match image {
                Some(p) => std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?,
                None => cmd::screenshot_png(&dev()?)?,
            };
            if let Some(o) = &out {
                std::fs::write(o, &actual).with_context(|| format!("writing {}", o.display()))?;
            }
            let masks = mask
                .iter()
                .map(|m| visual::Rect::parse(m))
                .collect::<Result<Vec<_>>>()?;
            let (ok, msg) = visual::check(
                &actual,
                &visual::Check {
                    baseline,
                    tolerance,
                    threshold,
                    diff,
                    masks,
                    update,
                },
            )?;
            println!("{msg}");
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Tap { target, hold_ms } => say(cmd::tap(&dev()?, &target, hold_ms)),
        Command::Type {
            text,
            keys,
            into,
            replace,
        } => {
            let text = text.replace("\\n", "\n");
            match into {
                Some(t) => say(cmd::fill(&dev()?, &cmd::target_words(&t), &text, replace)),
                None => say(cmd::type_text(&dev()?, &text, keys)),
            }
        }
        Command::Scroll { direction, amount } => say(cmd::scroll(&dev()?, &direction, amount)),
        Command::Swipe { x1, y1, x2, y2, ms } => say(cmd::swipe(&dev()?, (x1, y1), (x2, y2), ms)),
        Command::Pinch { cx, cy, r1, r2, ms } => say(cmd::pinch(&dev()?, cx, cy, r1, r2, ms)),
        Command::Orientation { name } => say(cmd::set_orientation(&dev()?, name.as_deref())),
        Command::Rotate { direction } => say(cmd::rotate_device(&dev()?, &direction)),
        Command::Press { button, ms } => say(cmd::press(&dev()?, &button, ms)),
        Command::Key { name, down, up, ms } => {
            let action = if down {
                cmd::KeyAction::Down
            } else if up {
                cmd::KeyAction::Up
            } else {
                cmd::KeyAction::Press(ms)
            };
            say(cmd::key(&dev()?, &name, action))
        }
        Command::Install { path } => say(cmd::install(&dev()?, &path)),
        Command::Uninstall { bundle_id } => say(cmd::uninstall(&dev()?, &bundle_id)),
        Command::Launch {
            bundle_id,
            logs,
            env,
            args,
        } => say(cmd::launch(&dev()?, &bundle_id, logs, &env, &args)),
        Command::Logs {
            bundle_id,
            lines,
            grep,
        } => say(cmd::logs(&dev()?, &bundle_id, lines, grep.as_deref())),
        Command::Terminate { bundle_id } => say(cmd::terminate(&dev()?, &bundle_id)),
        Command::Apps { all } => say(cmd::apps(&dev()?, all)),
        Command::Open { url } => say(cmd::open_url(&dev()?, &url)),
        Command::Wait {
            text,
            timeout,
            gone,
        } => {
            let timeout = Duration::from_secs_f64(timeout.clamp(0.0, 3600.0));
            match text {
                Some(text) => say(cmd::wait(&dev()?, &text, timeout, gone)),
                None => say(cmd::wait_still(&dev()?, timeout)),
            }
        }
        Command::RuntimeFetch { build, runtimes } => {
            println!("{}", runtime::fetch(&build, &runtimes)?.display());
            Ok(())
        }
        Command::EncodeBench {
            width,
            height,
            scale,
            frames,
            bitrate,
        } => encode_bench::run(
            width,
            height,
            scale,
            frames.max(1),
            bitrate.saturating_mul(1000),
        ),
        Command::Serve {
            listen,
            token,
            scale,
            bitrate,
        } => {
            let opts = serve::Options {
                // the phone is held awake while somebody watches, not for as long as this runs
                device: device::Device::peek(&name)?,
                listen,
                token: access_token(token)?,
                scale: scale as usize,
                bitrate_bps: bitrate.saturating_mul(1000),
            };
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(serve::run(opts))
        }
        Command::ServeRpc { listen, token } => {
            let opts = rpc::Options {
                listen,
                show_token: token.is_none(),
                token: access_token(token)?,
                device: name,
            };
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(rpc::run(opts))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command, access_token};
    use clap::{CommandFactory, Parser};

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn serve_rpc_stays_on_this_machine_and_has_a_token() {
        let cli = Cli::parse_from(["agent-sim", "serve-rpc"]);
        let Command::ServeRpc { listen, .. } = cli.command else {
            panic!("expected ServeRpc");
        };
        assert!(listen.ip().is_loopback());
        for weak in ["", "short", "with spaces in it", "sixteen-letters!"] {
            assert!(access_token(Some(weak.into())).is_err(), "{weak}");
        }
        assert_eq!(
            access_token(Some("0123456789abcdef".into())).unwrap(),
            "0123456789abcdef"
        );
        let made = [access_token(None).unwrap(), access_token(None).unwrap()];
        assert!(made[0].len() >= 32 && made[0] != made[1]);
    }

    #[test]
    fn launch_parses_env_and_trailing_args() {
        let cli = Cli::parse_from([
            "agent-sim",
            "launch",
            "com.example.app",
            "--logs",
            "--env",
            "FOO=bar",
            "--",
            "-mode",
            "demo",
        ]);
        match cli.command {
            Command::Launch {
                bundle_id,
                logs,
                env,
                args,
            } => {
                assert_eq!(bundle_id, "com.example.app");
                assert!(logs);
                assert_eq!(env, vec!["FOO=bar"]);
                assert_eq!(args, vec!["-mode", "demo"]);
            }
            _ => panic!("expected Launch"),
        }
    }

    #[test]
    fn test_parses_ci_options() {
        let cli = Cli::parse_from([
            "agent-sim",
            "test",
            "--xctestrun",
            "A.xctestrun",
            "--shards",
            "3",
            "--shard-by",
            "bundle",
            "--devices",
            "pool1,pool2",
            "--retry-failed",
            "2",
            "--artifacts",
            "out",
            "--artifacts-all",
        ]);
        match cli.command {
            Command::Test {
                shards,
                shard_by,
                devices,
                retry_failed,
                artifacts,
                artifacts_all,
                shard_timeout,
                ..
            } => {
                assert_eq!(shards, 3);
                assert_eq!(shard_by, "bundle");
                assert_eq!(devices, vec!["pool1", "pool2"]);
                assert_eq!(retry_failed, 2);
                assert_eq!(artifacts.unwrap().to_str(), Some("out"));
                assert!(artifacts_all);
                assert_eq!(shard_timeout, 3600);
            }
            _ => panic!("expected Test"),
        }
        assert!(Cli::try_parse_from(["agent-sim", "test", "--artifacts-all"]).is_err());
        assert!(Cli::try_parse_from(["agent-sim", "screenshot", "--tolerance", "1"]).is_err());
        match Cli::parse_from([
            "agent-sim",
            "screenshot",
            "--compare",
            "b.png",
            "--mask",
            "0,0,10,10",
            "--mask",
            "5,5,1,1",
        ])
        .command
        {
            Command::Screenshot {
                compare,
                mask,
                tolerance,
                threshold,
                ..
            } => {
                assert_eq!(compare.unwrap().to_str(), Some("b.png"));
                assert_eq!(mask.len(), 2);
                assert_eq!((tolerance, threshold), (0.1, 8));
            }
            _ => panic!("expected Screenshot"),
        }
    }

    #[test]
    fn tap_parses_hold_ms_before_and_after_target() {
        for argv in [
            vec!["agent-sim", "tap", "Settings", "--hold-ms", "900"],
            vec!["agent-sim", "tap", "--hold-ms", "900", "Settings"],
        ] {
            match Cli::parse_from(argv).command {
                Command::Tap { target, hold_ms } => {
                    assert_eq!(target, vec!["Settings"]);
                    assert_eq!(hold_ms, 900);
                }
                _ => panic!("expected Tap"),
            }
        }
        match Cli::parse_from(["agent-sim", "tap", "200", "400", "--hold-ms", "650"]).command {
            Command::Tap { target, hold_ms } => {
                assert_eq!(target, vec!["200", "400"]);
                assert_eq!(hold_ms, 650);
            }
            _ => panic!("expected Tap"),
        }
        match Cli::parse_from(["agent-sim", "tap", "--", "-5%"]).command {
            Command::Tap { target, hold_ms } => {
                assert_eq!(target, vec!["-5%"]);
                assert_eq!(hold_ms, 80);
            }
            _ => panic!("expected Tap"),
        }
    }
}
