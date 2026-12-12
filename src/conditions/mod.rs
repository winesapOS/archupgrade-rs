use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

use crate::alpm_db::LocalAlpmDb;
use crate::error::AppError;
use crate::spec::schema::{Condition, FileContainsCheck, PackageMatcher, VarCheck};
use crate::spec::vars::VarContext;
use crate::sysinfo::DistroInfo;

pub trait SystemProbe {
    fn command_exists(&self, command: &str) -> bool;
    fn service_enabled(&self, unit: &str) -> bool;
    fn service_active(&self, unit: &str) -> bool;
    fn command_succeeds(&self, shell_command: &str) -> bool;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RealSystemProbe;

impl SystemProbe for RealSystemProbe {
    fn command_exists(&self, command: &str) -> bool {
        let candidate = Path::new(command);
        if candidate.components().count() > 1 {
            return is_executable_file(candidate);
        }
        let Some(path_var) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(command)))
    }

    fn service_enabled(&self, unit: &str) -> bool {
        Command::new("systemctl")
            .args(["--quiet", "is-enabled", unit])
            .status()
            .is_ok_and(|s| s.success())
    }

    fn service_active(&self, unit: &str) -> bool {
        Command::new("systemctl")
            .args(["--quiet", "is-active", unit])
            .status()
            .is_ok_and(|s| s.success())
    }

    fn command_succeeds(&self, shell_command: &str) -> bool {
        Command::new("/bin/sh")
            .args(["-c", shell_command])
            .status()
            .is_ok_and(|s| s.success())
    }
}

pub struct EvalContext<'a> {
    pub root: &'a Path,
    pub distro: &'a DistroInfo,
    pub alpm_db: &'a LocalAlpmDb,
    pub vars: &'a VarContext,
    pub flags: &'a BTreeSet<String>,
    pub probe: &'a dyn SystemProbe,
}

#[must_use]
pub fn resolve_rooted_path(root: &Path, path: &str) -> PathBuf {
    if root == Path::new("/") {
        return PathBuf::from(path);
    }
    let stripped = path.trim_start_matches('/');
    root.join(stripped)
}

