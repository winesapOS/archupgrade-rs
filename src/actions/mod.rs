pub mod file;
pub mod ini;
pub mod shell;
pub mod systemd;
pub mod text;

use std::collections::BTreeMap;
use std::path::Path;

use tracing::{debug, info};

use crate::alpm_db::LocalAlpmDb;
use crate::backends::aur::AurBackend;
use crate::backends::flatpak::FlatpakBackend;
use crate::backends::pacman::PacmanBackend;
use crate::backends::{CommandRunner, InstallOptions, PackageBackend, RemoveOptions, UpgradeOptions};
use crate::conditions::{EvalContext, SystemProbe, evaluate_condition};
use crate::error::AppError;
use crate::net::HttpClient;
use crate::spec::schema::{ActionEntry, ActionKind, Backend};
use crate::spec::vars::VarContext;
use crate::state::UpgradeState;
use crate::sysinfo::DistroInfo;
use crate::tools::ResolvedTools;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UsedBackends {
    pub pacman: bool,
    pub aur: bool,
    pub flatpak: bool,
}

pub struct ActionContext<'a> {
    pub root: &'a Path,
    pub temp_dir: &'a Path,
    pub distro: &'a DistroInfo,
    pub tools: &'a ResolvedTools,
    pub vars: &'a VarContext,
    pub runner: &'a dyn CommandRunner,
    pub probe: &'a dyn SystemProbe,
    pub client: &'a HttpClient,
    pub offline: bool,
    pub dry_run: bool,
    pub systemd_running: bool,
    pub phase_id: &'a str,
    pub state: &'a mut UpgradeState,
    pub used_backends: &'a mut UsedBackends,
}

pub fn build_shell_env(ctx: &ActionContext<'_>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(bin) = ctx.vars.get("archupgrade_bin") {
        env.insert("ARCHUPGRADE_BIN".to_owned(), bin.to_owned());
    }
    env.insert("ARCHUPGRADE_ROOT".to_owned(), ctx.root.display().to_string());
    env.insert("ARCHUPGRADE_DISTRO".to_owned(), ctx.distro.id.clone());
    env.insert(
        "ARCHUPGRADE_PACMAN".to_owned(),
        ctx.tools.pacman_bin.display().to_string(),
    );
    if let Some(aur) = &ctx.tools.aur_bin {
        env.insert("ARCHUPGRADE_AUR".to_owned(), aur.display().to_string());
    }
    if let Some(user) = ctx.tools.aur_user.as_deref().or_else(|| ctx.vars.get("user")) {
        env.insert("ARCHUPGRADE_USER".to_owned(), user.to_owned());
    }
    env.insert("ARCHUPGRADE_PHASE".to_owned(), ctx.phase_id.to_owned());
    env
}

