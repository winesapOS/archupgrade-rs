use std::collections::BTreeMap;
use std::path::Path;

use tracing::{info, warn};

use crate::actions::UsedBackends;
use crate::actions::file::{execute_file_remove, execute_file_write};
use crate::actions::shell::execute_shell;
use crate::alpm_db::LocalAlpmDb;
use crate::backends::PackageBackend;
use crate::backends::aur::AurBackend;
use crate::backends::flatpak::FlatpakBackend;
use crate::backends::pacman::PacmanBackend;
use crate::cli::GlobalOptions;
use crate::conditions::{EvalContext, evaluate_condition};
use crate::engine::EngineDeps;
use crate::engine::preflight::PreflightContext;
use crate::error::AppError;
use crate::net::{DEFAULT_CONNECTIVITY_BODY, DEFAULT_CONNECTIVITY_URL};
use crate::spec::loader::ResolvedSpecGraph;
use crate::spec::schema::{FinalizeSpec, ShellAction, VerifySpec};
use crate::spec::vars::VarContext;
use crate::state::UpgradeState;
use crate::sysinfo::sync_filesystems;

pub fn run_finalization(
    graph: &ResolvedSpecGraph,
    pf: &PreflightContext,
    vars: &VarContext,
    global: &GlobalOptions,
    deps: &EngineDeps<'_>,
    used_backends: &UsedBackends,
) -> Result<bool, AppError> {
    let mut reboot_requested = false;
    let mut sync_needed = false;

    for loaded in &graph.specs {
        let Some(finalize) = &loaded.raw.finalize else {
            continue;
        };
        execute_finalize_block(finalize, &loaded.id, pf, vars, global, deps, used_backends)?;
        reboot_requested |= finalize.reboot;
        sync_needed |= finalize.sync;
    }

    if sync_needed && !global.dry_run {
        sync_filesystems();
    }

    Ok(reboot_requested)
}

fn execute_finalize_block(
    finalize: &FinalizeSpec,
    spec_id: &str,
    pf: &PreflightContext,
    vars: &VarContext,
    global: &GlobalOptions,
    deps: &EngineDeps<'_>,
    used_backends: &UsedBackends,
) -> Result<(), AppError> {
    if global.dry_run {
        info!(
            spec = spec_id,
            shell = finalize.shell.len(),
            file_write = finalize.file_write.len(),
            file_remove = finalize.file_remove.len(),
            clean_caches = finalize.clean_caches,
            "[dry-run] would execute finalize section"
        );
        return Ok(());
    }

    let env = finalize_shell_env(&global.root, pf, vars, spec_id);
    for cmd in &finalize.shell {
        execute_shell(deps.runner, &ShellAction::Simple(cmd.clone()), &env)?;
    }

    for entry in &finalize.file_write {
        execute_file_write(&global.root, entry)?;
    }

    if !finalize.file_remove.is_empty() {
        execute_file_remove(&global.root, &finalize.file_remove)?;
    }

    if finalize.clean_caches {
        clean_used_caches(&global.root, pf, vars, deps, used_backends)?;
    }

    Ok(())
}

fn clean_used_caches(
    root: &Path,
    pf: &PreflightContext,
    vars: &VarContext,
    deps: &EngineDeps<'_>,
    used: &UsedBackends,
) -> Result<(), AppError> {
    if used.pacman {
        let pacman = PacmanBackend::new(deps.runner, &pf.tools.pacman_bin, root);
        pacman.clean_cache()?;
    }
    if used.aur {
        if let (Some(helper), Some(kind), Some(user)) = (
            pf.tools.aur_bin.as_ref(),
            pf.tools.aur_kind,
            pf.tools.aur_user.as_deref().or_else(|| vars.get("user")),
        ) {
            let aur = AurBackend::new(deps.runner, helper, kind, &pf.tools.pacman_bin, user)?;
            aur.clean_cache()?;
        }
    }
    if used.flatpak {
        if let Some(flatpak_bin) = pf.tools.flatpak_bin.as_ref() {
            let flatpak = FlatpakBackend::new(deps.runner, flatpak_bin, pf.tools.aur_user.clone());
            flatpak.clean_cache()?;
        }
    }
    Ok(())
}

