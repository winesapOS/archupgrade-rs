use std::path::PathBuf;

use tracing::warn;

use crate::backends::{
    CommandResult, CommandRunner, CommandSpec, InstallOptions, PackageBackend, PendingUpdates, RemoveOptions,
    UpgradeOptions,
};
use crate::error::AppError;
use crate::tools::AurHelperKind;

pub struct AurBackend<'a> {
    runner: &'a dyn CommandRunner,
    helper_bin: PathBuf,
    helper_kind: AurHelperKind,
    pacman_bin: PathBuf,
    build_user: String,
}

impl<'a> AurBackend<'a> {
    pub fn new(
        runner: &'a dyn CommandRunner,
        helper_bin: impl Into<PathBuf>,
        helper_kind: AurHelperKind,
        pacman_bin: impl Into<PathBuf>,
        build_user: impl Into<String>,
    ) -> Result<Self, AppError> {
        let user = build_user.into();
        if user.trim().is_empty() || user == "root" {
            return Err(AppError::Preflight(
                "aur backend requires a non-root build user".to_owned(),
            ));
        }
        Ok(Self {
            runner,
            helper_bin: helper_bin.into(),
            helper_kind,
            pacman_bin: pacman_bin.into(),
            build_user: user,
        })
    }

    #[must_use]
    pub const fn helper_kind(&self) -> AurHelperKind {
        self.helper_kind
    }

    fn base_args(&self) -> Vec<String> {
        let mut args = vec!["--pacman".to_owned(), self.pacman_bin.display().to_string()];
        if self.helper_kind == AurHelperKind::Paru {
            if let Some(dir) = self.pacman_bin.parent() {
                let sibling_conf = dir.join("pacman-conf-static");
                if sibling_conf.is_file() {
                    args.push("--pacman-conf".to_owned());
                    args.push(sibling_conf.display().to_string());
                }
            }
        }
        args
    }

    fn run_raw(&self, args: &[String]) -> Result<CommandResult, AppError> {
        let spec = CommandSpec::new(self.helper_bin.display().to_string(), args.iter().cloned())
            .with_user(Some(self.build_user.clone()));
        self.runner.run(&spec)
    }

    fn run_checked(&self, args: &[String]) -> Result<CommandResult, AppError> {
        let res = self.run_raw(args)?;
        if !res.success() {
            return Err(AppError::CommandFailed {
                program: format!("{} {}", self.helper_bin.display(), args.join(" ")),
                exit_code: res.exit_code,
                stderr: format_command_failure_detail(&res),
            });
        }
        Ok(res)
    }
}

impl PackageBackend for AurBackend<'_> {
    fn name(&self) -> &'static str {
        "aur"
    }

    fn install(&self, packages: &[String], opts: &InstallOptions) -> Result<(), AppError> {
        if packages.is_empty() {
            return Ok(());
        }
        let mut args = self.base_args();
        args.push("--noconfirm".to_owned());
        args.push("-S".to_owned());
        if opts.needed {
            args.push("--needed".to_owned());
        }
        args.push("--removemake".to_owned());
        if let Some(glob) = &opts.overwrite_glob {
            args.push("--overwrite".to_owned());
            args.push(glob.clone());
        }
        args.extend(packages.iter().cloned());
        self.run_checked(&args)?;
        Ok(())
    }

    fn remove(&self, packages: &[String], opts: &RemoveOptions) -> Result<(), AppError> {
        if packages.is_empty() {
            return Ok(());
        }
        let mut args = self.base_args();
        args.push("-R".to_owned());
        args.push("--noconfirm".to_owned());
        if opts.nosave {
            args.push("-n".to_owned());
        }
        if opts.recursive {
            args.push("-s".to_owned());
        }
        match opts.nodeps {
            1 => args.push("-d".to_owned()),
            2.. => args.push("-dd".to_owned()),
            _ => {}
        }
        args.extend(packages.iter().cloned());
        self.run_checked(&args)?;
        Ok(())
    }

    fn upgrade(&self, opts: &UpgradeOptions) -> Result<(), AppError> {
        let mut args = self.base_args();
        args.push("-Syyu".to_owned());
        args.push("--noconfirm".to_owned());

        let first = self.run_checked(&args);
        let still_pending = self.check_updates().map(|pending| !pending.is_empty()).unwrap_or(true);

        if first.is_ok() && !still_pending {
            return Ok(());
        }

        let Some(glob) = &opts.retry_overwrite_glob else {
            return first.map(|_| ());
        };

        warn!(overwrite = %glob, "retrying AUR upgrade with overwrite glob");
        args.push("--overwrite".to_owned());
        args.push(glob.clone());
        self.run_checked(&args)?;
        Ok(())
    }

    fn clean_cache(&self) -> Result<(), AppError> {
        let mut args = self.base_args();
        args.push("-Scc".to_owned());
        args.push("--noconfirm".to_owned());
        self.run_checked(&args)?;
        Ok(())
    }

    fn check_updates(&self) -> Result<PendingUpdates, AppError> {
        let mut args = self.base_args();
        args.push("-Qua".to_owned());
        let res = self.run_raw(&args)?;

        // Both paru and yay return exit code 1 with empty stdout when no AUR updates exist.
        if !res.success() && res.stdout.trim().is_empty() && res.stderr.trim().is_empty() {
            return Ok(PendingUpdates::none());
        }
        if !res.success() && !res.stderr.trim().is_empty() && res.stdout.trim().is_empty() {
            return Err(AppError::CommandFailed {
                program: format!("{} {}", self.helper_bin.display(), args.join(" ")),
                exit_code: res.exit_code,
                stderr: res.stderr.trim().to_owned(),
            });
        }

        let packages = res
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        Ok(PendingUpdates { packages })
    }
}

