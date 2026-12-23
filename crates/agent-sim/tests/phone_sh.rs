//! What scripts/phone.sh sets for a phone and its programs, in an agent-sim home of the test's own (no phone runs).
#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// x86Sim's program in an agent-sim home.
fn app_run(home: &Path) -> PathBuf {
    let versions = std::fs::read_to_string(format!("{REPO}/scripts/x86sim-version.sh")).unwrap();
    let x86sim = versions
        .lines()
        .find_map(|l| l.strip_prefix("X86SIM_DEFAULT="))
        .unwrap();
    home.join(format!("x86sim-{x86sim}/AppRun"))
}

fn program(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// An agent-sim home with x86Sim and a phone p in it.
fn home(name: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("agent-sim-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    program(&app_run(&home), "");
    let phone = home.join("x86sim/var/device-a64-p");
    std::fs::create_dir_all(&phone).unwrap();
    std::fs::write(
        phone.join("sim.env"),
        "DYLD_INSERT_LIBRARIES=/x86sim.dylib\n",
    )
    .unwrap();
    home
}

fn phone_sh(home: &Path, action: &str) {
    let out = Command::new(format!("{REPO}/scripts/phone.sh"))
        .args([action, "p"])
        .env("AGENT_SIM_HOME", home)
        .env("X86SIM_DATA", home.join("x86sim"))
        .env("X86SIM_CACHE", home.join("cache"))
        .env_remove("X86SIM_VERSION")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// An app that hosts unit tests is launched with a list of libraries of its own, one of which loads the tests.
/// phone.sh's list for every process must go where that one replaces it (issue #73).
#[test]
fn a_launch_can_bring_its_own_libraries() {
    let home = home("penv");
    phone_sh(&home, "penv");
    // x86Sim's per-program environment
    let penv = std::fs::read_to_string(home.join("cache/a64-penv")).unwrap();
    for program in ["*", "SpringBoard"] {
        let line = format!("{program} X86SIM_A64_DYLD_INSERT_LIBRARIES=/x86sim.dylib:");
        assert!(penv.lines().any(|l| l.starts_with(&line)), "{penv}");
    }
    assert!(!penv.contains(" DYLD_INSERT_LIBRARIES="), "{penv}");
    std::fs::remove_dir_all(home).unwrap();
}
