use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use archupgrade::error::{EXIT_PREFLIGHT, EXIT_SELF_UPDATED};
use archupgrade::net::integrity::hash_bytes;
use archupgrade::self_update::{ManifestAsset, ReleaseManifest, current_target_triple};
use archupgrade::spec::schema::HashAlgorithm;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("archupgrade-cli-self-update-{label}-{}-{id}", std::process::id());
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

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_archupgrade")
}

#[test]
fn cli_self_update_check_only_and_live_replacement_exit_100() {
    let dir = TempDir::new("live");
    let copied_bin = dir.0.join("archupgrade");
    fs::copy(bin(), &copied_bin).expect("copy archupgrade binary");

    let replacement = b"#!/bin/sh\necho upgraded\n".to_vec();
    let sha = hash_bytes(&replacement, HashAlgorithm::Sha256);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://{addr}");
    let manifest = serde_json::to_vec(&ReleaseManifest {
        version: "99.0.0".to_owned(),
        assets: BTreeMap::from([(
            current_target_triple().to_owned(),
            ManifestAsset {
                url: format!("{base}/archupgrade-99"),
                sha256: sha,
            },
        )]),
    })
    .expect("serialize manifest");

    let handle = thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let body = if path == "/manifest.json" {
                &manifest
            } else {
                &replacement
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        }
    });

    let check = Command::new(&copied_bin)
        .args([
            "self-update",
            "--check-only",
            "--manifest-url",
            &format!("{base}/manifest.json"),
        ])
        .output()
        .expect("run check-only");
    assert!(check.status.success());
    let check_stdout = String::from_utf8_lossy(&check.stdout);
    assert!(check_stdout.contains("Update available:"));
    assert!(check_stdout.contains("99.0.0"));

    let apply = Command::new(&copied_bin)
        .args(["self-update", "--manifest-url", &format!("{base}/manifest.json")])
        .output()
        .expect("run live self-update");
    handle.join().expect("server thread");

    assert_eq!(apply.status.code(), Some(i32::from(EXIT_SELF_UPDATED)));
    assert_eq!(
        fs::read(&copied_bin).expect("read replaced bin"),
        b"#!/bin/sh\necho upgraded\n"
    );
}

#[test]
fn cli_self_update_rejects_offline_flag() {
    let out = Command::new(bin())
        .args(["--offline", "self-update"])
        .output()
        .expect("run offline self-update");
    assert_eq!(out.status.code(), Some(i32::from(EXIT_PREFLIGHT)));
}
