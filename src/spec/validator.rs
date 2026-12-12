use std::collections::HashSet;

use regex::Regex;

use crate::error::AppError;
use crate::spec::loader::{LoadedSpec, ResolvedSpecGraph};
use crate::spec::schema::{
    ActionEntry, ActionKind, ArchivePackage, ArchiveSource, Condition, FileContainsCheck, FileDownloadAction,
    HashAlgorithm, HookStep, IniEditAction, IniOp, PackageEntry, PackageMatcher, PhaseSpec, RawSpec, SystemdOp,
    TextEditAction, TextEditOp,
};

pub fn validate_graph(graph: &ResolvedSpecGraph) -> Result<(), AppError> {
    for loaded in &graph.specs {
        validate_loaded_spec(loaded)?;
    }
    Ok(())
}

pub fn validate_loaded_spec(loaded: &LoadedSpec) -> Result<(), AppError> {
    validate_raw_spec(&loaded.raw)
        .map_err(|err| AppError::SpecValidation(format!("in '{}': {err}", loaded.origin.display_label())))
}

pub fn validate_raw_spec(spec: &RawSpec) -> Result<(), AppError> {
    if let Some(self_update) = &spec.self_update {
        if self_update.enabled {
            let Some(url) = self_update.manifest_url.as_deref() else {
                return Err(AppError::SpecValidation(
                    "self_update.manifest_url is required when self_update.enabled is true".to_owned(),
                ));
            };
            validate_url(url, &["https://", "http://"], "self_update.manifest_url")?;
        }
    }

    if let Some(preflight) = &spec.preflight {
        if let Some(tools) = &preflight.tools {
            if let Some(pacman) = &tools.pacman_static {
                if let Some(boot) = &pacman.bootstrap {
                    validate_archive_source(boot, "preflight.tools.pacman_static.bootstrap")?;
                }
            }
        }
    }

    if let Some(upgrade) = &spec.upgrade {
        let mut phase_names = HashSet::with_capacity(upgrade.phases.len());
        for phase in &upgrade.phases {
            if phase.name.trim().is_empty() {
                return Err(AppError::SpecValidation("phase name must not be empty".to_owned()));
            }
            if !phase_names.insert(phase.name.as_str()) {
                return Err(AppError::SpecValidation(format!(
                    "duplicate phase name '{}'",
                    phase.name
                )));
            }
            validate_phase(phase)?;
        }
    }

    if let Some(finalize) = &spec.finalize {
        if let Some(verify) = &finalize.verify {
            for cond in &verify.assertions {
                validate_condition(cond)?;
            }
        }
    }

    Ok(())
}

fn validate_phase(phase: &PhaseSpec) -> Result<(), AppError> {
    if let Some(cond) = &phase.when {
        validate_condition(cond)?;
    }
    for hook in &phase.preinstall {
        if let HookStep::Action(entry) = hook {
            validate_action_entry(entry)?;
        }
    }
    for pkg in &phase.packages {
        if let PackageEntry::Archive(archive) = pkg {
            validate_archive_package(archive, &phase.name)?;
        }
    }
    for action in &phase.actions {
        validate_action_entry(action)?;
    }
    for hook in &phase.postinstall {
        if let HookStep::Action(entry) = hook {
            validate_action_entry(entry)?;
        }
    }
    Ok(())
}

fn validate_archive_package(pkg: &ArchivePackage, phase_name: &str) -> Result<(), AppError> {
    if pkg.name.trim().is_empty() {
        return Err(AppError::SpecValidation(format!(
            "phase '{phase_name}' has an archive package with an empty name"
        )));
    }
    validate_url(&pkg.url, &["https://", "http://", "file://"], &pkg.name)?;
    validate_hash(&pkg.hash, pkg.hash_algorithm, &pkg.name)?;
    Ok(())
}

fn validate_archive_source(src: &ArchiveSource, label: &str) -> Result<(), AppError> {
    validate_url(&src.url, &["https://", "http://", "file://"], label)?;
    validate_hash(&src.hash, src.hash_algorithm, label)?;
    Ok(())
}

fn validate_url(url: &str, allowed_schemes: &[&str], label: &str) -> Result<(), AppError> {
    if contains_template(url) {
        return Ok(());
    }
    if !allowed_schemes.iter().any(|scheme| url.starts_with(scheme)) {
        return Err(AppError::SpecValidation(format!(
            "invalid url '{url}' for {label}; expected one of {}",
            allowed_schemes.join(", ")
        )));
    }
    Ok(())
}

