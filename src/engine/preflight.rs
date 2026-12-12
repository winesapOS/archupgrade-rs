use std::path::PathBuf;
use std::time::Duration;

use tracing::info;

use crate::backends::CommandRunner;
use crate::cli::GlobalOptions;
use crate::error::AppError;
use crate::net::{DEFAULT_CONNECTIVITY_BODY, DEFAULT_CONNECTIVITY_URL, HttpClient, HttpConfig};
use crate::spec::loader::ResolvedSpecGraph;
use crate::spec::schema::{ConnectivitySpec, ToolsSpec};
use crate::sysinfo::{
    DistroInfo, InstanceLock, check_required_space, default_lock_path, detect_distro, is_root, parse_byte_size,
    resolve_temp_dir,
};
use crate::tools::{ResolvedTools, resolve_tools};

#[derive(Debug)]
pub struct PreflightContext {
    pub root: PathBuf,
    pub temp_dir: PathBuf,
    pub distro: DistroInfo,
    pub tools: ResolvedTools,
    pub lock: Option<InstanceLock>,
}

#[derive(Debug, Default)]
struct EffectivePreflight {
    require_root: bool,
    required_space: Option<(u64, String)>,
    connectivity: Option<ConnectivitySpec>,
    tools: Option<ToolsSpec>,
}

pub fn run_preflight(
    graph: &ResolvedSpecGraph,
    global: &GlobalOptions,
    runner: &dyn CommandRunner,
    client: &HttpClient,
    is_root_override: Option<bool>,
) -> Result<PreflightContext, AppError> {
    let effective = merge_preflight(graph)?;
    let running_as_root = is_root_override.unwrap_or_else(is_root);

    if effective.require_root && !global.dry_run && !running_as_root {
        return Err(AppError::Preflight(
            "root privileges are required to apply this upgrade (use sudo or --dry-run)".to_owned(),
        ));
    }

    let temp_dir = resolve_temp_dir(&global.root, global.temp_dir.as_deref());
    let lock = if global.dry_run {
        None
    } else {
        let lock_path = default_lock_path(&global.root, &temp_dir);
        Some(InstanceLock::acquire(&lock_path)?)
    };

    if let Some((_, ref space_spec)) = effective.required_space {
        check_required_space(&global.root, space_spec)?;
    }

    if let Some(conn) = &effective.connectivity {
        if conn.enabled && !global.offline {
            let url = conn.url.as_deref().unwrap_or(DEFAULT_CONNECTIVITY_URL);
            let expected = conn.expected_body.as_deref().or(Some(DEFAULT_CONNECTIVITY_BODY));
            let probe_client = if conn.timeout_secs != client.config().request_timeout.as_secs()
                || conn.retries != client.config().retries
            {
                HttpClient::new(HttpConfig {
                    connect_timeout: Duration::from_secs(conn.timeout_secs),
                    request_timeout: Duration::from_secs(conn.timeout_secs),
                    retries: conn.retries,
                    retry_delay: client.config().retry_delay,
                    user_agent: client.config().user_agent.clone(),
                })
            } else {
                client.clone()
            };
            probe_client.check_connectivity(url, expected)?;
        }
    }

    let distro = detect_distro(&global.root)?;
    let tools = resolve_tools(
        runner,
        client,
        global.pacman_bin.as_deref(),
        effective.tools.as_ref(),
        &temp_dir,
        global.offline || global.dry_run,
    )?;

    info!(
        distro = %distro.id,
        pacman = %tools.pacman_bin.display(),
        pacman_version = ?tools.pacman_version,
        "preflight checks passed"
    );

    Ok(PreflightContext {
        root: global.root.clone(),
        temp_dir,
        distro,
        tools,
        lock,
    })
}

fn merge_preflight(graph: &ResolvedSpecGraph) -> Result<EffectivePreflight, AppError> {
    let mut eff = EffectivePreflight::default();

    for loaded in &graph.specs {
        if let Some(pf) = &loaded.raw.preflight {
            if pf.require_root {
                eff.require_root = true;
            }
            if let Some(space) = &pf.required_space {
                update_max_space(&mut eff.required_space, space)?;
            }
            if let Some(conn) = &pf.connectivity {
                eff.connectivity = Some(conn.clone());
            }
            if let Some(tools) = &pf.tools {
                eff.tools = Some(tools.clone());
            }
        }
        if let Some(upgrade) = &loaded.raw.upgrade {
            if let Some(space) = &upgrade.required_space {
                update_max_space(&mut eff.required_space, space)?;
            }
        }
    }

    Ok(eff)
}