pub fn evaluate_condition(cond: &Condition, ctx: &EvalContext<'_>) -> Result<bool, AppError> {
    match cond {
        Condition::Distro(list) => Ok(list.as_slice().iter().any(|d| ctx.distro.matches_distro(d))),
        Condition::DistroLike(list) => Ok(list.as_slice().iter().any(|d| ctx.distro.matches_distro_like(d))),
        Condition::PackageInstalled(matcher) => eval_package_installed(matcher, ctx.alpm_db),
        Condition::PackageNotInstalled(matcher) => Ok(!eval_package_installed(matcher, ctx.alpm_db)?),
        Condition::PackageVersion(check) => Ok(ctx.alpm_db.matches_version(&check.name, check.op, &check.version)),
        Condition::FileExists(path) => Ok(path_exists_under_root(ctx.root, path)),
        Condition::FileNotExists(path) => Ok(!path_exists_under_root(ctx.root, path)),
        Condition::FileContains(check) => eval_file_contains(ctx.root, check),
        Condition::FileNotContains(check) => Ok(!eval_file_contains(ctx.root, check)?),
        Condition::CommandExists(cmd) => Ok(ctx.probe.command_exists(cmd)),
        Condition::ServiceEnabled(unit) => Ok(ctx.probe.service_enabled(unit)),
        Condition::ServiceActive(unit) => Ok(ctx.probe.service_active(unit)),
        Condition::Flag(flag) => Ok(ctx.flags.contains(flag)),
        Condition::Var(check) => Ok(eval_var_check(check, ctx.vars)),
        Condition::CommandSucceeds(cmd) => Ok(ctx.probe.command_succeeds(cmd)),
        Condition::All(items) => {
            for item in items {
                if !evaluate_condition(item, ctx)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Condition::Any(items) => {
            for item in items {
                if evaluate_condition(item, ctx)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Condition::Not(inner) => Ok(!evaluate_condition(inner, ctx)?),
    }
}

fn eval_package_installed(matcher: &PackageMatcher, db: &LocalAlpmDb) -> Result<bool, AppError> {
    match matcher {
        PackageMatcher::Exact(name) => Ok(db.is_installed(name)),
        PackageMatcher::Regex(pattern) => {
            let re = Regex::new(&pattern.regex)
                .map_err(|err| AppError::SpecValidation(format!("invalid package regex: {err}")))?;
            Ok(db.any_matching_regex(&re))
        }
    }
}

fn path_exists_under_root(root: &Path, path: &str) -> bool {
    let resolved = resolve_rooted_path(root, path);
    std::fs::symlink_metadata(&resolved).is_ok()
}

fn eval_file_contains(root: &Path, check: &FileContainsCheck) -> Result<bool, AppError> {
    let resolved = resolve_rooted_path(root, &check.path);
    let content = match std::fs::read_to_string(&resolved) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(AppError::io(&resolved, err)),
    };

    if check.regex {
        let re = Regex::new(&check.pattern)
            .map_err(|err| AppError::SpecValidation(format!("invalid file_contains regex: {err}")))?;
        Ok(content.lines().any(|line| re.is_match(line)) || re.is_match(&content))
    } else {
        Ok(content.contains(&check.pattern))
    }
}

fn eval_var_check(check: &VarCheck, vars: &VarContext) -> bool {
    let actual = vars.get(&check.name);
    if let Some(expected) = &check.eq {
        if actual != Some(expected.as_str()) {
            return false;
        }
    }
    if let Some(forbidden) = &check.neq {
        if actual == Some(forbidden.as_str()) {
            return false;
        }
    }
    true
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::spec::schema::{PackageVersionCheck, RegexPattern, StringOrList, VersionOp};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-cond-{label}-{}-{id}", std::process::id());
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

    struct MockProbe {
        commands: HashSet<String>,
        enabled_services: HashSet<String>,
        active_services: HashSet<String>,
        passing_shell: HashSet<String>,
    }

    impl SystemProbe for MockProbe {
        fn command_exists(&self, command: &str) -> bool {
            self.commands.contains(command)
        }

        fn service_enabled(&self, unit: &str) -> bool {
            self.enabled_services.contains(unit)
        }

        fn service_active(&self, unit: &str) -> bool {
            self.active_services.contains(unit)
        }

        fn command_succeeds(&self, shell_command: &str) -> bool {
            self.passing_shell.contains(shell_command)
        }
    }

    #[test]
    fn evaluates_all_predicates_and_boolean_combinators() {
        let root = TempDir::new("all");
        let local_dir = root.0.join("var/lib/pacman/local");
        std::fs::create_dir_all(local_dir.join("pacman-6.1.0-3")).expect("mkdir pacman");
        std::fs::write(
            local_dir.join("pacman-6.1.0-3/desc"),
            "%NAME%\npacman\n\n%VERSION%\n6.1.0-3\n",
        )
        .expect("write pacman desc");
        std::fs::create_dir_all(local_dir.join("electron28-28.0.0-1")).expect("mkdir electron");
        std::fs::write(
            local_dir.join("electron28-28.0.0-1/desc"),
            "%NAME%\nelectron28\n\n%VERSION%\n28.0.0-1\n",
        )
        .expect("write electron desc");

        std::fs::create_dir_all(root.0.join("etc")).expect("mkdir etc");
        std::fs::write(root.0.join("etc/gai.conf"), "precedence ::ffff:0:0/96  100\n").expect("write gai.conf");

        let db = LocalAlpmDb::load_from_root(&root.0).expect("load db");
        let distro = DistroInfo {
            id: "manjaro".to_owned(),
            id_like: vec!["arch".to_owned()],
            ..DistroInfo::default()
        };
        let mut vars = VarContext::new();
        vars.insert("image_type", "performance");
        let mut flags = BTreeSet::new();
        flags.insert("reinstall_fatx".to_owned());

        let probe = MockProbe {
            commands: HashSet::from(["flatpak".to_owned()]),
            enabled_services: HashSet::from(["iwd".to_owned()]),
            active_services: HashSet::from(["packagekit".to_owned()]),
            passing_shell: HashSet::from(["check-mac".to_owned()]),
        };

        let ctx = EvalContext {
            root: &root.0,
            distro: &distro,
            alpm_db: &db,
            vars: &vars,
            flags: &flags,
            probe: &probe,
        };

        assert!(evaluate_condition(&Condition::Distro(StringOrList::Single("manjaro".into())), &ctx).expect("ok"));
        assert!(evaluate_condition(&Condition::DistroLike(StringOrList::Single("arch".into())), &ctx).expect("ok"));
        assert!(
            evaluate_condition(
                &Condition::PackageInstalled(PackageMatcher::Regex(RegexPattern {
                    regex: "^electron[0-9]+".into()
                })),
                &ctx
            )
            .expect("ok")
        );
        assert!(
            evaluate_condition(
                &Condition::PackageNotInstalled(PackageMatcher::Exact("linux-firmware-broadcom".into())),
                &ctx
            )
            .expect("ok")
        );
        assert!(
            evaluate_condition(
                &Condition::All(vec![
                    Condition::PackageVersion(PackageVersionCheck {
                        name: "pacman".into(),
                        op: VersionOp::Gte,
                        version: "6.1.0".into(),
                    }),
                    Condition::PackageVersion(PackageVersionCheck {
                        name: "pacman".into(),
                        op: VersionOp::Lt,
                        version: "6.1.1".into(),
                    }),
                ]),
                &ctx
            )
            .expect("ok")
        );
        assert!(evaluate_condition(&Condition::FileExists("/etc/gai.conf".into()), &ctx).expect("ok"));
        assert!(evaluate_condition(&Condition::FileNotExists("/etc/missing.conf".into()), &ctx).expect("ok"));
        assert!(
            evaluate_condition(
                &Condition::FileContains(FileContainsCheck {
                    path: "/etc/gai.conf".into(),
                    pattern: "^precedence ::ffff:0:0/96  100$".into(),
                    regex: true,
                }),
                &ctx
            )
            .expect("ok")
        );
        assert!(
            evaluate_condition(
                &Condition::FileNotContains(FileContainsCheck {
                    path: "/etc/nonexistent".into(),
                    pattern: "anything".into(),
                    regex: false,
                }),
                &ctx
            )
            .expect("ok")
        );
        assert!(evaluate_condition(&Condition::CommandExists("flatpak".into()), &ctx).expect("ok"));
        assert!(evaluate_condition(&Condition::ServiceEnabled("iwd".into()), &ctx).expect("ok"));
        assert!(evaluate_condition(&Condition::ServiceActive("packagekit".into()), &ctx).expect("ok"));
        assert!(evaluate_condition(&Condition::Flag("reinstall_fatx".into()), &ctx).expect("ok"));
        assert!(
            evaluate_condition(
                &Condition::Var(VarCheck {
                    name: "image_type".into(),
                    eq: None,
                    neq: Some("minimal".into()),
                }),
                &ctx
            )
            .expect("ok")
        );
        assert!(evaluate_condition(&Condition::CommandSucceeds("check-mac".into()), &ctx).expect("ok"));
        assert!(
            !evaluate_condition(
                &Condition::Not(Box::new(Condition::Flag("reinstall_fatx".into()))),
                &ctx
            )
            .expect("ok")
        );
        assert!(
            evaluate_condition(
                &Condition::Any(vec![
                    Condition::Distro(StringOrList::Single("steamos".into())),
                    Condition::Distro(StringOrList::Single("manjaro".into())),
                ]),
                &ctx
            )
            .expect("ok")
        );
    }
}
