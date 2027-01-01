use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use semver::Version;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::cli::SelfUpdateArgs;
use crate::error::AppError;
use crate::net::HttpClient;
use crate::net::integrity::{DownloadOptions, ExpectedHash, download_to_file};
use crate::spec::schema::HashAlgorithm;

pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/winesapOS/archupgrade-rs/releases/latest/download/manifest.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    pub assets: BTreeMap<String, ManifestAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAsset {
    pub url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfUpdateRequest<'a> {
    pub manifest_url: &'a str,
    pub current_version: &'a str,
    pub target_triple: &'a str,
    pub target_bin: &'a Path,
    pub check_only: bool,
    pub offline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelfUpdateOutcome {
    UpToDate {
        current: Version,
        latest: Version,
    },
    UpdateAvailable {
        current: Version,
        latest: Version,
        asset: ManifestAsset,
    },
    Updated {
        from: Version,
        to: Version,
    },
}

#[must_use]
pub fn current_target_triple() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64-unknown-linux-musl",
        "aarch64" => "aarch64-unknown-linux-musl",
        other => other,
    }
}

pub fn run_self_update_cli(args: &SelfUpdateArgs, offline: bool) -> Result<(), AppError> {
    let manifest_url = args.manifest_url.as_deref().unwrap_or(DEFAULT_MANIFEST_URL);
    let current_exe = std::env::current_exe().map_err(|err| AppError::io("current_exe", err))?;
    let client = HttpClient::with_defaults();

    let req = SelfUpdateRequest {
        manifest_url,
        current_version: crate::version(),
        target_triple: current_target_triple(),
        target_bin: &current_exe,
        check_only: args.check_only,
        offline,
    };

    match perform_self_update(&client, &req)? {
        SelfUpdateOutcome::UpToDate { current, latest } => {
            println!("archupgrade {current} is up to date (latest: {latest})");
            Ok(())
        }
        SelfUpdateOutcome::UpdateAvailable { current, latest, .. } => {
            println!("Update available: {current} -> {latest}");
            Ok(())
        }
        SelfUpdateOutcome::Updated { from, to } => {
            println!("Updated archupgrade from {from} to {to}");
            if args.auto_reexec {
                return reexec_current_command(&current_exe);
            }
            Err(AppError::SelfUpdated)
        }
    }
}

pub fn perform_self_update(client: &HttpClient, req: &SelfUpdateRequest<'_>) -> Result<SelfUpdateOutcome, AppError> {
    if req.offline {
        return Err(AppError::Preflight(
            "cannot run self-update while --offline is enabled".to_owned(),
        ));
    }

    let current = parse_version(req.current_version)?;
    let raw_manifest = client.get_text(req.manifest_url)?;
    let manifest: ReleaseManifest = serde_json::from_str(&raw_manifest).map_err(|err| {
        AppError::network(
            req.manifest_url,
            format!("failed parsing self-update manifest JSON: {err}"),
        )
    })?;
    let latest = parse_version(&manifest.version)?;

    if latest <= current {
        info!(%current, %latest, "archupgrade binary is already up to date");
        return Ok(SelfUpdateOutcome::UpToDate { current, latest });
    }

    let asset = select_asset(&manifest, req.target_triple)?.clone();
    validate_sha256_hex(&asset.sha256, req.manifest_url)?;

    if req.check_only {
        return Ok(SelfUpdateOutcome::UpdateAvailable { current, latest, asset });
    }

    let staged = sibling_path(req.target_bin, &format!(".new.{}", std::process::id()));
    let download_opts = DownloadOptions {
        expected_hash: Some(ExpectedHash::new(HashAlgorithm::Sha256, &asset.sha256)),
        continue_download: false,
        verification_retries: 2,
        speed_limit: None,
    };
    if let Err(err) = download_to_file(client, &asset.url, &staged, &download_opts) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    let desired_mode = fs::metadata(req.target_bin)
        .map(|meta| meta.permissions().mode() | 0o111)
        .unwrap_or(0o755);
    if let Err(err) = fs::set_permissions(&staged, fs::Permissions::from_mode(desired_mode)) {
        let _ = fs::remove_file(&staged);
        return Err(AppError::io(&staged, err));
    }

    atomic_replace_binary(req.target_bin, &staged)?;
    info!(from = %current, to = %latest, target = %req.target_bin.display(), "self-update applied");
    Ok(SelfUpdateOutcome::Updated {
        from: current,
        to: latest,
    })
}

