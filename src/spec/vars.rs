use std::collections::BTreeMap;

use crate::cli::VarAssignment;
use crate::error::AppError;
use crate::spec::loader::ResolvedSpecGraph;
use crate::spec::schema::{
    ActionEntry, ActionKind, ArchivePackage, ArchiveSource, Condition, CopyAction, DetailedShellAction,
    FileContainsCheck, FileDownloadAction, FileWriteEntry, FinalizeSpec, HookStep, IniEditAction, IniEnsureSection,
    IniKeyRef, IniOp, IniRenameSection, IniSetKey, PackageEntry, PackageInstallAction, PackageMatcher,
    PackageRemoveAction, PackageReplaceAction, PackageVersionCheck, PhaseSpec, PreflightSpec, RawSpec, RegexPattern,
    ShellAction, StringOrList, SymlinkAction, SystemdAction, TextEditAction, VarCheck,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VarContext {
    values: BTreeMap<String, String>,
}

impl VarContext {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.values.insert(key.into(), value.into());
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    #[must_use]
    pub fn from_graph_and_overrides(
        graph: &ResolvedSpecGraph,
        builtins: &BTreeMap<String, String>,
        cli_overrides: &[VarAssignment],
    ) -> Self {
        let mut values = BTreeMap::new();
        for loaded in &graph.specs {
            for (k, v) in &loaded.raw.vars {
                values.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in builtins {
            values.insert(k.clone(), v.clone());
        }
        for assignment in cli_overrides {
            values.insert(assignment.key.clone(), assignment.value.clone());
        }
        Self { values }
    }
}

pub fn interpolate_str(input: &str, vars: &VarContext) -> Result<String, AppError> {
    if !input.contains("{{") {
        return Ok(input.to_owned());
    }

    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("{{") {
        result.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            return Err(AppError::SpecValidation(format!(
                "unclosed variable template in '{input}'"
            )));
        };
        let key = after_open[..end].trim();
        if key.is_empty() {
            return Err(AppError::SpecValidation(format!(
                "empty variable placeholder in '{input}'"
            )));
        }
        let Some(value) = vars.get(key) else {
            return Err(AppError::SpecValidation(format!(
                "undefined variable '{key}' in '{input}'"
            )));
        };
        result.push_str(value);
        rest = &after_open[end + 2..];
    }

    result.push_str(rest);
    Ok(result)
}

fn interpolate_opt(input: Option<&str>, vars: &VarContext) -> Result<Option<String>, AppError> {
    input.map(|s| interpolate_str(s, vars)).transpose()
}

fn interpolate_vec(items: &[String], vars: &VarContext) -> Result<Vec<String>, AppError> {
    items.iter().map(|s| interpolate_str(s, vars)).collect()
}

pub fn interpolate_raw_spec(spec: &RawSpec, vars: &VarContext) -> Result<RawSpec, AppError> {
    let mut out = spec.clone();

    if let Some(self_update) = &mut out.self_update {
        self_update.manifest_url = interpolate_opt(self_update.manifest_url.as_deref(), vars)?;
    }

    if let Some(preflight) = &mut out.preflight {
        interpolate_preflight(preflight, vars)?;
    }

    if let Some(upgrade) = &mut out.upgrade {
        upgrade.required_space = interpolate_opt(upgrade.required_space.as_deref(), vars)?;
        for phase in &mut upgrade.phases {
            interpolate_phase(phase, vars)?;
        }
    }

    if let Some(finalize) = &mut out.finalize {
        interpolate_finalize(finalize, vars)?;
    }

    Ok(out)
}

fn interpolate_preflight(preflight: &mut PreflightSpec, vars: &VarContext) -> Result<(), AppError> {
    preflight.required_space = interpolate_opt(preflight.required_space.as_deref(), vars)?;
    if let Some(conn) = &mut preflight.connectivity {
        conn.url = interpolate_opt(conn.url.as_deref(), vars)?;
        conn.expected_body = interpolate_opt(conn.expected_body.as_deref(), vars)?;
    }
    if let Some(tools) = &mut preflight.tools {
        if let Some(pacman) = &mut tools.pacman_static {
            pacman.path = interpolate_opt(pacman.path.as_deref(), vars)?;
            pacman.min_version = interpolate_opt(pacman.min_version.as_deref(), vars)?;
            if let Some(boot) = &mut pacman.bootstrap {
                interpolate_archive_source(boot, vars)?;
            }
        }
        if let Some(aur) = &mut tools.aur {
            aur.prefer = interpolate_vec(&aur.prefer, vars)?;
            aur.user = interpolate_opt(aur.user.as_deref(), vars)?;
        }
    }
    Ok(())
}

fn interpolate_archive_source(src: &mut ArchiveSource, vars: &VarContext) -> Result<(), AppError> {
    src.url = interpolate_str(&src.url, vars)?;
    src.hash = interpolate_str(&src.hash, vars)?;
    Ok(())
}

fn interpolate_phase(phase: &mut PhaseSpec, vars: &VarContext) -> Result<(), AppError> {
    phase.message = interpolate_opt(phase.message.as_deref(), vars)?;
    if let Some(cond) = &mut phase.when {
        interpolate_condition(cond, vars)?;
    }
    for hook in &mut phase.preinstall {
        interpolate_hook(hook, vars)?;
    }
    for pkg in &mut phase.packages {
        match pkg {
            PackageEntry::Name(name) => *name = interpolate_str(name, vars)?,
            PackageEntry::Archive(ArchivePackage { name, url, hash, .. }) => {
                *name = interpolate_str(name, vars)?;
                *url = interpolate_str(url, vars)?;
                *hash = interpolate_str(hash, vars)?;
            }
        }
    }
    for action in &mut phase.actions {
        interpolate_action_entry(action, vars)?;
    }
    for hook in &mut phase.postinstall {
        interpolate_hook(hook, vars)?;
    }
    Ok(())
}

fn interpolate_hook(hook: &mut HookStep, vars: &VarContext) -> Result<(), AppError> {
    match hook {
        HookStep::Shell(cmd) => *cmd = interpolate_str(cmd, vars)?,
        HookStep::Action(entry) => interpolate_action_entry(entry, vars)?,
    }
    Ok(())
}

fn interpolate_condition(cond: &mut Condition, vars: &VarContext) -> Result<(), AppError> {
    match cond {
        Condition::Distro(v) | Condition::DistroLike(v) => interpolate_string_or_list(v, vars)?,
        Condition::PackageInstalled(m) | Condition::PackageNotInstalled(m) => match m {
            PackageMatcher::Exact(s) => *s = interpolate_str(s, vars)?,
            PackageMatcher::Regex(RegexPattern { regex }) => *regex = interpolate_str(regex, vars)?,
        },
        Condition::PackageVersion(PackageVersionCheck { name, version, .. }) => {
            *name = interpolate_str(name, vars)?;
            *version = interpolate_str(version, vars)?;
        }
        Condition::FileExists(s)
        | Condition::FileNotExists(s)
        | Condition::CommandExists(s)
        | Condition::ServiceEnabled(s)
        | Condition::ServiceActive(s)
        | Condition::Flag(s)
        | Condition::CommandSucceeds(s) => *s = interpolate_str(s, vars)?,
        Condition::FileContains(FileContainsCheck { path, pattern, .. })
        | Condition::FileNotContains(FileContainsCheck { path, pattern, .. }) => {
            *path = interpolate_str(path, vars)?;
            *pattern = interpolate_str(pattern, vars)?;
        }
        Condition::Var(VarCheck { name, eq, neq }) => {
            *name = interpolate_str(name, vars)?;
            *eq = interpolate_opt(eq.as_deref(), vars)?;
            *neq = interpolate_opt(neq.as_deref(), vars)?;
        }
        Condition::All(items) | Condition::Any(items) => {
            for item in items {
                interpolate_condition(item, vars)?;
            }
        }
        Condition::Not(inner) => interpolate_condition(inner, vars)?,
    }
    Ok(())
}

fn interpolate_string_or_list(val: &mut StringOrList, vars: &VarContext) -> Result<(), AppError> {
    match val {
        StringOrList::Single(s) => *s = interpolate_str(s, vars)?,
        StringOrList::List(items) => *items = interpolate_vec(items, vars)?,
    }
    Ok(())
}

fn interpolate_action_entry(entry: &mut ActionEntry, vars: &VarContext) -> Result<(), AppError> {
    if let Some(cond) = &mut entry.when {
        interpolate_condition(cond, vars)?;
    }
    match &mut entry.action {
        ActionKind::PackageInstall(PackageInstallAction {
            packages,
            overwrite_glob,
            ..
        }) => {
            *packages = interpolate_vec(packages, vars)?;
            *overwrite_glob = interpolate_opt(overwrite_glob.as_deref(), vars)?;
        }
        ActionKind::PackageRemove(PackageRemoveAction { packages, .. }) => {
            *packages = interpolate_vec(packages, vars)?;
        }
        ActionKind::PackageReplace(PackageReplaceAction { remove, install, .. }) => {
            *remove = interpolate_vec(remove, vars)?;
            *install = interpolate_vec(install, vars)?;
        }
        ActionKind::SystemUpgrade(act) => {
            act.retry_overwrite_glob = interpolate_opt(act.retry_overwrite_glob.as_deref(), vars)?;
        }
        ActionKind::RemoveOrphans(_)
        | ActionKind::PacmanRepair(_)
        | ActionKind::RefreshMirrors(_)
        | ActionKind::FixPacmanPermissions(_) => {}
        ActionKind::KeyringRefresh(act) => {
            act.recv_keys = interpolate_vec(&act.recv_keys, vars)?;
            act.lsign_keys = interpolate_vec(&act.lsign_keys, vars)?;
            act.populate = interpolate_vec(&act.populate, vars)?;
        }
        ActionKind::AurUpgrade(act) => {
            act.retry_overwrite_glob = interpolate_opt(act.retry_overwrite_glob.as_deref(), vars)?;
            act.user = interpolate_opt(act.user.as_deref(), vars)?;
        }
        ActionKind::FlatpakUpgrade(act) => {
            act.user = interpolate_opt(act.user.as_deref(), vars)?;
        }
        ActionKind::IniEdit(IniEditAction { path, ops }) => {
            *path = interpolate_str(path, vars)?;
            for op in ops {
                interpolate_ini_op(op, vars)?;
            }
        }
        ActionKind::TextEdit(TextEditAction {
            path,
            pattern,
            line,
            replacement,
            content,
            ..
        }) => {
            *path = interpolate_str(path, vars)?;
            *pattern = interpolate_opt(pattern.as_deref(), vars)?;
            *line = interpolate_opt(line.as_deref(), vars)?;
            *replacement = interpolate_opt(replacement.as_deref(), vars)?;
            *content = interpolate_opt(content.as_deref(), vars)?;
        }
        ActionKind::FileWrite(entry) => interpolate_file_write(entry, vars)?,
        ActionKind::FileRemove(paths) => *paths = interpolate_vec(paths, vars)?,
        ActionKind::FileDownload(FileDownloadAction {
            url,
            path,
            sha256,
            sha512,
            blake3,
            mode,
        }) => {
            *url = interpolate_str(url, vars)?;
            *path = interpolate_str(path, vars)?;
            *sha256 = interpolate_opt(sha256.as_deref(), vars)?;
            *sha512 = interpolate_opt(sha512.as_deref(), vars)?;
            *blake3 = interpolate_opt(blake3.as_deref(), vars)?;
            *mode = interpolate_opt(mode.as_deref(), vars)?;
        }
        ActionKind::Symlink(SymlinkAction { target, link, .. }) => {
            *target = interpolate_str(target, vars)?;
            *link = interpolate_str(link, vars)?;
        }
        ActionKind::Copy(CopyAction { from, to, mode, owner }) => {
            *from = interpolate_str(from, vars)?;
            *to = interpolate_str(to, vars)?;
            *mode = interpolate_opt(mode.as_deref(), vars)?;
            *owner = interpolate_opt(owner.as_deref(), vars)?;
        }
        ActionKind::Systemd(SystemdAction { units, .. }) => {
            *units = interpolate_vec(units, vars)?;
        }
        ActionKind::SetFlag(flag) => *flag = interpolate_str(flag, vars)?,
        ActionKind::Shell(shell) => match shell {
            ShellAction::Simple(cmd) => *cmd = interpolate_str(cmd, vars)?,
            ShellAction::Detailed(DetailedShellAction { command, as_user, .. }) => {
                *command = interpolate_str(command, vars)?;
                *as_user = interpolate_opt(as_user.as_deref(), vars)?;
            }
        },
    }
    Ok(())
}

fn interpolate_ini_op(op: &mut IniOp, vars: &VarContext) -> Result<(), AppError> {
    match op {
        IniOp::SetKey(IniSetKey {
            section, key, value, ..
        }) => {
            *section = interpolate_str(section, vars)?;
            *key = interpolate_str(key, vars)?;
            *value = interpolate_str(value, vars)?;
        }
        IniOp::EnableFlag(IniKeyRef { section, key })
        | IniOp::DisableFlag(IniKeyRef { section, key })
        | IniOp::DeleteKey(IniKeyRef { section, key }) => {
            *section = interpolate_str(section, vars)?;
            *key = interpolate_str(key, vars)?;
        }
        IniOp::DeleteSection(s) => *s = interpolate_str(s, vars)?,
        IniOp::RenameSection(IniRenameSection { from, to }) => {
            *from = interpolate_str(from, vars)?;
            *to = interpolate_str(to, vars)?;
        }
        IniOp::EnsureSection(IniEnsureSection { section, before, after }) => {
            *section = interpolate_str(section, vars)?;
            *before = interpolate_opt(before.as_deref(), vars)?;
            *after = interpolate_opt(after.as_deref(), vars)?;
        }
    }
    Ok(())
}

fn interpolate_file_write(entry: &mut FileWriteEntry, vars: &VarContext) -> Result<(), AppError> {
    entry.path = interpolate_str(&entry.path, vars)?;
    entry.content = interpolate_str(&entry.content, vars)?;
    entry.mode = interpolate_opt(entry.mode.as_deref(), vars)?;
    entry.owner = interpolate_opt(entry.owner.as_deref(), vars)?;
    Ok(())
}

fn interpolate_finalize(finalize: &mut FinalizeSpec, vars: &VarContext) -> Result<(), AppError> {
    finalize.shell = interpolate_vec(&finalize.shell, vars)?;
    for entry in &mut finalize.file_write {
        interpolate_file_write(entry, vars)?;
    }
    finalize.file_remove = interpolate_vec(&finalize.file_remove, vars)?;
    if let Some(verify) = &mut finalize.verify {
        for cond in &mut verify.assertions {
            interpolate_condition(cond, vars)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::loader::{LoadedSpec, SpecOrigin};
    use crate::spec::parse_raw_spec;

    #[test]
    fn interpolates_variables_and_preserves_pacman_tokens() {
        let mut vars = VarContext::new();
        vars.insert("archupgrade_bin", "/usr/bin/archupgrade");
        vars.insert("user", "winesap");

        let rendered = interpolate_str("{{archupgrade_bin}} download -o %o %u --user {{ user }}", &vars)
            .expect("interpolation should succeed");
        assert_eq!(rendered, "/usr/bin/archupgrade download -o %o %u --user winesap");
    }

    #[test]
    fn rejects_undefined_and_unclosed_templates() {
        let vars = VarContext::new();
        assert!(interpolate_str("hello {{missing}}", &vars).is_err());
        assert!(interpolate_str("hello {{unclosed", &vars).is_err());
        assert!(interpolate_str("hello {{}}", &vars).is_err());
    }

    #[test]
    fn cli_overrides_take_precedence_over_spec_defaults() {
        let spec = parse_raw_spec("version: \"1.0.0\"\nvars:\n  user: \"default\"\n").expect("valid spec");
        let graph = ResolvedSpecGraph {
            specs: vec![LoadedSpec {
                id: "main".to_owned(),
                origin: SpecOrigin::Remote("test".to_owned()),
                raw: spec,
            }],
        };
        let mut builtins = BTreeMap::new();
        builtins.insert("distro".to_owned(), "arch".to_owned());
        let overrides = vec![VarAssignment {
            key: "user".to_owned(),
            value: "custom".to_owned(),
        }];

        let ctx = VarContext::from_graph_and_overrides(&graph, &builtins, &overrides);
        assert_eq!(ctx.get("user"), Some("custom"));
        assert_eq!(ctx.get("distro"), Some("arch"));
    }
}
