use std::fs;
use std::path::{Path, PathBuf};

use crate::backends::pacman::PacmanBackend;
use crate::error::AppError;
use crate::net::HttpClient;
use crate::net::integrity::{DownloadOptions, ExpectedHash, download_to_file, verify_file};
use crate::spec::schema::ArchivePackage;

struct DownloadedCleanup(Vec<PathBuf>);

impl Drop for DownloadedCleanup {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

pub struct ArchiveBackend<'a> {
    pacman: &'a PacmanBackend<'a>,
    client: &'a HttpClient,
    temp_dir: PathBuf,
    offline: bool,
}

impl<'a> ArchiveBackend<'a> {
    #[must_use]
    pub fn new(
        pacman: &'a PacmanBackend<'a>,
        client: &'a HttpClient,
        temp_dir: impl Into<PathBuf>,
        offline: bool,
    ) -> Self {
        Self {
            pacman,
            client,
            temp_dir: temp_dir.into(),
            offline,
        }
    }

    pub fn install_archives(&self, archives: &[ArchivePackage]) -> Result<(), AppError> {
        if archives.is_empty() {
            return Ok(());
        }

        let cache_dir = self.temp_dir.join("archives");
        let mut verified_paths = Vec::with_capacity(archives.len());
        let mut cleanup = DownloadedCleanup(Vec::new());

        for (idx, pkg) in archives.iter().enumerate() {
            let expected = ExpectedHash::new(pkg.hash_algorithm, &pkg.hash);

            if let Some(raw_local) = pkg.url.strip_prefix("file://") {
                let local_path = PathBuf::from(raw_local);
                verify_file(&local_path, &expected)?;
                verified_paths.push(local_path);
                continue;
            }

            if !pkg.url.starts_with("https://") && !pkg.url.starts_with("http://") {
                return Err(AppError::SpecValidation(format!(
                    "unsupported archive url '{}' for package '{}'",
                    pkg.url, pkg.name
                )));
            }

            if self.offline {
                return Err(AppError::Preflight(format!(
                    "cannot download remote archive '{}' for '{}' while --offline is enabled",
                    pkg.url, pkg.name
                )));
            }

            fs::create_dir_all(&cache_dir).map_err(|err| AppError::io(&cache_dir, err))?;
            let filename = safe_archive_filename(&pkg.url, &pkg.name, idx);
            let dest = cache_dir.join(filename);

            let opts = DownloadOptions {
                expected_hash: Some(expected),
                continue_download: false,
                verification_retries: self.client.config().retries,
                speed_limit: None,
            };
            download_to_file(self.client, &pkg.url, &dest, &opts)?;
            cleanup.0.push(dest.clone());
            verified_paths.push(dest);
        }

        self.pacman.install_local_archives(&verified_paths)
    }
}

fn safe_archive_filename(url: &str, pkg_name: &str, idx: usize) -> String {
    let stripped = url.split('#').next().unwrap_or(url).split('?').next().unwrap_or(url);
    let candidate = stripped.rsplit('/').next().unwrap_or("");
    let clean = Path::new(candidate)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..");
    match clean {
        Some(name) => format!("{idx}-{name}"),
        None => format!("{idx}-{pkg_name}.pkg.tar.zst"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::backends::{CommandResult, CommandRunner, CommandSpec};
    use crate::error::EXIT_PREFLIGHT;
    use crate::net::HttpConfig;
    use crate::net::integrity::hash_bytes;
    use crate::spec::schema::HashAlgorithm;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-arch-{label}-{}-{id}", std::process::id());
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

    struct RecordingRunner {
        calls: Mutex<Vec<CommandSpec>>,
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
            self.calls.lock().expect("lock").push(spec.clone());
            Ok(CommandResult {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn fast_client() -> HttpClient {
        HttpClient::new(HttpConfig {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            retries: 0,
            retry_delay: Duration::from_millis(5),
            user_agent: "archupgrade-test".to_owned(),
        })
    }

    #[test]
    fn installs_verified_remote_and_local_archives_in_one_batch() {
        let remote_payload = b"remote-pkg-tar-zst";
        let remote_sha = hash_bytes(remote_payload, HashAlgorithm::Sha256);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", remote_payload.len());
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(remote_payload);
        });

        let dir = TempDir::new("batch");
        let local_pkg = dir.0.join("local.pkg.tar.zst");
        let local_payload = b"local-pkg-tar-zst";
        fs::write(&local_pkg, local_payload).expect("write local pkg");
        let local_sha = hash_bytes(local_payload, HashAlgorithm::Sha256);

        let runner = RecordingRunner {
            calls: Mutex::new(Vec::new()),
        };
        let pacman = PacmanBackend::new(&runner, "/usr/bin/pacman-static", "/");
        let client = fast_client();
        let archive_backend = ArchiveBackend::new(&pacman, &client, dir.0.join("tmp"), false);

        archive_backend
            .install_archives(&[
                ArchivePackage {
                    name: "remote-a".into(),
                    url: format!("http://{addr}/remote-a.pkg.tar.zst"),
                    hash: remote_sha,
                    hash_algorithm: HashAlgorithm::Sha256,
                },
                ArchivePackage {
                    name: "local-b".into(),
                    url: format!("file://{}", local_pkg.display()),
                    hash: local_sha,
                    hash_algorithm: HashAlgorithm::Sha256,
                },
            ])
            .expect("batch archive install succeeds");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args[0], "-U");
        assert_eq!(calls[0].args[1], "--noconfirm");
        assert_eq!(calls[0].args.len(), 4);
        assert!(!dir.0.join("tmp/archives/0-remote-a.pkg.tar.zst").exists());
        handle.join().expect("server joins");
    }

    #[test]
    fn rejects_remote_archive_when_offline() {
        let dir = TempDir::new("offline");
        let runner = RecordingRunner {
            calls: Mutex::new(Vec::new()),
        };
        let pacman = PacmanBackend::new(&runner, "/usr/bin/pacman-static", "/");
        let client = fast_client();
        let archive_backend = ArchiveBackend::new(&pacman, &client, &dir.0, true);

        let err = archive_backend
            .install_archives(&[ArchivePackage {
                name: "pkg".into(),
                url: "https://example.org/pkg.pkg.tar.zst".into(),
                hash: "a".repeat(64),
                hash_algorithm: HashAlgorithm::Sha256,
            }])
            .expect_err("offline remote archive must fail");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);
        assert!(runner.calls.lock().expect("lock").is_empty());
    }
}
