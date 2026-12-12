use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use archupgrade::backends::{CommandResult, CommandRunner, CommandSpec};
use archupgrade::cli::{GlobalOptions, ProgressFormat, VarAssignment};
use archupgrade::conditions::SystemProbe;
use archupgrade::engine::{EngineDeps, apply_spec_with_deps};
use archupgrade::error::{AppError, EXIT_PARTIAL_OR_VERIFY, EXIT_REBOOT_REQUIRED};
use archupgrade::net::HttpClient;
use archupgrade::state::RunStatus;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("archupgrade-eng-{label}-{}-{id}", std::process::id());
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join("tmp").join(&name);
            if fs::create_dir_all(&dir).is_ok() {
                return Self(dir);
            }
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(&name);
        fs::create_dir_all(&dir).expect("create fallback dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct MockRunner {
    calls: Mutex<Vec<CommandSpec>>,
    fail_on_arg: Option<String>,
    extra_responses: Mutex<VecDeque<CommandResult>>,
}

impl MockRunner {
    fn ok() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_on_arg: None,
            extra_responses: Mutex::new(VecDeque::new()),
        }
    }

    fn failing_when_arg_contains(needle: &str) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_on_arg: Some(needle.to_owned()),
            extra_responses: Mutex::new(VecDeque::new()),
        }
    }
}

