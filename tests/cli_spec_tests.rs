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

#[test]
fn validate_and_plan_all_upstream_specs() {
    let upstream_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("specs/upstream");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&upstream_dir)
        .expect("read specs/upstream")
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("yml"))
        .collect();
    paths.sort();
    assert!(paths.len() >= 7, "expected all upstream specs");

    for path in &paths {
        let out = Command::new(bin_path())
            .args(["validate", path.to_str().expect("utf8 path")])
            .output()
            .expect("validate upstream spec");
        assert_eq!(
            out.status.code(),
            Some(i32::from(EXIT_OK)),
            "failed validating {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let arch_base = upstream_dir.join("arch-base.yml");
    let plan = Command::new(bin_path())
        .args(["plan", arch_base.to_str().expect("utf8 path")])
        .output()
        .expect("plan arch-base");
    assert_eq!(plan.status.code(), Some(i32::from(EXIT_OK)));
    let stdout = String::from_utf8_lossy(&plan.stdout);
    let idx_pacman7 = stdout.find("arch-news-pacman7").expect("pacman7 phase");
    let idx_prep = stdout.find("pacman-preparation").expect("prep phase");
    let idx_fw = stdout.find("arch-news-linux-firmware-2025-06").expect("firmware phase");
    let idx_upgrade = stdout.find("full-system-upgrade").expect("upgrade phase");
    assert!(idx_pacman7 < idx_prep && idx_prep < idx_fw && idx_fw < idx_upgrade);
}

#[test]
fn validate_and_plan_all_example_specs() {
    let examples_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("specs/examples");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&examples_dir)
        .expect("read specs/examples")
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("yml"))
        .collect();
    paths.sort();
    assert!(paths.len() >= 3, "expected all example specs");

    for path in &paths {
        let validate = Command::new(bin_path())
            .args(["validate", path.to_str().expect("utf8 path")])
            .output()
            .expect("validate example spec");
        assert_eq!(
            validate.status.code(),
            Some(i32::from(EXIT_OK)),
            "failed validating {}: {}",
            path.display(),
            String::from_utf8_lossy(&validate.stderr)
        );

        let plan = Command::new(bin_path())
            .args(["plan", path.to_str().expect("utf8 path")])
            .output()
            .expect("plan example spec");
        assert_eq!(
            plan.status.code(),
            Some(i32::from(EXIT_OK)),
            "failed planning {}: {}",
            path.display(),
            String::from_utf8_lossy(&plan.stderr)
        );
    }
}

#[test]
fn validate_and_plan_winesapos_profile_specs() {
    let profile_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("specs/profiles/winesapos");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&profile_dir)
        .expect("read specs/profiles/winesapos")
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("yml"))
        .collect();
    paths.sort();
    assert!(paths.len() >= 6, "expected all winesapos profile specs");

    for path in &paths {
        let validate = Command::new(bin_path())
            .args([
                "--var",
                "user=winesap",
                "--var",
                "image_type=performance",
                "validate",
                path.to_str().expect("utf8 path"),
            ])
            .output()
            .expect("validate winesapos spec");
        assert_eq!(
            validate.status.code(),
            Some(i32::from(EXIT_OK)),
            "failed validating {}: {}",
            path.display(),
            String::from_utf8_lossy(&validate.stderr)
        );
    }

    let entrypoint = profile_dir.join("winesapos-upgrade.yml");
    let plan = Command::new(bin_path())
        .args(["plan", entrypoint.to_str().expect("utf8 path")])
        .output()
        .expect("plan winesapos-upgrade.yml");
    assert_eq!(
        plan.status.code(),
        Some(i32::from(EXIT_OK)),
        "failed planning {}: {}",
        entrypoint.display(),
        String::from_utf8_lossy(&plan.stderr)
    );
    let stdout = String::from_utf8_lossy(&plan.stdout);
    let idx_repos = stdout.find("winesapos-repos-and-keyrings").expect("repos phase");
    let idx_early = stdout.find("winesapos-early-runtime").expect("early runtime phase");
    let idx_3x = stdout.find("winesapos-3x-migrations").expect("3x migrations phase");
    let idx_4x = stdout.find("winesapos-4x-migrations").expect("4x migrations phase");
    let idx_full = stdout
        .find("winesapos-full-system-upgrade")
        .expect("full upgrade phase");
    assert!(idx_repos < idx_early && idx_early < idx_3x && idx_3x < idx_4x && idx_4x < idx_full);

    let stick_plan = Command::new(bin_path())
        .args(["--var", "user=stick", "plan", entrypoint.to_str().expect("utf8 path")])
        .output()
        .expect("plan winesapos-upgrade.yml for stick");
    assert_eq!(stick_plan.status.code(), Some(i32::from(EXIT_OK)));
}
