use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use archupgrade::error::{EXIT_FATAL, EXIT_OK, EXIT_PREFLIGHT};
use archupgrade::net::integrity::hash_bytes;
use archupgrade::spec::schema::HashAlgorithm;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("archupgrade-dl-{label}-{}-{id}", std::process::id());
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join("tmp").join(&name);
            if std::fs::create_dir_all(&dir).is_ok() {
                return Self(dir);
            }
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(&name);
        std::fs::create_dir_all(&dir).expect("create fallback temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_archupgrade")
}

fn spawn_file_server(body: &'static [u8], requests: usize) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn download_streams_to_stdout_when_no_output_flag() {
    let payload = b"Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch\n";
    let (base, handle) = spawn_file_server(payload, 1);

    let output = Command::new(bin_path())
        .args(["download", "--retry", "0", &format!("{base}/mirrorlist")])
        .output()
        .expect("run download");

    assert_eq!(output.status.code(), Some(i32::from(EXIT_OK)));
    assert_eq!(output.stdout, payload);
    handle.join().expect("server exits");
}

#[test]
fn download_supports_xfercommand_flags_and_sha256_verification() {
    let payload = b"fake-pacman-pkg-archive-bytes";
    let sha = hash_bytes(payload, HashAlgorithm::Sha256);
    let (base, handle) = spawn_file_server(payload, 1);
    let dir = TempDir::new("xfer");
    let out_file = dir.0.join("pkg.tar.zst");

    let output = Command::new(bin_path())
        .args([
            "download",
            "--connect-timeout",
            "5",
            "--retry",
            "1",
            "--retry-delay",
            "0",
            "--sha256",
            &sha,
            "-o",
            out_file.to_str().expect("utf8 path"),
            &format!("{base}/pkg.tar.zst"),
        ])
        .output()
        .expect("run download");

    assert_eq!(output.status.code(), Some(i32::from(EXIT_OK)));
    assert_eq!(std::fs::read(&out_file).expect("read output"), payload);
    handle.join().expect("server exits");
}

#[test]
fn download_infers_filename_with_output_dir() {
    let payload = b"mirrorlist-content";
    let (base, handle) = spawn_file_server(payload, 1);
    let dir = TempDir::new("outdir");

    let output = Command::new(bin_path())
        .args([
            "download",
            "--retry",
            "0",
            "--output-dir",
            dir.0.to_str().expect("utf8 dir"),
            &format!("{base}/files/arch-mact2-mirrorlist?ref=main"),
        ])
        .output()
        .expect("run download");

    assert_eq!(output.status.code(), Some(i32::from(EXIT_OK)));
    assert_eq!(
        std::fs::read(dir.0.join("arch-mact2-mirrorlist")).expect("read inferred file"),
        payload
    );
    handle.join().expect("server exits");
}

#[test]
fn download_rejects_bad_checksum_and_offline_mode() {
    let payload = b"tampered-bytes";
    let (base, handle) = spawn_file_server(payload, 1);
    let dir = TempDir::new("badsha");
    let out_file = dir.0.join("tampered.bin");

    let bad = Command::new(bin_path())
        .args([
            "download",
            "--retry",
            "0",
            "--sha256",
            &"f".repeat(64),
            "-o",
            out_file.to_str().expect("utf8 path"),
            &format!("{base}/tampered.bin"),
        ])
        .output()
        .expect("run download");
    assert_eq!(bad.status.code(), Some(i32::from(EXIT_FATAL)));
    assert!(!out_file.exists());
    handle.join().expect("server exits");

    let offline = Command::new(bin_path())
        .args(["--offline", "download", "https://example.org/file"])
        .output()
        .expect("run offline download");
    assert_eq!(offline.status.code(), Some(i32::from(EXIT_PREFLIGHT)));
}

#[test]
fn download_aborts_immediately_when_below_speed_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
        }
        let header = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n";
        let _ = stream.write_all(header.as_bytes());
        for _ in 0..8 {
            if stream.write_all(b"slow").is_err() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(400));
        }
    });

    let dir = TempDir::new("slow");
    let out_file = dir.0.join("slow.pkg.tar.zst");
    let output = Command::new(bin_path())
        .args([
            "download",
            "--retry",
            "5",
            "--retry-delay",
            "0",
            "--speed-limit",
            "10000",
            "--speed-time",
            "1",
            "-o",
            out_file.to_str().expect("utf8 path"),
            &format!("http://{addr}/slow.pkg.tar.zst"),
        ])
        .output()
        .expect("run slow download");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(i32::from(EXIT_FATAL)));
    assert!(stderr.contains("download speed below"), "stderr: {stderr}");
    assert!(!out_file.exists());
    handle.join().expect("server exits");
}
