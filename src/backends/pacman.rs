use std::path::{Path, PathBuf};

use tracing::info;

use crate::backends::{
    CommandResult, CommandRunner, CommandSpec, InstallOptions, PackageBackend, PendingUpdates, RemoveOptions,
    UpgradeOptions,
};
use crate::error::AppError;

pub struct PacmanBackend<'a> {
    runner: &'a dyn CommandRunner,
    pacman_bin: PathBuf,
    root: PathBuf,
}

impl<'a> PacmanBackend<'a> {
    #[must_use]
    pub fn new(runner: &'a dyn CommandRunner, pacman_bin: impl Into<PathBuf>, root: impl Into<PathBuf>) -> Self {
        Self {
            runner,
            pacman_bin: pacman_bin.into(),
            root: root.into(),
        }
    }

    #[must_use]
    pub fn pacman_bin(&self) -> &Path {
        &self.pacman_bin
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn install_local_archives(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = self.root_args();
        args.push("-U".to_owned());
        args.push("--noconfirm".to_owned());
        args.extend(paths.iter().map(|p| p.display().to_string()));
        self.run_checked(&args)?;
        Ok(())
    }

    pub fn remove_orphans(&self) -> Result<Vec<String>, AppError> {
        let mut query_args = self.root_args();
        query_args.push("-Qdtq".to_owned());
        let res = self.run_raw(&query_args)?;
        if !res.success() || res.stdout.trim().is_empty() {
            return Ok(Vec::new());
        }

        let orphans: Vec<String> = res.stdout.split_whitespace().map(ToOwned::to_owned).collect();
        if orphans.is_empty() {
            return Ok(Vec::new());
        }

        info!(count = orphans.len(), "removing unused orphan packages");
        let opts = RemoveOptions {
            recursive: true,
            nosave: true,
            nodeps: 0,
            ignore_missing: true,
        };
        self.remove(&orphans, &opts)?;
        Ok(orphans)
    }

    pub(crate) fn root_args(&self) -> Vec<String> {
        if self.root == Path::new("/") {
            Vec::new()
        } else {
            vec!["--root".to_owned(), self.root.display().to_string()]
        }
    }

    pub(crate) fn run_raw(&self, args: &[String]) -> Result<CommandResult, AppError> {
        let spec = CommandSpec::new(self.pacman_bin.display().to_string(), args.iter().cloned());
        self.runner.run(&spec)
    }

    pub(crate) fn run_checked(&self, args: &[String]) -> Result<CommandResult, AppError> {
        let res = self.run_raw(args)?;
        if !res.success() {
            return Err(AppError::CommandFailed {
                program: format!("{} {}", self.pacman_bin.display(), args.join(" ")),
                exit_code: res.exit_code,
                stderr: res.stderr.trim().to_owned(),
            });
        }
        Ok(res)
    }
}

impl PackageBackend for PacmanBackend<'_> {
    fn name(&self) -> &'static str {
        "pacman"
    }

    fn install(&self, packages: &[String], opts: &InstallOptions) -> Result<(), AppError> {
        if packages.is_empty() {
            return Ok(());
        }
        let mut args = self.root_args();
        args.push("-S".to_owned());
        args.push("--noconfirm".to_owned());
        if opts.needed {
            args.push("--needed".to_owned());
        }
        if opts.ask_replace {
            args.push("--ask".to_owned());
            args.push("4".to_owned());
        }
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
        let mut args = self.root_args();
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

        let res = self.run_raw(&args)?;
        if !res.success() {
            if opts.ignore_missing && res.stderr.contains("target not found") {
                return Ok(());
            }
            return Err(AppError::CommandFailed {
                program: format!("{} {}", self.pacman_bin.display(), args.join(" ")),
                exit_code: res.exit_code,
                stderr: res.stderr.trim().to_owned(),
            });
        }
        Ok(())
    }

    fn upgrade(&self, opts: &UpgradeOptions) -> Result<(), AppError> {
        let mut args = self.root_args();
        args.push(if opts.sync_dbs { "-Syyu" } else { "-Su" }.to_owned());
        args.push("--noconfirm".to_owned());
        if opts.ask_replace {
            args.push("--ask".to_owned());
            args.push("4".to_owned());
        }
        self.run_checked(&args)?;
        Ok(())
    }

    fn clean_cache(&self) -> Result<(), AppError> {
        let mut args = self.root_args();
        args.push("-Scc".to_owned());
        args.push("--noconfirm".to_owned());
        self.run_checked(&args)?;
        Ok(())
    }

    fn check_updates(&self) -> Result<PendingUpdates, AppError> {
        let mut args = self.root_args();
        args.push("-Sup".to_owned());
        let res = self.run_checked(&args)?;

        let packages = res
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| is_pending_package_url(line))
            .map(ToOwned::to_owned)
            .collect();
        Ok(PendingUpdates { packages })
    }
}