fn validate_hash(hash: &str, algorithm: HashAlgorithm, label: &str) -> Result<(), AppError> {
    if hash.trim().is_empty() {
        return Err(AppError::SpecValidation(format!(
            "missing integrity hash for '{label}'"
        )));
    }
    if contains_template(hash) {
        return Ok(());
    }
    let expected_len = match algorithm {
        HashAlgorithm::Sha256 | HashAlgorithm::Blake3 => 64,
        HashAlgorithm::Sha512 => 128,
    };
    let is_hex = hash.bytes().all(|b| b.is_ascii_hexdigit());
    if hash.len() != expected_len || !is_hex {
        return Err(AppError::SpecValidation(format!(
            "invalid {algorithm:?} hash for '{label}': expected {expected_len} hex chars"
        )));
    }
    Ok(())
}

fn validate_condition(cond: &Condition) -> Result<(), AppError> {
    match cond {
        Condition::PackageInstalled(PackageMatcher::Regex(p))
        | Condition::PackageNotInstalled(PackageMatcher::Regex(p)) => {
            validate_regex(&p.regex, "package regex")?;
        }
        Condition::PackageVersion(check) => {
            if check.name.trim().is_empty() || check.version.trim().is_empty() {
                return Err(AppError::SpecValidation(
                    "package_version requires non-empty name and version".to_owned(),
                ));
            }
        }
        Condition::FileContains(FileContainsCheck { path, pattern, regex })
        | Condition::FileNotContains(FileContainsCheck { path, pattern, regex }) => {
            if path.trim().is_empty() || pattern.is_empty() {
                return Err(AppError::SpecValidation(
                    "file_contains requires non-empty path and pattern".to_owned(),
                ));
            }
            if *regex {
                validate_regex(pattern, "file_contains pattern")?;
            }
        }
        Condition::Var(check) => {
            if check.name.trim().is_empty() || (check.eq.is_none() && check.neq.is_none()) {
                return Err(AppError::SpecValidation(
                    "var condition requires non-empty name and at least eq or neq".to_owned(),
                ));
            }
        }
        Condition::All(items) | Condition::Any(items) => {
            if items.is_empty() {
                return Err(AppError::SpecValidation(
                    "all/any condition list must not be empty".to_owned(),
                ));
            }
            for item in items {
                validate_condition(item)?;
            }
        }
        Condition::Not(inner) => validate_condition(inner)?,
        _ => {}
    }
    Ok(())
}

fn validate_action_entry(entry: &ActionEntry) -> Result<(), AppError> {
    if let Some(cond) = &entry.when {
        validate_condition(cond)?;
    }
    match &entry.action {
        ActionKind::PackageInstall(act) => {
            if act.packages.is_empty() {
                return Err(AppError::SpecValidation(
                    "package_install requires at least one package".to_owned(),
                ));
            }
        }
        ActionKind::PackageRemove(act) => {
            if act.packages.is_empty() {
                return Err(AppError::SpecValidation(
                    "package_remove requires at least one package".to_owned(),
                ));
            }
            if act.nodeps > 2 {
                return Err(AppError::SpecValidation(format!(
                    "package_remove.nodeps must be 0, 1, or 2 (got {})",
                    act.nodeps
                )));
            }
        }
        ActionKind::PackageReplace(act) => {
            if act.remove.is_empty() || act.install.is_empty() {
                return Err(AppError::SpecValidation(
                    "package_replace requires non-empty remove and install lists".to_owned(),
                ));
            }
            if act.remove_nodeps > 2 {
                return Err(AppError::SpecValidation(format!(
                    "package_replace.remove_nodeps must be 0, 1, or 2 (got {})",
                    act.remove_nodeps
                )));
            }
        }
        ActionKind::IniEdit(IniEditAction { path, ops }) => {
            if path.trim().is_empty() || ops.is_empty() {
                return Err(AppError::SpecValidation(
                    "ini_edit requires non-empty path and at least one op".to_owned(),
                ));
            }
            for op in ops {
                if let IniOp::EnsureSection(sec) = op {
                    if sec.before.is_some() && sec.after.is_some() {
                        return Err(AppError::SpecValidation(format!(
                            "ini_edit ensure_section '{}' cannot set both before and after",
                            sec.section
                        )));
                    }
                }
            }
        }
        ActionKind::TextEdit(act) => validate_text_edit(act)?,
        ActionKind::FileDownload(FileDownloadAction {
            url,
            path,
            sha256,
            sha512,
            blake3,
            ..
        }) => {
            if path.trim().is_empty() {
                return Err(AppError::SpecValidation("file_download requires a path".to_owned()));
            }
            validate_url(url, &["https://", "http://"], path)?;
            if let Some(h) = sha256 {
                validate_hash(h, HashAlgorithm::Sha256, path)?;
            }
            if let Some(h) = sha512 {
                validate_hash(h, HashAlgorithm::Sha512, path)?;
            }
            if let Some(h) = blake3 {
                validate_hash(h, HashAlgorithm::Blake3, path)?;
            }
        }
        ActionKind::Systemd(act) => {
            if act.action != SystemdOp::DaemonReload && act.units.is_empty() {
                return Err(AppError::SpecValidation(
                    "systemd action requires at least one unit".to_owned(),
                ));
            }
        }
        ActionKind::SetFlag(flag) if flag.trim().is_empty() => {
            return Err(AppError::SpecValidation("set_flag name must not be empty".to_owned()));
        }
        _ => {}
    }
    Ok(())
}