pub fn execute_action(entry: &ActionEntry, ctx: &mut ActionContext<'_>) -> Result<bool, AppError> {
    if let Some(cond) = &entry.when {
        let db = LocalAlpmDb::load_from_root(ctx.root)?;
        let eval_ctx = EvalContext {
            root: ctx.root,
            distro: ctx.distro,
            alpm_db: &db,
            vars: ctx.vars,
            flags: &ctx.state.flags,
            probe: ctx.probe,
        };
        if !evaluate_condition(cond, &eval_ctx)? {
            debug!(
                phase = ctx.phase_id,
                "skipping action because condition evaluated false"
            );
            return Ok(false);
        }
    }

    if ctx.dry_run {
        if let ActionKind::SetFlag(flag) = &entry.action {
            ctx.state.set_flag(flag.clone());
        }
        info!(phase = ctx.phase_id, action = ?entry.action, "[dry-run] would execute action");
        return Ok(true);
    }

    let pacman = PacmanBackend::new(ctx.runner, &ctx.tools.pacman_bin, ctx.root);

    match &entry.action {
        ActionKind::PackageInstall(act) => {
            let opts = InstallOptions {
                needed: act.needed,
                ask_replace: act.ask_replace,
                overwrite_glob: act.overwrite_glob.clone(),
            };
            install_with_backend(act.backend, &act.packages, &opts, &pacman, ctx)?;
        }
        ActionKind::PackageRemove(act) => {
            ctx.used_backends.pacman = true;
            pacman.remove(
                &act.packages,
                &RemoveOptions {
                    recursive: act.recursive,
                    nosave: act.nosave,
                    nodeps: act.nodeps,
                    ignore_missing: act.ignore_missing,
                },
            )?;
        }
        ActionKind::PackageReplace(act) => {
            ctx.used_backends.pacman = true;
            pacman.remove(
                &act.remove,
                &RemoveOptions {
                    recursive: false,
                    nosave: act.remove_nosave,
                    nodeps: act.remove_nodeps,
                    ignore_missing: true,
                },
            )?;
            install_with_backend(
                act.install_backend,
                &act.install,
                &InstallOptions {
                    needed: true,
                    ask_replace: true,
                    overwrite_glob: None,
                },
                &pacman,
                ctx,
            )?;
        }
        ActionKind::SystemUpgrade(act) => {
            ctx.used_backends.pacman = true;
            pacman.upgrade_with_recovery(
                &UpgradeOptions {
                    sync_dbs: act.sync_dbs,
                    ask_replace: act.ask_replace,
                    retry_with_mirror_refresh: act.retry_with_mirror_refresh,
                    retry_overwrite_glob: act.retry_overwrite_glob.clone(),
                },
                ctx.distro,
                ctx.probe,
            )?;
        }
        ActionKind::RemoveOrphans(toggle) => {
            if toggle.enabled {
                ctx.used_backends.pacman = true;
                pacman.remove_orphans()?;
            }
        }
        ActionKind::PacmanRepair(act) => {
            ctx.used_backends.pacman = true;
            pacman.repair_pacman(act.only_if_corrupt, ctx.distro, ctx.probe)?;
        }
        ActionKind::RefreshMirrors(act) => {
            ctx.used_backends.pacman = true;
            if act.only_on_sync_failure {
                pacman.sync_dbs(ctx.distro, ctx.probe)?;
            } else {
                pacman.refresh_mirrors(ctx.distro, ctx.probe)?;
            }
        }
        ActionKind::KeyringRefresh(act) => {
            ctx.used_backends.pacman = true;
            pacman.keyring_refresh(act)?;
        }
        ActionKind::FixPacmanPermissions(toggle) => {
            if toggle.enabled {
                pacman.fix_pacman_permissions()?;
            }
        }
        ActionKind::AurUpgrade(act) => {
            let aur = make_aur_backend(ctx, act.user.as_deref())?;
            ctx.used_backends.aur = true;
            aur.upgrade(&UpgradeOptions {
                retry_overwrite_glob: act.retry_overwrite_glob.clone(),
                ..UpgradeOptions::default()
            })?;
        }
        ActionKind::FlatpakUpgrade(act) => {
            let flatpak = make_flatpak_backend(ctx, act.user.as_deref())?;
            ctx.used_backends.flatpak = true;
            flatpak.upgrade_scopes(act.system, act.user.as_deref(), act.repair, act.uninstall_unused)?;
        }
        ActionKind::IniEdit(act) => ini::execute_ini_edit(ctx.root, act)?,
        ActionKind::TextEdit(act) => {
            text::execute_text_edit(ctx.root, act)?;
        }
        ActionKind::FileWrite(entry) => file::execute_file_write(ctx.root, entry)?,
        ActionKind::FileRemove(paths) => file::execute_file_remove(ctx.root, paths)?,
        ActionKind::FileDownload(act) => file::execute_file_download(ctx.root, ctx.client, act, ctx.offline)?,
        ActionKind::Symlink(act) => file::execute_symlink(ctx.root, act)?,
        ActionKind::Copy(act) => file::execute_copy(ctx.root, act)?,
        ActionKind::Systemd(act) => systemd::execute_systemd(ctx.runner, ctx.root, act, ctx.systemd_running)?,
        ActionKind::SetFlag(flag) => ctx.state.set_flag(flag.clone()),
        ActionKind::Shell(act) => {
            let env = build_shell_env(ctx);
            shell::execute_shell(ctx.runner, act, &env)?;
        }
    }

    Ok(true)
}

pub fn install_with_backend(
    backend: Backend,
    packages: &[String],
    opts: &InstallOptions,
    pacman: &PacmanBackend<'_>,
    ctx: &mut ActionContext<'_>,
) -> Result<(), AppError> {
    match backend {
        Backend::Pacman => {
            ctx.used_backends.pacman = true;
            pacman.install(packages, opts)
        }
        Backend::Aur => {
            let aur = make_aur_backend(ctx, None)?;
            ctx.used_backends.aur = true;
            aur.install(packages, opts)
        }
        Backend::Flatpak => {
            let flatpak = make_flatpak_backend(ctx, None)?;
            ctx.used_backends.flatpak = true;
            flatpak.install(packages, opts)
        }
        Backend::Archive | Backend::None => Err(AppError::SpecValidation(format!(
            "backend '{backend:?}' cannot install named repo packages"
        ))),
    }
}

pub fn make_aur_backend<'a>(ctx: &ActionContext<'a>, user_override: Option<&str>) -> Result<AurBackend<'a>, AppError> {
    let helper_bin = ctx
        .tools
        .aur_bin
        .as_ref()
        .ok_or_else(|| AppError::Preflight("no AUR helper (paru-static/paru/yay) found on system".to_owned()))?;
    let helper_kind = ctx
        .tools
        .aur_kind
        .ok_or_else(|| AppError::Preflight("unable to determine AUR helper kind".to_owned()))?;
    let user = user_override
        .or(ctx.tools.aur_user.as_deref())
        .or_else(|| ctx.vars.get("user"))
        .ok_or_else(|| {
            AppError::Preflight("AUR action requires a non-root user (vars.user or tools.aur.user)".to_owned())
        })?;
    AurBackend::new(ctx.runner, helper_bin, helper_kind, &ctx.tools.pacman_bin, user)
}

pub fn make_flatpak_backend<'a>(
    ctx: &ActionContext<'a>,
    user_override: Option<&str>,
) -> Result<FlatpakBackend<'a>, AppError> {
    let flatpak_bin = ctx
        .tools
        .flatpak_bin
        .as_ref()
        .ok_or_else(|| AppError::Preflight("flatpak binary not found on system".to_owned()))?;
    let user = user_override
        .map(ToOwned::to_owned)
        .or_else(|| ctx.vars.get("user").map(ToOwned::to_owned));
    Ok(FlatpakBackend::new(ctx.runner, flatpak_bin, user))
}