pub fn atomic_replace_binary(target_bin: &Path, staged_path: &Path) -> Result<(), AppError> {
    let backup_path = sibling_path(target_bin, ".bak");
    if let Err(err) = fs::remove_file(&backup_path) {
        if err.kind() != ErrorKind::NotFound {
            return Err(AppError::io(&backup_path, err));
        }
    }

    let had_existing = target_bin.exists();
    if had_existing {
        fs::rename(target_bin, &backup_path).map_err(|err| AppError::io(target_bin, err))?;
    }

    if let Err(err) = fs::rename(staged_path, target_bin) {
        if had_existing {
            let _ = fs::rename(&backup_path, target_bin);
        }
        let _ = fs::remove_file(staged_path);
        return Err(AppError::io(target_bin, err));
    }

    if had_existing {
        let _ = fs::remove_file(&backup_path);
    }
    Ok(())
}

fn select_asset<'a>(manifest: &'a ReleaseManifest, target_triple: &str) -> Result<&'a ManifestAsset, AppError> {
    if let Some(asset) = manifest.assets.get(target_triple) {
        return Ok(asset);
    }
    if let Some(asset) = manifest.assets.get(std::env::consts::ARCH) {
        return Ok(asset);
    }
    Err(AppError::Preflight(format!(
        "self-update manifest has no asset for target '{target_triple}'"
    )))
}

fn parse_version(raw: &str) -> Result<Version, AppError> {
    let normalized = raw.trim().trim_start_matches('v');
    Version::parse(normalized)
        .map_err(|err| AppError::SpecValidation(format!("invalid version '{raw}' in self-update: {err}")))
}

fn validate_sha256_hex(hex: &str, origin: &str) -> Result<(), AppError> {
    let trimmed = hex.trim();
    let valid = trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(AppError::network(
            origin,
            format!("invalid sha256 digest '{hex}' in self-update manifest"),
        ));
    }
    Ok(())
}

