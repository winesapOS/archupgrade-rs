use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256, Sha512};
use tracing::warn;

use crate::error::AppError;
use crate::net::HttpClient;
use crate::spec::schema::HashAlgorithm;

const BUFFER_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedHash {
    pub algorithm: HashAlgorithm,
    pub hex: String,
}

impl ExpectedHash {
    #[must_use]
    pub fn new(algorithm: HashAlgorithm, hex: impl Into<String>) -> Self {
        Self {
            algorithm,
            hex: hex.into().trim().to_ascii_lowercase(),
        }
    }
}

pub enum StreamingHasher {
    Sha256(Sha256),
    Sha512(Sha512),
    Blake3(Box<blake3::Hasher>),
}

impl StreamingHasher {
    #[must_use]
    pub fn new(algorithm: HashAlgorithm) -> Self {
        match algorithm {
            HashAlgorithm::Sha256 => Self::Sha256(Sha256::new()),
            HashAlgorithm::Sha512 => Self::Sha512(Sha512::new()),
            HashAlgorithm::Blake3 => Self::Blake3(Box::new(blake3::Hasher::new())),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(bytes),
            Self::Sha512(h) => h.update(bytes),
            Self::Blake3(h) => {
                h.update(bytes);
            }
        }
    }

    #[must_use]
    pub fn finalize_hex(self) -> String {
        match self {
            Self::Sha256(h) => encode_hex(&h.finalize()),
            Self::Sha512(h) => encode_hex(&h.finalize()),
            Self::Blake3(h) => h.finalize().to_hex().to_string(),
        }
    }
}

#[must_use]
pub fn hash_bytes(bytes: &[u8], algorithm: HashAlgorithm) -> String {
    let mut hasher = StreamingHasher::new(algorithm);
    hasher.update(bytes);
    hasher.finalize_hex()
}

pub fn hash_file(path: &Path, algorithm: HashAlgorithm) -> Result<String, AppError> {
    let file = File::open(path).map_err(|err| AppError::io(path, err))?;
    let mut reader = BufReader::with_capacity(BUFFER_SIZE, file);
    let mut hasher = StreamingHasher::new(algorithm);
    let mut buf = [0u8; BUFFER_SIZE];

    loop {
        let n = reader.read(&mut buf).map_err(|err| AppError::io(path, err))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    Ok(hasher.finalize_hex())
}

pub fn verify_file(path: &Path, expected: &ExpectedHash) -> Result<(), AppError> {
    let actual = hash_file(path, expected.algorithm)?;
    if actual != expected.hex {
        return Err(AppError::network(
            path.display().to_string(),
            format!(
                "checksum mismatch ({:?}): expected {}, got {}",
                expected.algorithm, expected.hex, actual
            ),
        ));
    }
    Ok(())
}

pub const SPEED_LIMIT_ERROR_PREFIX: &str = "download speed below ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeedLimit {
    pub min_bytes_per_sec: u64,
    pub duration: Duration,
}

impl SpeedLimit {
    #[must_use]
    pub const fn enabled(self) -> bool {
        self.min_bytes_per_sec > 0 && !self.duration.is_zero()
    }
}

struct SpeedMonitor {
    limit: Option<SpeedLimit>,
    window_start: Instant,
    window_bytes: u64,
    below_since: Option<Instant>,
}

impl SpeedMonitor {
    fn new(limit: Option<SpeedLimit>) -> Self {
        Self {
            limit: limit.filter(|l| l.enabled()),
            window_start: Instant::now(),
            window_bytes: 0,
            below_since: None,
        }
    }

