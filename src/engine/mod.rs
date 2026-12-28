pub mod preflight;
pub mod verify;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use tracing::{debug, info, warn};

use crate::actions::shell::execute_shell;
use crate::actions::systemd::is_systemd_running;
use crate::actions::{ActionContext, UsedBackends, build_shell_env, execute_action, install_with_backend};
use crate::alpm_db::LocalAlpmDb;
use crate::backends::archive::ArchiveBackend;
use crate::backends::pacman::PacmanBackend;
use crate::backends::{CommandRunner, CommandSpec, InstallOptions, SystemCommandRunner};
use crate::cli::GlobalOptions;
use crate::conditions::{EvalContext, RealSystemProbe, SystemProbe, evaluate_condition};
use crate::engine::preflight::{PreflightContext, run_preflight};
use crate::engine::verify::{run_finalization, run_post_upgrade_verification};
use crate::error::AppError;
use crate::logging::{ProgressEvent, ProgressEventKind, ProgressReporter};
use crate::net::HttpClient;
use crate::self_update::{SelfUpdateOutcome, SelfUpdateRequest, current_target_triple, perform_self_update};
use crate::spec::count_phases;
use crate::spec::loader::{HttpSpecFetcher, LoadedSpec, ResolvedSpecGraph, load_spec};
use crate::spec::schema::{ArchivePackage, Backend, HookStep, PackageEntry, PhaseSpec, ShellAction};
use crate::spec::validator::validate_graph;
use crate::spec::vars::{VarContext, interpolate_raw_spec, interpolate_str};
use crate::state::{StateStore, UpgradeState, compute_graph_digest};
use crate::sysinfo::sync_filesystems;
use crate::tools::refresh_static_tools;

pub struct EngineDeps<'a> {
    pub runner: &'a dyn CommandRunner,
    pub probe: &'a dyn SystemProbe,
    pub client: &'a HttpClient,
    pub is_root_override: Option<bool>,
    pub systemd_running_override: Option<bool>,
}

pub fn apply_spec(spec_ref: &str, global: &GlobalOptions) -> Result<(), AppError> {
    let client = HttpClient::with_defaults();
    let deps = EngineDeps {
        runner: &SystemCommandRunner,
        probe: &RealSystemProbe,
        client: &client,
        is_root_override: None,
        systemd_running_override: None,
    };
    let stdout = io::stdout();
    let _state = apply_spec_with_deps(spec_ref, global, &deps, stdout.lock())?;
    Ok(())
}