fn sibling_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn reexec_current_command(exe: &Path) -> Result<(), AppError> {
    let err = Command::new(exe).args(std::env::args_os().skip(1)).exec();
    Err(AppError::io(exe, err))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::error::EXIT_PREFLIGHT;
    use crate::net::HttpConfig;
    use crate::net::integrity::hash_bytes;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-self-update-{label}-{}-{id}", std::process::id());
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

    fn spawn_server(routes: Vec<(String, Vec<u8>)>, requests: usize) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            for _ in 0..requests {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                if let Some((_, body)) = routes.iter().find(|(p, _)| p == path) {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                }
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn test_client() -> HttpClient {
        HttpClient::new(HttpConfig {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            retries: 0,
            retry_delay: Duration::from_millis(10),
            ..HttpConfig::default()
        })
    }

    #[test]
    fn reports_up_to_date_when_remote_version_is_not_newer() {
        let dir = TempDir::new("uptodate");
        let bin = dir.0.join("archupgrade");
        fs::write(&bin, b"v0.2.0-bin").expect("write bin");

        let manifest = r#"{"version":"v0.2.0","assets":{}}"#.as_bytes().to_vec();
        let (base, handle) = spawn_server(vec![("/manifest.json".to_owned(), manifest)], 1);

        let outcome = perform_self_update(
            &test_client(),
            &SelfUpdateRequest {
                manifest_url: &format!("{base}/manifest.json"),
                current_version: "0.2.0",
                target_triple: "x86_64-unknown-linux-musl",
                target_bin: &bin,
                check_only: false,
                offline: false,
            },
        )
        .expect("up to date should succeed");

        handle.join().expect("server thread");
        assert!(matches!(outcome, SelfUpdateOutcome::UpToDate { .. }));
        assert_eq!(fs::read(&bin).expect("read bin"), b"v0.2.0-bin");
    }

    #[test]
    fn downloads_verifies_and_atomically_replaces_binary() {
        let dir = TempDir::new("valid");
        let bin = dir.0.join("archupgrade");
        fs::write(&bin, b"old-binary").expect("write old bin");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod");

        let new_bytes = b"new-verified-static-binary".to_vec();
        let sha = hash_bytes(&new_bytes, HashAlgorithm::Sha256);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let manifest = serde_json::to_vec(&ReleaseManifest {
            version: "0.3.0".to_owned(),
            assets: BTreeMap::from([(
                "x86_64-unknown-linux-musl".to_owned(),
                ManifestAsset {
                    url: format!("{base}/archupgrade-new"),
                    sha256: sha,
                },
            )]),
        })
        .expect("serialize manifest");

        let handle = thread::spawn(move || {
            for _ in 0..2 {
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
                    &new_bytes
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let outcome = perform_self_update(
            &test_client(),
            &SelfUpdateRequest {
                manifest_url: &format!("{base}/manifest.json"),
                current_version: "0.2.0",
                target_triple: "x86_64-unknown-linux-musl",
                target_bin: &bin,
                check_only: false,
                offline: false,
            },
        )
        .expect("valid update should succeed");

        handle.join().expect("server thread");
        assert!(matches!(outcome, SelfUpdateOutcome::Updated { .. }));
        assert_eq!(fs::read(&bin).expect("read new bin"), b"new-verified-static-binary");
        assert_eq!(fs::metadata(&bin).expect("meta").permissions().mode() & 0o777, 0o755);
        assert!(!sibling_path(&bin, ".bak").exists());
    }

    #[test]
    fn rejects_bad_hash_and_preserves_existing_binary() {
        let dir = TempDir::new("badhash");
        let bin = dir.0.join("archupgrade");
        fs::write(&bin, b"original-good-binary").expect("write bin");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let manifest = serde_json::to_vec(&ReleaseManifest {
            version: "0.9.0".to_owned(),
            assets: BTreeMap::from([(
                "x86_64-unknown-linux-musl".to_owned(),
                ManifestAsset {
                    url: format!("{base}/corrupt"),
                    sha256: "a".repeat(64),
                },
            )]),
        })
        .expect("serialize manifest");

        let handle = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body: &[u8] = if path == "/manifest.json" {
                    &manifest
                } else {
                    b"tampered-binary"
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let err = perform_self_update(
            &test_client(),
            &SelfUpdateRequest {
                manifest_url: &format!("{base}/manifest.json"),
                current_version: "0.2.0",
                target_triple: "x86_64-unknown-linux-musl",
                target_bin: &bin,
                check_only: false,
                offline: false,
            },
        )
        .expect_err("bad hash must fail");

        handle.join().expect("server thread");
        assert!(err.to_string().contains("checksum mismatch"));
        assert_eq!(fs::read(&bin).expect("original preserved"), b"original-good-binary");
    }

    #[test]
    fn rolls_back_original_binary_when_staged_swap_fails() {
        let dir = TempDir::new("rollback");
        let bin = dir.0.join("archupgrade");
        fs::write(&bin, b"stable-v1").expect("write original");
        let missing_staged = dir.0.join("nonexistent-staged-binary");

        let err = atomic_replace_binary(&bin, &missing_staged).expect_err("missing staged must fail");
        assert!(err.to_string().contains("filesystem error"));
        assert_eq!(fs::read(&bin).expect("rolled back original"), b"stable-v1");
        assert!(!sibling_path(&bin, ".bak").exists());
    }

    #[test]
    fn rejects_self_update_when_offline() {
        let dir = TempDir::new("offline");
        let bin = dir.0.join("archupgrade");
        let err = perform_self_update(
            &test_client(),
            &SelfUpdateRequest {
                manifest_url: DEFAULT_MANIFEST_URL,
                current_version: "0.1.0",
                target_triple: "x86_64-unknown-linux-musl",
                target_bin: &bin,
                check_only: true,
                offline: true,
            },
        )
        .expect_err("offline must fail");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);
    }
}