impl CommandRunner for MockRunner {
    fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
        self.calls.lock().expect("lock").push(spec.clone());
        if spec.args.iter().any(|a| a == "--version") {
            return Ok(CommandResult {
                exit_code: 0,
                stdout: "Pacman v7.0.0 - libalpm v15.0.0\n".to_owned(),
                stderr: String::new(),
            });
        }
        if let Some(resp) = self.extra_responses.lock().expect("lock").pop_front() {
            return Ok(resp);
        }
        if let Some(needle) = &self.fail_on_arg {
            if spec.args.iter().any(|a| a.contains(needle)) {
                return Ok(CommandResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("simulated failure on {needle}"),
                });
            }
        }
        Ok(CommandResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

struct MockProbe;

impl SystemProbe for MockProbe {
    fn command_exists(&self, _: &str) -> bool {
        false
    }
    fn service_enabled(&self, _: &str) -> bool {
        false
    }
    fn service_active(&self, _: &str) -> bool {
        false
    }
    fn command_succeeds(&self, _: &str) -> bool {
        true
    }
}

fn seed_root(root: &Path) {
    fs::create_dir_all(root.join("etc")).expect("mkdir etc");
    fs::write(root.join("etc/os-release"), "ID=manjaro\nID_LIKE=arch\n").expect("write os-release");
    let pacman_conf = "\
[options]
SyncFirst = pacman

[core]
Include = /etc/pacman.d/mirrorlist

[community]
Include = /etc/pacman.d/mirrorlist
";
    fs::write(root.join("etc/pacman.conf"), pacman_conf).expect("write pacman.conf");
    let fatx_dir = root.join("var/lib/pacman/local/fatx-1.8-1");
    fs::create_dir_all(&fatx_dir).expect("mkdir fatx");
    fs::write(fatx_dir.join("desc"), "%NAME%\nfatx\n\n%VERSION%\n1.8-1\n").expect("write fatx desc");
}

fn make_global(root: &Path) -> GlobalOptions {
    GlobalOptions {
        root: root.to_path_buf(),
        temp_dir: Some(root.join("tmp")),
        log_file: None,
        progress_format: ProgressFormat::Json,
        progress_hook: None,
        vars: vec![VarAssignment {
            key: "user".into(),
            value: "winesap".into(),
        }],
        dry_run: false,
        offline: true,
        no_reboot: true,
        resume: false,
        fresh: false,
        pacman_bin: Some(PathBuf::from("/usr/bin/pacman-static")),
    }
}

const MULTI_PHASE_SPEC: &str = r#"
version: "1.0.0"
preflight:
  require_root: true
upgrade:
  phases:
    - name: "prep"
      message: "Preparing config and removing fatx"
      actions:
        - ini_edit:
            path: "/etc/pacman.conf"
            ops:
              - delete_section: "community"
              - delete_key:
                  section: "options"
                  key: "SyncFirst"
        - when:
            package_version:
              name: "fatx"
              op: "<"
              version: "1.9"
          set_flag: "reinstall_fatx"
        - when:
            flag: "reinstall_fatx"
          package_remove:
            packages:
              - "fatx"
            recursive: true
            nosave: true
        - when:
            distro: "manjaro"
          package_install:
            backend: pacman
            packages:
              - "archlinux-keyring"
              - "manjaro-keyring"
      reboot: true
    - name: "post-reboot-reinstall"
      message: "Reinstalling flagged packages"
      actions:
        - when:
            flag: "reinstall_fatx"
          package_install:
            backend: pacman
            packages:
              - "fatx"
        - file_write:
            path: "/etc/upgraded.marker"
            content: "done\n"
"#;

#[test]
fn orchestrates_multi_phase_reboot_pause_and_flag_resumption() {
    let dir = TempDir::new("reboot-resume");
    let root = dir.0.join("rootfs");
    seed_root(&root);
    let spec_path = dir.0.join("upgrade.yml");
    fs::write(&spec_path, MULTI_PHASE_SPEC).expect("write spec");

    let runner = MockRunner::ok();
    let client = HttpClient::with_defaults();
    let deps = EngineDeps {
        runner: &runner,
        probe: &MockProbe,
        client: &client,
        is_root_override: Some(true),
        systemd_running_override: Some(false),
    };
    let mut global = make_global(&root);
    let mut out1 = Vec::new();

    let err = apply_spec_with_deps(spec_path.to_str().expect("utf8"), &global, &deps, &mut out1)
        .expect_err("reboot phase with --no-reboot must exit 101");
    assert_eq!(err.exit_code(), EXIT_REBOOT_REQUIRED);

    let pacman_conf = fs::read_to_string(root.join("etc/pacman.conf")).expect("read pacman.conf");
    assert!(!pacman_conf.contains("[community]"));
    assert!(!pacman_conf.contains("SyncFirst"));
    assert!(!root.join("etc/upgraded.marker").exists());

    global.resume = true;
    let mut out2 = Vec::new();
    let final_state = apply_spec_with_deps(spec_path.to_str().expect("utf8"), &global, &deps, &mut out2)
        .expect("resumed run completes");

    assert_eq!(final_state.status, RunStatus::Completed);
    assert!(final_state.has_flag("reinstall_fatx"));
    assert_eq!(
        fs::read_to_string(root.join("etc/upgraded.marker")).expect("marker"),
        "done\n"
    );

    let calls = runner.calls.lock().expect("lock");
    let pacman_calls: Vec<&Vec<String>> = calls
        .iter()
        .filter(|c| !c.args.iter().any(|a| a == "--version"))
        .map(|c| &c.args)
        .collect();
    assert_eq!(pacman_calls.len(), 3);
    assert!(pacman_calls[0].contains(&"fatx".to_owned()) && pacman_calls[0].contains(&"-R".to_owned()));
    assert!(pacman_calls[1].contains(&"manjaro-keyring".to_owned()));
    assert!(pacman_calls[2].contains(&"fatx".to_owned()) && pacman_calls[2].contains(&"-S".to_owned()));
}

#[test]
fn dry_run_does_not_mutate_filesystem_or_invoke_package_commands() {
    let dir = TempDir::new("dry-run");
    let root = dir.0.join("rootfs");
    seed_root(&root);
    let spec_path = dir.0.join("upgrade.yml");
    fs::write(&spec_path, MULTI_PHASE_SPEC).expect("write spec");

    let runner = MockRunner::ok();
    let client = HttpClient::with_defaults();
    let deps = EngineDeps {
        runner: &runner,
        probe: &MockProbe,
        client: &client,
        is_root_override: Some(false),
        systemd_running_override: Some(false),
    };
    let mut global = make_global(&root);
    global.dry_run = true;

    let mut out = Vec::new();
    let err = apply_spec_with_deps(spec_path.to_str().expect("utf8"), &global, &deps, &mut out)
        .expect_err("reboot marker triggers 101 even in dry-run");
    assert_eq!(err.exit_code(), EXIT_REBOOT_REQUIRED);

    let pacman_conf = fs::read_to_string(root.join("etc/pacman.conf")).expect("read pacman.conf");
    assert!(pacman_conf.contains("[community]"));
    assert!(!root.join("var/lib/archupgrade/state.json").exists());
    let non_version_calls = runner
        .calls
        .lock()
        .expect("lock")
        .iter()
        .filter(|c| !c.args.iter().any(|a| a == "--version"))
        .count();
    assert_eq!(non_version_calls, 0);
}

#[test]
fn resumes_cleanly_after_simulated_mid_upgrade_failure() {
    let dir = TempDir::new("crash-resume");
    let root = dir.0.join("rootfs");
    seed_root(&root);
    let spec_path = dir.0.join("upgrade.yml");
    let spec = r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "first"
      actions:
        - set_flag: "keep_me"
        - file_write:
            path: "/etc/phase1.txt"
            content: "ok\n"
    - name: "second"
      actions:
        - package_install:
            backend: pacman
            packages:
              - "flaky-pkg"
"#;
    fs::write(&spec_path, spec).expect("write spec");

    let failing = MockRunner::failing_when_arg_contains("flaky-pkg");
    let client = HttpClient::with_defaults();
    let deps_fail = EngineDeps {
        runner: &failing,
        probe: &MockProbe,
        client: &client,
        is_root_override: Some(true),
        systemd_running_override: Some(false),
    };
    let global = make_global(&root);
    assert!(apply_spec_with_deps(spec_path.to_str().expect("utf8"), &global, &deps_fail, Vec::new()).is_err());

    let ok_runner = MockRunner::ok();
    let deps_ok = EngineDeps {
        runner: &ok_runner,
        probe: &MockProbe,
        client: &client,
        is_root_override: Some(true),
        systemd_running_override: Some(false),
    };
    let final_state = apply_spec_with_deps(spec_path.to_str().expect("utf8"), &global, &deps_ok, Vec::new())
        .expect("resume succeeds");
    assert_eq!(final_state.status, RunStatus::Completed);
    assert!(final_state.has_flag("keep_me"));
    assert_eq!(final_state.completed_phases.len(), 2);
}

#[test]
fn finalize_cleans_used_caches_and_verify_flags_pending_updates_with_exit_4() {
    let dir = TempDir::new("finalize-verify");
    let root = dir.0.join("rootfs");
    seed_root(&root);
    let spec_path = dir.0.join("verify.yml");
    let spec = r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "pkg"
      actions:
        - package_install:
            backend: pacman
            packages:
              - "bash"
finalize:
  file_write:
    - path: "/etc/finalized"
      content: "yes\n"
  clean-caches: true
  sync: false
  verify:
    pacman_up_to_date: true
    assertions:
      - file_contains:
          path: "/etc/finalized"
          pattern: "yes"
      - file_exists: "/etc/missing-assertion-target"
"#;
    fs::write(&spec_path, spec).expect("write spec");

    let runner = MockRunner::ok();
    runner.extra_responses.lock().expect("lock").extend([
        CommandResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        },
        CommandResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        },
        CommandResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        },
        CommandResult {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        },
        CommandResult {
            exit_code: 0,
            stdout: "https://mirror/core/os/x86_64/bash-5.3-1-x86_64.pkg.tar.zst\n".to_owned(),
            stderr: String::new(),
        },
    ]);

    let client = HttpClient::with_defaults();
    let deps = EngineDeps {
        runner: &runner,
        probe: &MockProbe,
        client: &client,
        is_root_override: Some(true),
        systemd_running_override: Some(false),
    };
    let global = make_global(&root);

    let err = apply_spec_with_deps(spec_path.to_str().expect("utf8"), &global, &deps, Vec::new())
        .expect_err("pending updates and failed assertion must return exit code 4");

    assert_eq!(err.exit_code(), EXIT_PARTIAL_OR_VERIFY);
    let msg = err.to_string();
    assert!(msg.contains("1 pacman package update(s) still pending"), "{msg}");
    assert!(msg.contains("assertion #2 evaluated false"), "{msg}");
    assert_eq!(
        fs::read_to_string(root.join("etc/finalized")).expect("finalized file written"),
        "yes\n"
    );
    let ran_clean = runner
        .calls
        .lock()
        .expect("lock")
        .iter()
        .any(|c| c.args.contains(&"-Scc".to_owned()));
    assert!(ran_clean, "clean-caches must invoke pacman -Scc");
}