fn is_pending_package_url(line: &str) -> bool {
    let has_scheme = line.starts_with("http://") || line.starts_with("https://") || line.starts_with("file://");
    has_scheme && line.contains(".pkg.tar.")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    struct ScriptedRunner {
        calls: Mutex<Vec<CommandSpec>>,
        responses: Mutex<VecDeque<CommandResult>>,
    }

    impl ScriptedRunner {
        fn with_responses(responses: Vec<CommandResult>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }

        fn ok_result(stdout: &str) -> CommandResult {
            CommandResult {
                exit_code: 0,
                stdout: stdout.to_owned(),
                stderr: String::new(),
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
                .unwrap_or_else(|| Self::ok_result("")))
        }
    }

    #[test]
    fn constructs_exact_pacman_flags_for_install_remove_and_upgrade() {
        let runner = ScriptedRunner::with_responses(vec![
            ScriptedRunner::ok_result(""),
            ScriptedRunner::ok_result(""),
            ScriptedRunner::ok_result(""),
        ]);
        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", "/mnt");

        backend
            .install(
                &["linux-firmware".into()],
                &InstallOptions {
                    needed: true,
                    ask_replace: true,
                    overwrite_glob: Some("*".into()),
                },
            )
            .expect("install ok");

        backend
            .remove(
                &["pipewire".into()],
                &RemoveOptions {
                    recursive: false,
                    nosave: true,
                    nodeps: 2,
                    ignore_missing: true,
                },
            )
            .expect("remove ok");

        backend
            .upgrade(&UpgradeOptions {
                sync_dbs: false,
                ask_replace: true,
                retry_with_mirror_refresh: false,
                retry_overwrite_glob: None,
            })
            .expect("upgrade ok");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls[0].program, "/usr/bin/pacman-static");
        assert_eq!(
            calls[0].args,
            vec![
                "--root",
                "/mnt",
                "-S",
                "--noconfirm",
                "--needed",
                "--ask",
                "4",
                "--overwrite",
                "*",
                "linux-firmware"
            ]
        );
        assert_eq!(
            calls[1].args,
            vec!["--root", "/mnt", "-R", "--noconfirm", "-n", "-dd", "pipewire"]
        );
        assert_eq!(
            calls[2].args,
            vec!["--root", "/mnt", "-Su", "--noconfirm", "--ask", "4"]
        );
    }

    #[test]
    fn removes_orphans_and_parses_pending_updates() {
        let runner = ScriptedRunner::with_responses(vec![
            ScriptedRunner::ok_result("orphan-a\norphan-b\n"),
            ScriptedRunner::ok_result(""),
            ScriptedRunner::ok_result(
                ":: Starting full system upgrade...\n\
                 https://geo.mirror.pkgbuild.com/core/os/x86_64/bash-5.2-1-x86_64.pkg.tar.zst\n",
            ),
        ]);
        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", "/");

        let removed = backend.remove_orphans().expect("remove orphans ok");
        assert_eq!(removed, vec!["orphan-a", "orphan-b"]);

        let pending = backend.check_updates().expect("check updates ok");
        assert_eq!(pending.packages.len(), 1);
        assert!(pending.packages[0].contains("bash-5.2-1"));

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls[0].args, vec!["-Qdtq"]);
        assert_eq!(
            calls[1].args,
            vec!["-R", "--noconfirm", "-n", "-s", "orphan-a", "orphan-b"]
        );
    }
}