fn validate_text_edit(act: &TextEditAction) -> Result<(), AppError> {
    if act.path.trim().is_empty() {
        return Err(AppError::SpecValidation(
            "text_edit requires a non-empty path".to_owned(),
        ));
    }
    match act.op {
        TextEditOp::EnsureLine => {
            if act.line.as_deref().is_none_or(str::is_empty) {
                return Err(AppError::SpecValidation(
                    "text_edit ensure_line requires a non-empty line".to_owned(),
                ));
            }
        }
        TextEditOp::RemoveLines => {
            let Some(pattern) = act.pattern.as_deref() else {
                return Err(AppError::SpecValidation(
                    "text_edit remove_lines requires a pattern".to_owned(),
                ));
            };
            if act.regex {
                validate_regex(pattern, "text_edit remove_lines pattern")?;
            }
        }
        TextEditOp::ReplaceRegex => {
            let Some(pattern) = act.pattern.as_deref() else {
                return Err(AppError::SpecValidation(
                    "text_edit replace_regex requires a pattern".to_owned(),
                ));
            };
            if act.replacement.is_none() {
                return Err(AppError::SpecValidation(
                    "text_edit replace_regex requires a replacement".to_owned(),
                ));
            }
            validate_regex(pattern, "text_edit replace_regex pattern")?;
        }
        TextEditOp::WriteIfNotMatching => {
            let Some(pattern) = act.pattern.as_deref() else {
                return Err(AppError::SpecValidation(
                    "text_edit write_if_not_matching requires a pattern".to_owned(),
                ));
            };
            if act.content.is_none() {
                return Err(AppError::SpecValidation(
                    "text_edit write_if_not_matching requires content".to_owned(),
                ));
            }
            if act.regex {
                validate_regex(pattern, "text_edit write_if_not_matching pattern")?;
            }
        }
    }
    Ok(())
}

fn validate_regex(pattern: &str, label: &str) -> Result<(), AppError> {
    if contains_template(pattern) {
        return Ok(());
    }
    Regex::new(pattern)
        .map(|_| ())
        .map_err(|err| AppError::SpecValidation(format!("invalid regex in {label}: {err}")))
}

fn contains_template(input: &str) -> bool {
    input.contains("{{") && input.contains("}}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::parse_raw_spec;

    #[test]
    fn rejects_duplicate_phase_names() {
        let yaml = r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "dup"
    - name: "dup"
"#;
        let spec = parse_raw_spec(yaml).expect("parses");
        let err = validate_raw_spec(&spec).expect_err("duplicate phase name must fail");
        assert!(err.to_string().contains("duplicate phase name 'dup'"));
    }

    #[test]
    fn rejects_invalid_archive_hash_and_accepts_valid_sha256() {
        let bad_yaml = r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "archives"
      packages:
        - name: "pkg"
          url: "https://example.org/pkg.tar.zst"
          hash: "not-a-valid-sha256"
          hash-algorithm: "sha256"
"#;
        let bad_spec = parse_raw_spec(bad_yaml).expect("parses");
        assert!(validate_raw_spec(&bad_spec).is_err());

        let good_hash = "a".repeat(64);
        let good_yaml = format!(
            r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "archives"
      packages:
        - name: "pkg"
          url: "https://example.org/pkg.tar.zst"
          hash: "{good_hash}"
          hash-algorithm: "sha256"
"#
        );
        let good_spec = parse_raw_spec(&good_yaml).expect("parses");
        validate_raw_spec(&good_spec).expect("valid sha256 archive passes");
    }

    #[test]
    fn rejects_invalid_regex_and_out_of_range_nodeps() {
        let bad_regex = r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "bad"
      when:
        package_installed:
          regex: "[unclosed"
"#;
        assert!(validate_raw_spec(&parse_raw_spec(bad_regex).expect("parses")).is_err());

        let bad_nodeps = r#"
version: "1.0.0"
upgrade:
  phases:
    - name: "bad"
      actions:
        - package_remove:
            packages:
              - "foo"
            nodeps: 3
"#;
        assert!(validate_raw_spec(&parse_raw_spec(bad_nodeps).expect("parses")).is_err());
    }
}
