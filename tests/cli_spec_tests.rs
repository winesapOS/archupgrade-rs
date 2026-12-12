use std::path::PathBuf;
use std::process::Command;

use archupgrade::error::{EXIT_OK, EXIT_USAGE_OR_SPEC};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_archupgrade")
}

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/includes")
        .join(rel)
}

#[test]
fn validate_succeeds_for_valid_diamond_spec() {
    let output = Command::new(bin_path())
        .args(["validate", fixture("diamond/main.yml").to_str().expect("utf8 path")])
        .output()
        .expect("archupgrade binary should run");

    assert_eq!(output.status.code(), Some(i32::from(EXIT_OK)));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Valid specification: 4 spec(s), 4 phase(s)"),
        "{stdout}"
    );
}

#[test]
fn validate_returns_exit_code_2_for_cyclic_spec() {
    let output = Command::new(bin_path())
        .args(["validate", fixture("cycle/cycle_a.yml").to_str().expect("utf8 path")])
        .output()
        .expect("archupgrade binary should run");

    assert_eq!(output.status.code(), Some(i32::from(EXIT_USAGE_OR_SPEC)));
}

#[test]
fn plan_prints_phases_in_topological_order() {
    let output = Command::new(bin_path())
        .args(["plan", fixture("diamond/main.yml").to_str().expect("utf8 path")])
        .output()
        .expect("archupgrade binary should run");

    assert_eq!(output.status.code(), Some(i32::from(EXIT_OK)));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let idx_shared = stdout
        .find("1. shared::shared-phase")
        .expect("shared phase listed first");
    let idx_a = stdout.find("2. a::phase-a").expect("phase a listed second");
    let idx_b = stdout.find("3. b::phase-b").expect("phase b listed third");
    let idx_main = stdout.find("4. main::main-phase").expect("main phase listed fourth");
    assert!(idx_shared < idx_a && idx_a < idx_b && idx_b < idx_main);
}
