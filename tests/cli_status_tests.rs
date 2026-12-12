use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use archupgrade::error::EXIT_PREFLIGHT;
use archupgrade::state::{StateStore, UpgradeState};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("archupgrade-cli-status-{label}-{}-{id}", std::process::id());
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join("tmp").join(&name);
            if std::fs::create_dir_all(&dir).is_ok() {
                return Self(dir);
            }
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(&name);
        std::fs::create_dir_all(&dir).expect("create fallback dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_archupgrade")
}

#[test]
fn status_reports_idle_when_no_state_exists() {
    let dir = TempDir::new("idle");

    let human = Command::new(bin())
        .args(["--root", &dir.0.display().to_string(), "status"])
        .output()
        .expect("run status human");
    assert!(human.status.success());
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("Status: idle"));

    let json = Command::new(bin())
        .args([
            "--root",
            &dir.0.display().to_string(),
            "--progress-format",
            "json",
            "status",
        ])
        .output()
        .expect("run status json");
    assert!(json.status.success());
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).expect("valid json");
    assert_eq!(value["status"], "idle");
}

#[test]
fn status_displays_saved_upgrade_state_in_human_and_json_formats() {
    let dir = TempDir::new("saved");
    let store = StateStore::for_root(&dir.0);
    let mut state = UpgradeState::new("specs/arch.yml", "abc123digest");
    state.mark_phase_completed("main::prep");
    state.set_flag("reinstall_fatx");
    state.mark_awaiting_reboot("main::prep");
    store.save_atomic(&state).expect("save state");

    let human = Command::new(bin())
        .args(["--root", &dir.0.display().to_string(), "status"])
        .output()
        .expect("run status human");
    assert!(human.status.success());
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("Status: awaiting_reboot"));
    assert!(stdout.contains("Spec: specs/arch.yml"));
    assert!(stdout.contains("Completed phases (1): main::prep"));
    assert!(stdout.contains("Flags (1): reinstall_fatx"));
    assert!(stdout.contains("Pending reboot after: main::prep"));

    let json = Command::new(bin())
        .args([
            "--root",
            &dir.0.display().to_string(),
            "--progress-format",
            "json",
            "status",
        ])
        .output()
        .expect("run status json");
    assert!(json.status.success());
    let parsed: UpgradeState = serde_json::from_slice(&json.stdout).expect("valid state json");
    assert_eq!(parsed, state);
}

#[test]
fn locked_client_symlink_guard_blocks_pacman_invocation() {
    let dir = TempDir::new("symlink");
    let pacman_link = dir.0.join("pacman");
    symlink(bin(), &pacman_link).expect("create pacman symlink");

    let out = Command::new(&pacman_link)
        .arg("-Syu")
        .output()
        .expect("run pacman symlink");
    assert_eq!(out.status.code(), Some(i32::from(EXIT_PREFLIGHT)));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("'pacman' is disabled"));
    assert!(stderr.contains("archupgrade status"));
}