    fn record(&mut self, url: &str, bytes_read: usize) -> Result<(), AppError> {
        let Some(limit) = self.limit else {
            return Ok(());
        };
        self.window_bytes = self.window_bytes.saturating_add(bytes_read as u64);
        let now = Instant::now();
        let elapsed = now.duration_since(self.window_start);
        if elapsed < Duration::from_secs(1) {
            return Ok(());
        }
        let elapsed_ms = elapsed.as_millis().max(1);
        let rate = (u128::from(self.window_bytes) * 1000) / elapsed_ms;
        if rate < u128::from(limit.min_bytes_per_sec) {
            let since = *self.below_since.get_or_insert(self.window_start);
            if now.duration_since(since) >= limit.duration {
                return Err(AppError::network(
                    url,
                    format!(
                        "{SPEED_LIMIT_ERROR_PREFIX}{} B/s for {}s (measured {rate} B/s)",
                        limit.min_bytes_per_sec,
                        limit.duration.as_secs()
                    ),
                ));
            }
        } else {
            self.below_since = None;
        }
        self.window_start = now;
        self.window_bytes = 0;
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct DownloadOptions {
    pub expected_hash: Option<ExpectedHash>,
    pub continue_download: bool,
    pub verification_retries: u32,
    pub speed_limit: Option<SpeedLimit>,
}

pub fn download_to_file(client: &HttpClient, url: &str, dest: &Path, opts: &DownloadOptions) -> Result<u64, AppError> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| AppError::io(parent, err))?;
        }
    }

    let part_path = temp_part_path(dest);
    let total_attempts = opts.verification_retries.saturating_add(1);
    let mut last_err: Option<AppError> = None;

    for attempt in 1..=total_attempts {
        let resume_offset = if opts.continue_download && attempt == 1 {
            std::fs::metadata(&part_path).map(|m| m.len()).ok().filter(|&n| n > 0)
        } else {
            None
        };

        let result = fetch_into_part(client, url, &part_path, resume_offset, opts.speed_limit);
        let bytes_total = match result {
            Ok(n) => n,
            Err(err) => {
                if attempt == total_attempts || is_non_retryable_http_error(&err) || is_speed_limit_error(&err) {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(err);
                }
                warn!(url, attempt, total_attempts, error = %err, "download stream failed; retrying");
                last_err = Some(err);
                continue;
            }
        };

        if let Some(expected) = &opts.expected_hash {
            if let Err(err) = verify_file(&part_path, expected) {
                let _ = std::fs::remove_file(&part_path);
                if attempt == total_attempts {
                    return Err(err);
                }
                warn!(
                    url,
                    attempt,
                    total_attempts,
                    error = %err,
                    "downloaded file failed integrity verification; deleted and retrying"
                );
                last_err = Some(err);
                continue;
            }
        }

        std::fs::rename(&part_path, dest).map_err(|err| AppError::io(dest, err))?;
        return Ok(bytes_total);
    }

    let _ = std::fs::remove_file(&part_path);
    Err(last_err.unwrap_or_else(|| AppError::network(url, "download failed")))
}

pub fn download_to_writer(
    client: &HttpClient,
    url: &str,
    writer: &mut dyn Write,
    expected_hash: Option<&ExpectedHash>,
) -> Result<u64, AppError> {
    download_to_writer_with_speed_limit(client, url, writer, expected_hash, None)
}

pub fn download_to_writer_with_speed_limit(
    client: &HttpClient,
    url: &str,
    writer: &mut dyn Write,
    expected_hash: Option<&ExpectedHash>,
    speed_limit: Option<SpeedLimit>,
) -> Result<u64, AppError> {
    let mut stream = client.get_stream(url, None)?;
    let mut hasher = expected_hash.map(|e| StreamingHasher::new(e.algorithm));
    let mut monitor = SpeedMonitor::new(speed_limit);
    let mut buf = [0u8; BUFFER_SIZE];
    let mut total = 0u64;

    loop {
        let n = stream
            .reader
            .read(&mut buf)
            .map_err(|err| AppError::network(url, format!("read error: {err}")))?;
        if n == 0 {
            break;
        }
        monitor.record(url, n)?;
        writer
            .write_all(&buf[..n])
            .map_err(|err| AppError::io("<stdout>", err))?;
        if let Some(h) = &mut hasher {
            h.update(&buf[..n]);
        }
        total = total.saturating_add(n as u64);
    }

    writer.flush().map_err(|err| AppError::io("<stdout>", err))?;

    if let (Some(h), Some(expected)) = (hasher, expected_hash) {
        let actual = h.finalize_hex();
        if actual != expected.hex {
            return Err(AppError::network(
                url,
                format!(
                    "checksum mismatch ({:?}): expected {}, got {}",
                    expected.algorithm, expected.hex, actual
                ),
            ));
        }
    }

    Ok(total)
}

fn fetch_into_part(
    client: &HttpClient,
    url: &str,
    part_path: &Path,
    resume_offset: Option<u64>,
    speed_limit: Option<SpeedLimit>,
) -> Result<u64, AppError> {
    let mut stream = client.get_stream(url, resume_offset)?;
    let appending = resume_offset.is_some() && stream.status == 206;

    let file = if appending {
        OpenOptions::new()
            .append(true)
            .open(part_path)
            .map_err(|err| AppError::io(part_path, err))?
    } else {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part_path)
            .map_err(|err| AppError::io(part_path, err))?
    };

    let mut total = if appending { resume_offset.unwrap_or(0) } else { 0 };
    let mut writer = BufWriter::with_capacity(BUFFER_SIZE, file);
    let mut monitor = SpeedMonitor::new(speed_limit);
    let mut buf = [0u8; BUFFER_SIZE];

    loop {
        let n = stream
            .reader
            .read(&mut buf)
            .map_err(|err| AppError::network(url, format!("read error: {err}")))?;
        if n == 0 {
            break;
        }
        monitor.record(url, n)?;
        writer
            .write_all(&buf[..n])
            .map_err(|err| AppError::io(part_path, err))?;
        total = total.saturating_add(n as u64);
    }

    writer.flush().map_err(|err| AppError::io(part_path, err))?;
    writer
        .into_inner()
        .map_err(|err| AppError::io(part_path, err.into_error()))?
        .sync_all()
        .map_err(|err| AppError::io(part_path, err))?;

    Ok(total)
}

