pub mod integrity;

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Duration;

use tracing::warn;
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::cli::DownloadArgs;
use crate::error::AppError;
use crate::net::integrity::{
    DownloadOptions, ExpectedHash, SpeedLimit, download_to_file, download_to_writer_with_speed_limit,
};
use crate::spec::schema::HashAlgorithm;

pub const DEFAULT_CONNECTIVITY_URL: &str = "https://ping.archlinux.org/";
pub const DEFAULT_CONNECTIVITY_BODY: &str = "This domain is used for connectivity checking";

static CRYPTO_INIT: Once = Once::new();

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub retries: u32,
    pub retry_delay: Duration,
    pub user_agent: String,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(300),
            retries: 3,
            retry_delay: Duration::from_secs(5),
            user_agent: format!("archupgrade/{}", crate::version()),
        }
    }
}

pub struct HttpResponseStream {
    pub status: u16,
    pub content_length: Option<u64>,
    pub reader: Box<dyn Read + Send + 'static>,
}

#[derive(Clone)]
pub struct HttpClient {
    agent: Agent,
    config: HttpConfig,
}

impl HttpClient {
    #[must_use]
    pub fn new(config: HttpConfig) -> Self {
        CRYPTO_INIT.call_once(|| {
            #[expect(deprecated, reason = "ring avoids aws-lc-sys cmake cross-compile dependency")]
            let provider = rustls::crypto::ring::default_provider();
            let _ = provider.install_default();
        });

        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .build();

        let agent_config = Config::builder()
            .tls_config(tls)
            .timeout_connect(Some(config.connect_timeout))
            .timeout_global(Some(config.request_timeout))
            .user_agent(&config.user_agent)
            .http_status_as_error(false)
            .build();

        Self {
            agent: Agent::new_with_config(agent_config),
            config,
        }
    }

    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(HttpConfig::default())
    }

    #[must_use]
    pub const fn config(&self) -> &HttpConfig {
        &self.config
    }

    pub fn get_text(&self, url: &str) -> Result<String, AppError> {
        let mut stream = self.get_stream(url, None)?;
        let mut body = String::new();
        stream
            .reader
            .read_to_string(&mut body)
            .map_err(|err| AppError::network(url, format!("failed reading response body: {err}")))?;
        Ok(body)
    }

    pub fn get_stream(&self, url: &str, range_start: Option<u64>) -> Result<HttpResponseStream, AppError> {
        let total_attempts = self.config.retries.saturating_add(1);
        let mut last_err: Option<AppError> = None;

        for attempt in 1..=total_attempts {
            let mut req = self.agent.get(url);
            if let Some(offset) = range_start {
                if offset > 0 {
                    req = req.header("Range", format!("bytes={offset}-"));
                }
            }

            match req.call() {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if (200..300).contains(&status) {
                        let content_length = resp
                            .headers()
                            .get("content-length")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse::<u64>().ok());
                        let reader = Box::new(resp.into_body().into_reader());
                        return Ok(HttpResponseStream {
                            status,
                            content_length,
                            reader,
                        });
                    }

                    let retryable = status == 408 || status == 429 || status >= 500;
                    let err = AppError::network(url, format!("http status {status}"));
                    if !retryable || attempt == total_attempts {
                        return Err(err);
                    }
                    warn!(url, status, attempt, total_attempts, "transient http status; retrying");
                    last_err = Some(err);
                }
                Err(err) => {
                    let app_err = AppError::network(url, err.to_string());
                    if attempt == total_attempts {
                        return Err(app_err);
                    }
                    warn!(url, attempt, total_attempts, error = %err, "network request failed; retrying");
                    last_err = Some(app_err);
                }
            }

            if !self.config.retry_delay.is_zero() {
                std::thread::sleep(self.config.retry_delay);
            }
        }

        Err(last_err.unwrap_or_else(|| AppError::network(url, "exhausted retries")))
    }

    pub fn check_connectivity(&self, url: &str, expected_body: Option<&str>) -> Result<(), AppError> {
        let body = self
            .get_text(url)
            .map_err(|err| AppError::Preflight(format!("internet connectivity check failed for '{url}': {err}")))?;

        if let Some(expected) = expected_body {
            if !body.contains(expected) {
                return Err(AppError::Preflight(format!(
                    "connectivity probe '{url}' did not contain expected text '{expected}'"
                )));
            }
        }

        Ok(())
    }
}