pub fn apply_spec_with_deps<W: Write>(
    spec_ref: &str,
    global: &GlobalOptions,
    deps: &EngineDeps<'_>,
    progress_out: W,
) -> Result<UpgradeState, AppError> {
    let fetcher = HttpSpecFetcher::new(deps.client.clone(), global.offline);
    let raw_graph = load_spec(spec_ref, &fetcher)?;

    maybe_run_spec_self_update(&raw_graph, global, deps.client)?;

    let mut pf = run_preflight(&raw_graph, global, deps.runner, deps.client, deps.is_root_override)?;
    let vars = build_runtime_vars(&raw_graph, &pf, global);
    let graph = interpolate_and_validate_graph(raw_graph, &vars)?;
    if let Some(aur_user) = pf.tools.aur_user.take() {
        pf.tools.aur_user = Some(interpolate_str(&aur_user, &vars)?);
    }

    let digest = compute_graph_digest(&graph)?;
    let store = StateStore::for_root(&global.root);
    let mut state = store.prepare_run(spec_ref, &digest, global.fresh, global.resume)?;
    if !global.dry_run {
        store.save_atomic(&state)?;
    }

    let old_db = LocalAlpmDb::load_from_root(&global.root)?;
    info!(installed_packages = old_db.len(), "captured OLD PACKAGES snapshot");
    debug!(inventory = %old_db.format_inventory(), "OLD PACKAGES");

    let mut reporter = ProgressReporter::new(global.progress_format, progress_out);
    let mut used_backends = UsedBackends::default();
    let total_phases = count_phases(&graph);
    let systemd_running = deps.systemd_running_override.unwrap_or_else(is_systemd_running);

    let mut phase_num = 0usize;
    for loaded in &graph.specs {
        let Some(upgrade) = &loaded.raw.upgrade else {
            continue;
        };
        for phase in &upgrade.phases {
            phase_num += 1;
            let phase_id = format!("{}::{}", loaded.id, phase.name);

            if state.is_phase_completed(&phase_id) {
                info!(phase = %phase_id, "skipping already-completed phase (resuming)");
                continue;
            }

            if !should_run_phase(phase, &global.root, &pf, &vars, &state, deps.probe)? {
                info!(phase = %phase_id, "skipping phase because condition evaluated false");
                state.mark_phase_completed(&phase_id);
                if !global.dry_run {
                    store.save_atomic(&state)?;
                }
                continue;
            }

            let start_msg = phase
                .message
                .clone()
                .unwrap_or_else(|| format!("Running phase '{phase_id}'"));
            emit_progress(
                &mut reporter,
                global.progress_hook.as_deref(),
                &ProgressEvent::new(ProgressEventKind::PhaseStart, start_msg)
                    .with_phase(&phase_id)
                    .with_counts(phase_num, total_phases),
            );

            let phase_res = execute_phase(
                &phase_id,
                phase,
                &mut pf,
                &vars,
                global,
                deps,
                systemd_running,
                &mut state,
                &mut used_backends,
            );

            if let Err(err) = phase_res {
                state.mark_failed();
                if !global.dry_run {
                    let _ = store.save_atomic(&state);
                }
                emit_progress(
                    &mut reporter,
                    global.progress_hook.as_deref(),
                    &ProgressEvent::new(ProgressEventKind::Error, err.to_string()).with_phase(&phase_id),
                );
                return Err(err);
            }

            state.mark_phase_completed(&phase_id);
            emit_progress(
                &mut reporter,
                global.progress_hook.as_deref(),
                &ProgressEvent::new(ProgressEventKind::PhaseDone, format!("Completed phase '{phase_id}'"))
                    .with_phase(&phase_id)
                    .with_counts(phase_num, total_phases),
            );

            if phase.reboot {
                state.mark_awaiting_reboot(&phase_id);
                if !global.dry_run {
                    store.save_atomic(&state)?;
                    if !global.no_reboot {
                        sync_filesystems();
                        let _ = deps.runner.run(&CommandSpec::new("reboot", Vec::<String>::new()));
                    }
                }
                return Err(AppError::RebootRequired { phase: phase_id });
            }

            if !global.dry_run {
                store.save_atomic(&state)?;
            }
        }
    }

    let final_reboot = match run_finalization(&graph, &pf, &vars, global, deps, &used_backends) {
        Ok(reboot) => reboot,
        Err(err) => {
            state.mark_failed();
            if !global.dry_run {
                let _ = store.save_atomic(&state);
            }
            emit_progress(
                &mut reporter,
                global.progress_hook.as_deref(),
                &ProgressEvent::new(ProgressEventKind::Error, err.to_string()).with_phase("finalize"),
            );
            return Err(err);
        }
    };

    let new_db = LocalAlpmDb::load_from_root(&global.root)?;
    info!(installed_packages = new_db.len(), "captured NEW PACKAGES snapshot");
    debug!(inventory = %new_db.format_inventory(), "NEW PACKAGES");

    if let Err(err) = run_post_upgrade_verification(&graph, &pf, &vars, global, deps, &state) {
        state.mark_failed();
        if !global.dry_run {
            let _ = store.save_atomic(&state);
        }
        emit_progress(
            &mut reporter,
            global.progress_hook.as_deref(),
            &ProgressEvent::new(ProgressEventKind::Error, err.to_string()).with_phase("verify"),
        );
        return Err(err);
    }

    state.mark_completed();
    if !global.dry_run {
        store.save_atomic(&state)?;
    }
    emit_progress(
        &mut reporter,
        global.progress_hook.as_deref(),
        &ProgressEvent::new(ProgressEventKind::Complete, "Upgrade complete").with_counts(total_phases, total_phases),
    );

    if final_reboot {
        if !global.dry_run && !global.no_reboot {
            sync_filesystems();
            let _ = deps.runner.run(&CommandSpec::new("reboot", Vec::<String>::new()));
        }
        return Err(AppError::RebootRequired {
            phase: "finalize".to_owned(),
        });
    }

    Ok(state)
}