pub fn run_post_upgrade_verification(
    graph: &ResolvedSpecGraph,
    pf: &PreflightContext,
    vars: &VarContext,
    global: &GlobalOptions,
    deps: &EngineDeps<'_>,
    state: &UpgradeState,
) -> Result<(), AppError> {
    if global.dry_run {
        return Ok(());
    }

    let mut failures: Vec<String> = Vec::new();
    for loaded in &graph.specs {
        let Some(verify) = loaded.raw.finalize.as_ref().and_then(|f| f.verify.as_ref()) else {
            continue;
        };
        collect_verify_failures(verify, pf, vars, global, deps, state, &mut failures)?;
    }

    if !failures.is_empty() {
        return Err(AppError::PartialFailure(failures.join("; ")));
    }
    Ok(())
}

fn collect_verify_failures(
    verify: &VerifySpec,
    pf: &PreflightContext,
    vars: &VarContext,
    global: &GlobalOptions,
    deps: &EngineDeps<'_>,
    state: &UpgradeState,
    failures: &mut Vec<String>,
) -> Result<(), AppError> {
    if verify.pacman_up_to_date {
        let pacman = PacmanBackend::new(deps.runner, &pf.tools.pacman_bin, &global.root);
        match pacman.check_corruption() {
            Ok(true) => failures.push("pacman sync databases appear corrupt".to_owned()),
            Ok(false) => {}
            Err(err) => failures.push(format!("pacman corruption check failed: {err}")),
        }
        match pacman.check_updates() {
            Ok(pending) if !pending.is_empty() => failures.push(format!(
                "{} pacman package update(s) still pending: {}",
                pending.packages.len(),
                pending.packages.join(", ")
            )),
            Ok(_) => {}
            Err(err) => failures.push(format!("pacman update check failed: {err}")),
        }
    }

    if verify.aur_up_to_date {
        if let (Some(helper), Some(kind), Some(user)) = (
            pf.tools.aur_bin.as_ref(),
            pf.tools.aur_kind,
            pf.tools.aur_user.as_deref().or_else(|| vars.get("user")),
        ) {
            match AurBackend::new(deps.runner, helper, kind, &pf.tools.pacman_bin, user)
                .and_then(|aur| aur.check_updates())
            {
                Ok(pending) if !pending.is_empty() => failures.push(format!(
                    "{} AUR package update(s) still pending: {}",
                    pending.packages.len(),
                    pending.packages.join(", ")
                )),
                Ok(_) => {}
                Err(err) => failures.push(format!("AUR update check failed: {err}")),
            }
        } else {
            warn!("skipping AUR verification because no AUR helper or build user is configured");
        }
    }

    if verify.connectivity && !global.offline {
        if let Err(err) = deps
            .client
            .check_connectivity(DEFAULT_CONNECTIVITY_URL, Some(DEFAULT_CONNECTIVITY_BODY))
        {
            failures.push(format!("post-upgrade connectivity check failed: {err}"));
        }
    }

    if !verify.assertions.is_empty() {
        let db = LocalAlpmDb::load_from_root(&global.root)?;
        let eval_ctx = EvalContext {
            root: &global.root,
            distro: &pf.distro,
            alpm_db: &db,
            vars,
            flags: &state.flags,
            probe: deps.probe,
        };
        for (idx, cond) in verify.assertions.iter().enumerate() {
            if !evaluate_condition(cond, &eval_ctx)? {
                failures.push(format!("post-upgrade assertion #{} evaluated false", idx + 1));
            }
        }
    }

    Ok(())
}

fn finalize_shell_env(
    root: &Path,
    pf: &PreflightContext,
    vars: &VarContext,
    spec_id: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(bin) = vars.get("archupgrade_bin") {
        env.insert("ARCHUPGRADE_BIN".to_owned(), bin.to_owned());
    }
    env.insert("ARCHUPGRADE_ROOT".to_owned(), root.display().to_string());
    env.insert("ARCHUPGRADE_DISTRO".to_owned(), pf.distro.id.clone());
    env.insert(
        "ARCHUPGRADE_PACMAN".to_owned(),
        pf.tools.pacman_bin.display().to_string(),
    );
    env.insert("ARCHUPGRADE_PHASE".to_owned(), format!("{spec_id}::finalize"));
    env
}
