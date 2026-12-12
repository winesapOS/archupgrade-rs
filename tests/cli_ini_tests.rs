use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use archupgrade::error::{EXIT_OK, EXIT_USAGE_OR_SPEC};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("archupgrade-ini-{label}-{}-{id}", std::process::id());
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
fn ini_cli_supports_full_crudini_and_pacman_workflow() {
    let dir = TempDir::new("pacman");
    let conf = dir.0.join("pacman.conf");
    let pacman_seed = "\
[options]
SigLevel = Optional

[core]
Include = /etc/pacman.d/mirrorlist

[community]
Include = /etc/pacman.d/mirrorlist

[holo]
Server = https://old
";
    std::fs::write(&conf, pacman_seed).expect("write pacman.conf");
    let path_str = conf.to_str().expect("utf8");

    let run = |args: &[&str]| {
        let out = Command::new(bin()).args(args).output().expect("run ini");
        assert_eq!(
            out.status.code(),
            Some(i32::from(EXIT_OK)),
            "args={args:?} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    run(&["ini", "del", path_str, "community"]);
    run(&["ini", "rename-section", path_str, "holo", "holo-rel"]);
    run(&[
        "ini",
        "ensure-section",
        path_str,
        "winesapos-rolling",
        "--before",
        "core",
    ]);
    run(&[
        "ini",
        "set",
        path_str,
        "winesapos-rolling",
        "Server",
        "https://winesapos.lukeshort.cloud/repo/$repo/$arch",
    ]);

    let server = run(&["ini", "get", path_str, "winesapos-rolling", "Server"]);
    assert_eq!(server.trim(), "https://winesapos.lukeshort.cloud/repo/$repo/$arch");

    let sections = run(&["ini", "get", path_str, ""]);
    let section_list: Vec<&str> = sections.lines().collect();
    assert_eq!(section_list, vec!["options", "winesapos-rolling", "core", "holo-rel"]);

    let missing = Command::new(bin())
        .args(["ini", "get", path_str, "core", "NoSuchKey"])
        .output()
        .expect("run ini get missing");
    assert_eq!(missing.status.code(), Some(i32::from(EXIT_USAGE_OR_SPEC)));
}

#[test]
fn ini_cli_edits_sectionless_grub_without_spaces() {
    let dir = TempDir::new("grub");
    let grub = dir.0.join("grub");
    std::fs::write(&grub, "GRUB_DEFAULT=0\n").expect("write grub");
    let path_str = grub.to_str().expect("utf8");

    let out = Command::new(bin())
        .args([
            "ini",
            "set",
            path_str,
            "",
            "GRUB_GFXMODE",
            "1280x720,auto",
            "--no-spaces",
        ])
        .output()
        .expect("run ini set grub");
    assert_eq!(out.status.code(), Some(i32::from(EXIT_OK)));

    let content = std::fs::read_to_string(&grub).expect("read grub");
    assert!(content.contains("GRUB_GFXMODE=1280x720,auto\n"));
}