#[must_use]
pub fn is_speed_limit_error(err: &AppError) -> bool {
    matches!(err, AppError::Network { message, .. } if message.starts_with(SPEED_LIMIT_ERROR_PREFIX))
}

#[must_use]
pub fn is_non_retryable_http_error(err: &AppError) -> bool {
    let AppError::Network { message, .. } = err else {
        return false;
    };
    let Some(code_str) = message.strip_prefix("http status ") else {
        return false;
    };
    let Ok(status) = code_str.trim().parse::<u16>() else {
        return false;
    };
    (400..500).contains(&status) && status != 408 && status != 429
}

fn temp_part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".archupgrade.part");
    PathBuf::from(os)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::net::HttpConfig;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-net-{label}-{}-{id}", std::process::id());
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

    fn fast_client() -> HttpClient {
        HttpClient::new(HttpConfig {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            retries: 0,
            retry_delay: Duration::from_millis(5),
            user_agent: "archupgrade-test".to_owned(),
        })
    }

    fn spawn_server<F>(requests: usize, handler: F) -> (String, thread::JoinHandle<()>)
    where
        F: Fn(usize, &[(String, String)]) -> Vec<u8> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            for seq in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let mut headers = Vec::new();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
                    }
                }
                let resp = handler(seq, &headers);
                let _ = stream.write_all(&resp);
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn computes_sha256_sha512_and_blake3_digests() {
        assert_eq!(hash_bytes(b"archupgrade", HashAlgorithm::Sha256).len(), 64);
        assert_eq!(hash_bytes(b"archupgrade", HashAlgorithm::Sha512).len(), 128);
        assert_eq!(hash_bytes(b"archupgrade", HashAlgorithm::Blake3).len(), 64);
    }

    #[test]
    fn downloads_resumes_with_range_and_verifies_hash() {
        let payload = b"0123456789abcdef";
        let expected = ExpectedHash::new(HashAlgorithm::Sha256, hash_bytes(payload, HashAlgorithm::Sha256));
        let (base, handle) = spawn_server(1, move |_, headers| {
            let range = headers.iter().find(|(k, _)| k == "range").map(|(_, v)| v.as_str());
            assert_eq!(range, Some("bytes=6-"));
            let tail = &payload[6..];
            let mut resp =
                format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\r\n", tail.len()).into_bytes();
            resp.extend_from_slice(tail);
            resp
        });

        let dir = TempDir::new("resume");
        let dest = dir.0.join("pkg.tar.zst");
        let part = temp_part_path(&dest);
        std::fs::write(&part, &payload[..6]).expect("seed partial file");

        let opts = DownloadOptions {
            expected_hash: Some(expected),
            continue_download: true,
            verification_retries: 0,
            speed_limit: None,
        };
        let bytes =
            download_to_file(&fast_client(), &format!("{base}/pkg"), &dest, &opts).expect("resumed download succeeds");

        assert_eq!(bytes, payload.len() as u64);
        assert_eq!(std::fs::read(&dest).expect("read dest"), payload);
        assert!(!part.exists());
        handle.join().expect("server joins");
    }

    #[test]
    fn deletes_corrupt_archive_when_retries_exhausted() {
        let (base, handle) = spawn_server(2, |_, _| {
            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\ncorrupt".to_vec()
        });

        let dir = TempDir::new("corrupt");
        let dest = dir.0.join("bad.pkg.tar.zst");
        let part = temp_part_path(&dest);
        let opts = DownloadOptions {
            expected_hash: Some(ExpectedHash::new(HashAlgorithm::Sha256, "0".repeat(64))),
            continue_download: false,
            verification_retries: 1,
            speed_limit: None,
        };

        let err = download_to_file(&fast_client(), &format!("{base}/bad"), &dest, &opts)
            .expect_err("corrupt download must fail");
        assert!(err.to_string().contains("checksum mismatch"));
        assert!(!dest.exists(), "corrupt file must not be placed at dest");
        assert!(!part.exists(), "corrupt part file must be deleted");
        handle.join().expect("server joins");
    }

    #[test]
    fn does_not_retry_http_404_even_with_verification_retries() {
        let (base, handle) = spawn_server(1, |_, _| {
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()
        });

        let dir = TempDir::new("notfound");
        let dest = dir.0.join("missing.db.sig");
        let opts = DownloadOptions {
            expected_hash: None,
            continue_download: false,
            verification_retries: 5,
            speed_limit: None,
        };

        let err = download_to_file(&fast_client(), &format!("{base}/missing.db.sig"), &dest, &opts)
            .expect_err("404 must fail immediately");
        assert!(err.to_string().contains("http status 404"));
        assert!(!dest.exists());
        handle.join().expect("server handled exactly 1 request");
    }
}