fn format_command_failure_detail(res: &CommandResult) -> String {
    let mut detail = res.stderr.trim().to_owned();
    let stdout_tail: Vec<&str> = res
        .stdout
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .rev()
        .take(20)
        .collect();
    if !stdout_tail.is_empty() {
        let tail: String = stdout_tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(&tail);
    }
    detail
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::error::EXIT_PREFLIGHT;

    struct ScriptedRunner {
        calls: Mutex<Vec<CommandSpec>>,
        responses: Mutex<VecDeque<CommandResult>>,
    }

    impl ScriptedRunner {
        fn new(responses: Vec<CommandResult>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }
    }

    impl CommandRunner for ScriptedRunner {
        fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
            self.calls.lock().expect("lock").push(spec.clone());
            Ok(self
                .responses
                .lock()
                .expect("lock")
                .pop_front()
                .unwrap_or(CommandResult {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }))
        }
    }

    #[test]
    fn rejects_root_build_user() {
        let runner = ScriptedRunner::new(vec![]);
        let err = AurBackend::new(
            &runner,
            "/usr/bin/paru-static",
            AurHelperKind::Paru,
            "/usr/bin/pacman-static",
            "root",
        )
        .err()
        .expect("root user must be rejected");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);
    }

    #[test]
    fn runs_install_upgrade_and_qua_as_non_root_with_pacman_bin() {
        let runner = ScriptedRunner::new(vec![
            CommandResult {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
            CommandResult {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
            CommandResult {
                exit_code: 0,
                stdout: "fatx 1.8-1 -> 1.9-1\n".to_owned(),
                stderr: String::new(),
            },
            CommandResult {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
            CommandResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
        ]);

        let backend = AurBackend::new(
            &runner,
            "/usr/bin/paru-static",
            AurHelperKind::Paru,
            "/usr/bin/pacman-static",
            "winesap",
        )
        .expect("valid aur backend");

        backend
            .install(&["steamtinkerlaunch-git".into()], &InstallOptions::default())
            .expect("aur install ok");

        backend
            .upgrade(&UpgradeOptions {
                retry_overwrite_glob: Some("*".into()),
                ..UpgradeOptions::default()
            })
            .expect("aur upgrade retries with overwrite");

        assert!(backend.check_updates().expect("up to date").is_empty());

        let calls = runner.calls.lock().expect("lock");
        assert!(calls.iter().all(|c| c.as_user.as_deref() == Some("winesap")));
        assert_eq!(
            calls[0].args,
            vec![
                "--pacman",
                "/usr/bin/pacman-static",
                "--noconfirm",
                "-S",
                "--needed",
                "--removemake",
                "steamtinkerlaunch-git"
            ]
        );
        assert!(calls[3].args.contains(&"--overwrite".to_owned()));
    }
}