#[allow(clippy::too_many_arguments)]
fn execute_phase(
    phase_id: &str,
    phase: &PhaseSpec,
    pf: &mut PreflightContext,
    vars: &VarContext,
    global: &GlobalOptions,
    deps: &EngineDeps<'_>,
    systemd_running: bool,
    state: &mut UpgradeState,
    used_backends: &mut UsedBackends,
) -> Result<(), AppError> {
    let allow_tool_refresh = !global.dry_run && global.pacman_bin.is_none();

    for hook in &phase.preinstall {
        let mut ctx = ActionContext {
            root: &global.root,
            temp_dir: &pf.temp_dir,
            distro: &pf.distro,
            tools: &pf.tools,
            vars,
            runner: deps.runner,
            probe: deps.probe,
            client: deps.client,
            offline: global.offline,
            dry_run: global.dry_run,
            systemd_running,
            phase_id,
            state,
            used_backends,
        };
        execute_hook(hook, &mut ctx)?;
        if allow_tool_refresh {
            refresh_static_tools(&mut pf.tools, deps.runner);
        }
    }

    {
        let mut ctx = ActionContext {
            root: &global.root,
            temp_dir: &pf.temp_dir,
            distro: &pf.distro,
            tools: &pf.tools,
            vars,
            runner: deps.runner,
            probe: deps.probe,
            client: deps.client,
            offline: global.offline,
            dry_run: global.dry_run,
            systemd_running,
            phase_id,
            state,
            used_backends,
        };
        execute_phase_packages(phase, &mut ctx)?;
    }

    for action in &phase.actions {
        let mut ctx = ActionContext {
            root: &global.root,
            temp_dir: &pf.temp_dir,
            distro: &pf.distro,
            tools: &pf.tools,
            vars,
            runner: deps.runner,
            probe: deps.probe,
            client: deps.client,
            offline: global.offline,
            dry_run: global.dry_run,
            systemd_running,
            phase_id,
            state,
            used_backends,
        };
        execute_action(action, &mut ctx)?;
        if allow_tool_refresh {
            refresh_static_tools(&mut pf.tools, deps.runner);
        }
    }

    for hook in &phase.postinstall {
        let mut ctx = ActionContext {
            root: &global.root,
            temp_dir: &pf.temp_dir,
            distro: &pf.distro,
            tools: &pf.tools,
            vars,
            runner: deps.runner,
            probe: deps.probe,
            client: deps.client,
            offline: global.offline,
            dry_run: global.dry_run,
            systemd_running,
            phase_id,
            state,
            used_backends,
        };
        execute_hook(hook, &mut ctx)?;
        if allow_tool_refresh {
            refresh_static_tools(&mut pf.tools, deps.runner);
        }
    }

    Ok(())
}

fn execute_hook(hook: &HookStep, ctx: &mut ActionContext<'_>) -> Result<(), AppError> {
    match hook {
        HookStep::Shell(cmd) => {
            if ctx.dry_run {
                info!(phase = ctx.phase_id, command = %cmd, "[dry-run] would run hook command");
                return Ok(());
            }
            let env = build_shell_env(ctx);
            execute_shell(ctx.runner, &ShellAction::Simple(cmd.clone()), &env)?;
            Ok(())
        }
        HookStep::Action(entry) => {
            execute_action(entry, ctx)?;
            Ok(())
        }
    }
}

fn execute_phase_packages(phase: &PhaseSpec, ctx: &mut ActionContext<'_>) -> Result<(), AppError> {
    if phase.packages.is_empty() {
        return Ok(());
    }

    let mut named = Vec::new();
    let mut archives: Vec<ArchivePackage> = Vec::new();
    for entry in &phase.packages {
        match entry {
            PackageEntry::Name(name) => named.push(name.clone()),
            PackageEntry::Archive(archive) => archives.push(archive.clone()),
        }
    }

    if ctx.dry_run {
        info!(
            phase = ctx.phase_id,
            named_packages = named.len(),
            archive_packages = archives.len(),
            "[dry-run] would install phase packages"
        );
        return Ok(());
    }

    let pacman = PacmanBackend::new(ctx.runner, &ctx.tools.pacman_bin, ctx.root);
    if !named.is_empty() {
        let backend = phase.backend.unwrap_or(Backend::Pacman);
        install_with_backend(backend, &named, &InstallOptions::default(), &pacman, ctx)?;
    }
    if !archives.is_empty() {
        ctx.used_backends.pacman = true;
        let archive_backend = ArchiveBackend::new(&pacman, ctx.client, ctx.temp_dir, ctx.offline);
        archive_backend.install_archives(&archives)?;
    }

    Ok(())
}

