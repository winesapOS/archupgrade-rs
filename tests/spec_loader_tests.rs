use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use archupgrade::error::{EXIT_PREFLIGHT, EXIT_USAGE_OR_SPEC};
use archupgrade::net::integrity::hash_bytes;
use archupgrade::net::{HttpClient, HttpConfig};
use archupgrade::spec::loader::{HttpSpecFetcher, load_local_spec, load_local_spec_with_fetcher};
use archupgrade::spec::schema::HashAlgorithm;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/includes")
        .join(rel)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("archupgrade-spec-{label}-{}-{id}", std::process::id());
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

fn spawn_spec_server(routes: Vec<(String, String)>, requests: usize) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut req_line = String::new();
            let _ = reader.read_line(&mut req_line);
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            let path = req_line.split_whitespace().nth(1).unwrap_or("/");
            if let Some((_, body)) = routes.iter().find(|(p, _)| p == path) {
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            }
        }
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn deduplicates_diamond_includes_in_first_import_order() {
    let graph = load_local_spec(&fixture_path("diamond/main.yml")).expect("diamond graph should load");
    let ids: Vec<&str> = graph.specs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["shared", "a", "b", "main"]);
}

#[test]
fn resolves_nested_relative_paths_without_mutating_cwd() {
    let cwd_before = std::env::current_dir().expect("cwd readable");
    let graph = load_local_spec(&fixture_path("nested/root.yml")).expect("nested graph should load");
    let cwd_after = std::env::current_dir().expect("cwd readable");

    assert_eq!(cwd_before, cwd_after);
    let ids: Vec<&str> = graph.specs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["leaf", "child", "root"]);
}

#[test]
fn aborts_on_circular_includes_with_cycle_trace() {
    let err = load_local_spec(&fixture_path("cycle/cycle_a.yml")).expect_err("cycle must fail");
    assert_eq!(err.exit_code(), EXIT_USAGE_OR_SPEC);
    let msg = err.to_string();
    assert!(msg.contains("circular include detected"), "unexpected error: {msg}");
    assert!(msg.contains("cycle_a.yml"), "missing cycle_a.yml in trace: {msg}");
    assert!(msg.contains("cycle_b.yml"), "missing cycle_b.yml in trace: {msg}");
}

#[test]
fn reports_missing_spec_file_as_io_error() {
    let err = load_local_spec(&fixture_path("does_not_exist.yml")).expect_err("missing file must fail");
    assert!(err.to_string().contains("does_not_exist.yml"));
}

#[test]
fn loads_hash_verified_remote_includes_and_deduplicates() {
    let remote_yaml = "version: \"1.0.0\"\nupgrade:\n  phases:\n    - name: \"remote-phase\"\n";
    let sha = hash_bytes(remote_yaml.as_bytes(), HashAlgorithm::Sha256);
    let (base, handle) = spawn_spec_server(vec![("/remote.yml".to_owned(), remote_yaml.to_owned())], 1);

    let dir = TempDir::new("remote-ok");
    let root_spec = dir.0.join("host.yml");
    let host_yaml = format!(
        "version: \"1.0.0\"\n\
         includes:\n\
         \x20 - url: \"{base}/remote.yml\"\n\
         \x20   sha256: \"{sha}\"\n\
         \x20 - url: \"{base}/remote.yml\"\n\
         \x20   sha256: \"{sha}\"\n\
         upgrade:\n\
         \x20 phases:\n\
         \x20   - name: \"host-phase\"\n"
    );
    std::fs::write(&root_spec, host_yaml).expect("write host spec");

    let fetcher = HttpSpecFetcher::new(fast_client(), false);
    let graph = load_local_spec_with_fetcher(&root_spec, &fetcher).expect("remote include loads");
    assert_eq!(graph.specs.len(), 2);
    assert!(graph.specs[0].id.ends_with("/remote.yml"));
    assert_eq!(graph.specs[1].id, "host");
    handle.join().expect("server joins");
}

#[test]
fn rejects_remote_include_with_bad_sha256_or_offline_mode() {
    let remote_yaml = "version: \"1.0.0\"\n";
    let (base, handle) = spawn_spec_server(vec![("/remote.yml".to_owned(), remote_yaml.to_owned())], 1);

    let dir = TempDir::new("remote-bad");
    let root_spec = dir.0.join("host.yml");
    let host_yaml = format!(
        "version: \"1.0.0\"\nincludes:\n  - url: \"{base}/remote.yml\"\n    sha256: \"{}\"\n",
        "0".repeat(64)
    );
    std::fs::write(&root_spec, host_yaml).expect("write host spec");

    let offline_fetcher = HttpSpecFetcher::new(fast_client(), true);
    let offline_err = load_local_spec_with_fetcher(&root_spec, &offline_fetcher).expect_err("offline must fail");
    assert_eq!(offline_err.exit_code(), EXIT_PREFLIGHT);

    let online_fetcher = HttpSpecFetcher::new(fast_client(), false);
    let hash_err = load_local_spec_with_fetcher(&root_spec, &online_fetcher).expect_err("bad sha256 must fail");
    assert_eq!(hash_err.exit_code(), EXIT_USAGE_OR_SPEC);
    assert!(hash_err.to_string().contains("sha256 mismatch"));
    handle.join().expect("server joins");
}