fn update_max_space(current: &mut Option<(u64, String)>, candidate: &str) -> Result<(), AppError> {
    let bytes = parse_byte_size(candidate)?;
    let should_replace = current.as_ref().is_none_or(|(existing, _)| bytes > *existing);
    if should_replace {
        *current = Some((bytes, candidate.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use super::*;
    use crate::backends::{CommandResult, CommandSpec};
    use crate::cli::ProgressFormat;
    use crate::error::EXIT_PREFLIGHT;
    use crate::spec::loader::{LoadedSpec, SpecOrigin};
    use crate::spec::parse_raw_spec;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-pf-{label}-{}-{id}", std::process::id());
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

    struct DummyRunner;

    impl CommandRunner for DummyRunner {
        fn run(&self, _spec: &CommandSpec) -> Result<CommandResult, AppError> {
            Ok(CommandResult {
                exit_code: 0,
                stdout: "Pacman v7.0.0 - libalpm v15.0.0\n".to_owned(),
                stderr: String::new(),
            })
        }
    }

    fn make_global(root: PathBuf, temp_dir: PathBuf) -> GlobalOptions {
        GlobalOptions {
            root,
            temp_dir: Some(temp_dir),
            log_file: None,
            progress_format: ProgressFormat::Quiet,
            progress_hook: None,
            vars: Vec::new(),
            dry_run: false,
            offline: false,
            no_reboot: false,
            resume: false,
            fresh: false,
            pacman_bin: Some(PathBuf::from("/usr/bin/pacman-static")),
        }
    }

    fn graph_from_yaml(yaml: &str) -> ResolvedSpecGraph {
        ResolvedSpecGraph {
            specs: vec![LoadedSpec {
                id: "main".to_owned(),
                origin: SpecOrigin::Remote("mem".to_owned()),
                raw: parse_raw_spec(yaml).expect("valid yaml"),
            }],
        }
    }

    #[test]
    fn enforces_root_requirement_unless_dry_run() {
        let dir = TempDir::new("root");
        let graph = graph_from_yaml("version: \"1.0.0\"\npreflight:\n  require_root: true\n");
        let mut global = make_global(dir.0.clone(), dir.0.join("tmp"));
        let client = HttpClient::with_defaults();

        let err = run_preflight(&graph, &global, &DummyRunner, &client, Some(false))
            .expect_err("non-root must fail preflight");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);

        global.dry_run = true;
        let ctx = run_preflight(&graph, &global, &DummyRunner, &client, Some(false))
            .expect("dry-run bypasses root requirement");
        assert!(ctx.lock.is_none());
    }

    #[test]
    fn verifies_connectivity_and_respects_offline_override() {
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
            let body = "ok-probe";
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let _ = stream.write_all(resp.as_bytes());
        });

        let dir = TempDir::new("conn");
        let yaml = format!(
            "version: \"1.0.0\"\n\
             preflight:\n\
             \x20 require_root: false\n\
             \x20 required_space: \"1B\"\n\
             \x20 connectivity:\n\
             \x20   enabled: true\n\
             \x20   url: \"http://{addr}/ping\"\n\
             \x20   expected_body: \"ok-probe\"\n\
             \x20   timeout_secs: 5\n\
             \x20   retries: 0\n"
        );
        let graph = graph_from_yaml(&yaml);
        let mut global = make_global(dir.0.clone(), dir.0.join("tmp"));
        let client = HttpClient::new(HttpConfig {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            retries: 0,
            retry_delay: Duration::from_millis(5),
            user_agent: "archupgrade-test".to_owned(),
        });

        let ctx = run_preflight(&graph, &global, &DummyRunner, &client, Some(false)).expect("online preflight passes");
        assert!(ctx.lock.is_some());
        drop(ctx);
        handle.join().expect("server joins");

        global.offline = true;
        run_preflight(&graph, &global, &DummyRunner, &client, Some(false)).expect("offline skips connectivity probe");
    }
}