pub fn run_download(args: &DownloadArgs, offline: bool) -> Result<(), AppError> {
    if offline {
        return Err(AppError::Preflight(format!(
            "cannot download '{}' while --offline is enabled",
            args.url
        )));
    }

    let expected_hash = extract_expected_hash(args)?;
    let speed_limit = (args.speed_limit > 0 && args.speed_time > 0).then_some(SpeedLimit {
        min_bytes_per_sec: args.speed_limit,
        duration: Duration::from_secs(args.speed_time),
    });
    let client = HttpClient::new(HttpConfig {
        connect_timeout: Duration::from_secs(args.connect_timeout),
        request_timeout: Duration::from_secs(args.timeout),
        retries: args.retry,
        retry_delay: Duration::from_secs(args.retry_delay),
        ..HttpConfig::default()
    });

    if let Some(dest) = resolve_output_path(args)? {
        let opts = DownloadOptions {
            expected_hash,
            continue_download: args.continue_download,
            verification_retries: args.retry,
            speed_limit,
        };
        download_to_file(&client, &args.url, &dest, &opts)?;
    } else {
        let mut stdout = io::stdout().lock();
        download_to_writer_with_speed_limit(&client, &args.url, &mut stdout, expected_hash.as_ref(), speed_limit)?;
    }

    Ok(())
}

fn extract_expected_hash(args: &DownloadArgs) -> Result<Option<ExpectedHash>, AppError> {
    let mut found: Option<ExpectedHash> = None;
    for (alg, opt) in [
        (HashAlgorithm::Sha256, &args.sha256),
        (HashAlgorithm::Sha512, &args.sha512),
        (HashAlgorithm::Blake3, &args.blake3),
    ] {
        if let Some(hex) = opt {
            if found.is_some() {
                return Err(AppError::Cli(
                    "specify at most one checksum flag (--sha256, --sha512, or --blake3)".to_owned(),
                ));
            }
            found = Some(ExpectedHash::new(alg, hex));
        }
    }
    Ok(found)
}

fn resolve_output_path(args: &DownloadArgs) -> Result<Option<PathBuf>, AppError> {
    if let Some(output) = &args.output {
        return Ok(Some(output.clone()));
    }
    if let Some(dir) = &args.output_dir {
        let name = infer_filename_from_url(&args.url)?;
        return Ok(Some(dir.join(name)));
    }
    Ok(None)
}

fn infer_filename_from_url(url: &str) -> Result<String, AppError> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment.split('?').next().unwrap_or(without_fragment);
    let candidate = without_query.rsplit('/').next().unwrap_or("");
    let file_name = Path::new(candidate)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..");

    match file_name {
        Some(name) => Ok(name.to_owned()),
        None => Err(AppError::Cli(format!(
            "cannot infer output filename from url '{url}'; pass --output explicitly"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;
    use crate::error::EXIT_PREFLIGHT;

    fn spawn_mock_server<F>(max_requests: usize, handler: F) -> (String, thread::JoinHandle<()>)
    where
        F: Fn(usize, &str) -> String + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock tcp listener");
        let addr = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            for seq in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut request_line = String::new();
                let _ = reader.read_line(&mut request_line);
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                        break;
                    }
                }
                let response = handler(seq, request_line.trim());
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn fast_client(retries: u32) -> HttpClient {
        HttpClient::new(HttpConfig {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            retries,
            retry_delay: Duration::from_millis(10),
            user_agent: "archupgrade-test".to_owned(),
        })
    }

    #[test]
    fn follows_redirects_and_reads_text() {
        let (base, handle) = spawn_mock_server(2, |_, req| {
            if req.starts_with("GET /start ") {
                "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n".to_owned()
            } else {
                let body = "hello archupgrade";
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
            }
        });

        let body = fast_client(1)
            .get_text(&format!("{base}/start"))
            .expect("redirected get succeeds");
        assert_eq!(body, "hello archupgrade");
        handle.join().expect("server thread exits");
    }

    #[test]
    fn retries_transient_503_and_succeeds() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let (base, handle) = spawn_mock_server(2, move |_, _| {
            let n = hits_clone.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n".to_owned()
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_owned()
            }
        });

        let body = fast_client(2)
            .get_text(&format!("{base}/retry"))
            .expect("retry succeeds");
        assert_eq!(body, "ok");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        handle.join().expect("server thread exits");
    }

    #[test]
    fn connectivity_check_validates_expected_body() {
        let (base, handle) = spawn_mock_server(2, |seq, _| {
            let body = if seq == 0 {
                DEFAULT_CONNECTIVITY_BODY
            } else {
                "captive portal login"
            };
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
        });

        let client = fast_client(0);
        client
            .check_connectivity(&format!("{base}/ping"), Some(DEFAULT_CONNECTIVITY_BODY))
            .expect("valid probe passes");

        let err = client
            .check_connectivity(&format!("{base}/ping"), Some(DEFAULT_CONNECTIVITY_BODY))
            .expect_err("captive portal must fail");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);
        handle.join().expect("server thread exits");
    }
}
