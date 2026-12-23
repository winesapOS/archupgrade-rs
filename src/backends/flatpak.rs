use std::path::PathBuf;

use crate::backends::{
    CommandResult, CommandRunner, CommandSpec, InstallOptions, PackageBackend, PendingUpdates, RemoveOptions,
    UpgradeOptions,
};
use crate::error::AppError;

pub struct FlatpakBackend<'a> {
    runner: &'a dyn CommandRunner,
    flatpak_bin: PathBuf,
    user: Option<String>,
}

impl<'a> FlatpakBackend<'a> {
    #[must_use]
    pub fn new(runner: &'a dyn CommandRunner, flatpak_bin: impl Into<PathBuf>, user: Option<String>) -> Self {
        Self {
            runner,
            flatpak_bin: flatpak_bin.into(),
            user,
        }
    }

    pub fn upgrade_scopes(
        &self,
        system: bool,
        user: Option<&str>,
        repair: bool,
        uninstall_unused: bool,
    ) -> Result<(), AppError> {
        if system {
            self.run_upgrade_sequence(None, repair, uninstall_unused)?;
        }
        if let Some(target_user) = user {
            if !target_user.trim().is_empty() {
                self.run_upgrade_sequence(Some(target_user), repair, uninstall_unused)?;
            }
        }
        Ok(())
    }

    fn run_upgrade_sequence(
        &self,
        as_user: Option<&str>,
        repair: bool,
        uninstall_unused: bool,
    ) -> Result<(), AppError> {
        let scope = if as_user.is_some() { "--user" } else { "--system" };
        if repair {
            self.run_checked(&["repair", scope], as_user)?;
        }
        self.run_checked(&["update", scope, "-y", "--noninteractive"], as_user)?;
        if uninstall_unused {
            self.run_checked(&["uninstall", scope, "--unused", "-y", "--noninteractive"], as_user)?;
        }
        Ok(())
    }

    fn run_checked(&self, args: &[&str], as_user: Option<&str>) -> Result<CommandResult, AppError> {
        let spec = CommandSpec::new(
            self.flatpak_bin.display().to_string(),
            args.iter().map(|s| (*s).to_owned()),
        )
        .with_user(as_user.map(ToOwned::to_owned));

        let res = self.runner.run(&spec)?;
        if !res.success() {
            return Err(AppError::CommandFailed {
                program: format!("{} {}", self.flatpak_bin.display(), args.join(" ")),
                exit_code: res.exit_code,
                stderr: res.stderr.trim().to_owned(),
            });
        }
        Ok(res)
    }
}

impl PackageBackend for FlatpakBackend<'_> {
    fn name(&self) -> &'static str {
        "flatpak"
    }

    fn install(&self, packages: &[String], _opts: &InstallOptions) -> Result<(), AppError> {
        if packages.is_empty() {
            return Ok(());
        }
        let mut args = vec!["install", "-y", "--noninteractive"];
        args.extend(packages.iter().map(String::as_str));
        self.run_checked(&args, None)?;
        Ok(())
    }

    fn remove(&self, packages: &[String], _opts: &RemoveOptions) -> Result<(), AppError> {
        if packages.is_empty() {
            return Ok(());
        }
        let mut args = vec!["uninstall", "-y", "--noninteractive"];
        args.extend(packages.iter().map(String::as_str));
        self.run_checked(&args, None)?;
        Ok(())
    }

    fn upgrade(&self, _opts: &UpgradeOptions) -> Result<(), AppError> {
        self.upgrade_scopes(true, self.user.as_deref(), true, true)
    }

    fn clean_cache(&self) -> Result<(), AppError> {
        self.run_checked(&["uninstall", "--unused", "-y", "--noninteractive"], None)?;
        Ok(())
    }

    fn check_updates(&self) -> Result<PendingUpdates, AppError> {
        let res = self.run_checked(&["remote-ls", "--updates", "--columns=application"], None)?;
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct RecordingRunner {
        calls: Mutex<Vec<CommandSpec>>,
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
            self.calls.lock().expect("lock").push(spec.clone());
            Ok(CommandResult {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn upgrades_system_and_user_flatpaks_with_repair_and_cleanup() {
        let runner = RecordingRunner {
            calls: Mutex::new(Vec::new()),
        };
        let backend = FlatpakBackend::new(&runner, "/usr/bin/flatpak", Some("winesap".into()));
        backend.upgrade(&UpgradeOptions::default()).expect("flatpak upgrade ok");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0].as_user, None);
        assert_eq!(calls[0].args, vec!["repair", "--system"]);
        assert_eq!(calls[1].args, vec!["update", "--system", "-y", "--noninteractive"]);
        assert_eq!(
            calls[2].args,
            vec!["uninstall", "--system", "--unused", "-y", "--noninteractive"]
        );
        assert_eq!(calls[3].as_user.as_deref(), Some("winesap"));
        assert_eq!(calls[3].args, vec!["repair", "--user"]);
        assert_eq!(calls[4].as_user.as_deref(), Some("winesap"));
        assert_eq!(calls[4].args, vec!["update", "--user", "-y", "--noninteractive"]);
        assert_eq!(calls[5].as_user.as_deref(), Some("winesap"));
        assert_eq!(
            calls[5].args,
            vec!["uninstall", "--user", "--unused", "-y", "--noninteractive"]
        );
    }
}