fn should_run_phase(
    phase: &PhaseSpec,
    root: &Path,
    pf: &PreflightContext,
    vars: &VarContext,
    state: &UpgradeState,
    probe: &dyn SystemProbe,
) -> Result<bool, AppError> {
    let Some(cond) = &phase.when else {
        return Ok(true);
    };
    let db = LocalAlpmDb::load_from_root(root)?;
    let eval_ctx = EvalContext {
        root,
        distro: &pf.distro,
        alpm_db: &db,
        vars,
        flags: &state.flags,
        probe,
    };
    evaluate_condition(cond, &eval_ctx)
}

fn maybe_run_spec_self_update(
    graph: &ResolvedSpecGraph,
    global: &GlobalOptions,
    client: &HttpClient,
) -> Result<(), AppError> {
    let manifest_url = graph
        .specs
        .iter()
        .rev()
        .find_map(|loaded| loaded.raw.self_update.as_ref().filter(|su| su.enabled))
        .and_then(|su| su.manifest_url.as_deref());

    let Some(manifest_url) = manifest_url else {
        return Ok(());
    };

    if global.dry_run || global.offline {
        info!(
            manifest_url,
            dry_run = global.dry_run,
            offline = global.offline,
            "skipping spec self_update"
        );
        return Ok(());
    }

    let current_exe = std::env::current_exe().map_err(|err| AppError::io("current_exe", err))?;
    let req = SelfUpdateRequest {
        manifest_url,
        current_version: crate::version(),
        target_triple: current_target_triple(),
        target_bin: &current_exe,
        check_only: false,
        offline: false,
    };

    if matches!(perform_self_update(client, &req)?, SelfUpdateOutcome::Updated { .. }) {
        return Err(AppError::SelfUpdated);
    }
    Ok(())
}

fn build_runtime_vars(graph: &ResolvedSpecGraph, pf: &PreflightContext, global: &GlobalOptions) -> VarContext {
    let mut builtins = BTreeMap::new();
    let bin = std::env::current_exe()
        .ok()
        .map_or_else(|| "archupgrade".to_owned(), |p| p.display().to_string());
    let distro_like = if pf.distro.id_like.is_empty() {
        pf.distro.id.clone()
    } else {
        pf.distro.id_like.join(" ")
    };

    builtins.insert("archupgrade_bin".to_owned(), bin);
    builtins.insert("arch".to_owned(), std::env::consts::ARCH.to_owned());
    builtins.insert("root".to_owned(), global.root.display().to_string());
    builtins.insert("distro".to_owned(), pf.distro.id.clone());
    builtins.insert("distro_like".to_owned(), distro_like);
    builtins.insert("pacman_bin".to_owned(), pf.tools.pacman_bin.display().to_string());
    if let Some(ver) = &pf.tools.pacman_version {
        builtins.insert("pacman_version".to_owned(), ver.clone());
    }
    if let Some(aur) = &pf.tools.aur_bin {
        builtins.insert("aur_bin".to_owned(), aur.display().to_string());
    }

    VarContext::from_graph_and_overrides(graph, &builtins, &global.vars)
}

fn interpolate_and_validate_graph(graph: ResolvedSpecGraph, vars: &VarContext) -> Result<ResolvedSpecGraph, AppError> {
    let mut specs = Vec::with_capacity(graph.specs.len());
    for loaded in graph.specs {
        let raw = interpolate_raw_spec(&loaded.raw, vars)?;
        specs.push(LoadedSpec {
            id: loaded.id,
            origin: loaded.origin,
            raw,
        });
    }
    let resolved = ResolvedSpecGraph { specs };
    validate_graph(&resolved)?;
    Ok(resolved)
}

fn emit_progress<W: Write>(reporter: &mut ProgressReporter<W>, hook: Option<&str>, event: &ProgressEvent) {
    let _ = reporter.emit(event);
    let Some(hook_cmd) = hook else {
        return;
    };
    let Ok(json) = serde_json::to_string(event) else {
        return;
    };
    let mut child = match Command::new("/bin/sh")
        .args(["-c", hook_cmd])
        .stdin(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            warn!(hook = hook_cmd, error = %err, "failed spawning progress hook");
            return;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{json}");
    }
    let _ = child.wait();
}
