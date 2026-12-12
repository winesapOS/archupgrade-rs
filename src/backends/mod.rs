pub mod archive;
pub mod aur;
pub mod flatpak;
pub mod pacman;

use crate::error::AppError;

pub use crate::actions::shell::{CommandResult, CommandRunner, CommandSpec, SystemCommandRunner};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    pub needed: bool,
    pub ask_replace: bool,
    pub overwrite_glob: Option<String>,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            needed: true,
            ask_replace: false,
            overwrite_glob: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOptions {
    pub recursive: bool,
    pub nosave: bool,
    pub nodeps: u8,
    pub ignore_missing: bool,
}

impl Default for RemoveOptions {
    fn default() -> Self {
        Self {
            recursive: false,
            nosave: true,
            nodeps: 0,
            ignore_missing: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeOptions {
    pub sync_dbs: bool,
    pub ask_replace: bool,
    pub retry_with_mirror_refresh: bool,
    pub retry_overwrite_glob: Option<String>,
}

impl Default for UpgradeOptions {
    fn default() -> Self {
        Self {
            sync_dbs: true,
            ask_replace: true,
            retry_with_mirror_refresh: false,
            retry_overwrite_glob: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpdates {
    pub packages: Vec<String>,
}

impl PendingUpdates {
    #[must_use]
    pub fn none() -> Self {
        Self { packages: Vec::new() }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }
}

pub trait PackageBackend {
    fn name(&self) -> &'static str;
    fn install(&self, packages: &[String], opts: &InstallOptions) -> Result<(), AppError>;
    fn remove(&self, packages: &[String], opts: &RemoveOptions) -> Result<(), AppError>;
    fn upgrade(&self, opts: &UpgradeOptions) -> Result<(), AppError>;
    fn clean_cache(&self) -> Result<(), AppError>;
    fn check_updates(&self) -> Result<PendingUpdates, AppError>;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct MockBackend {
        log: Mutex<Vec<String>>,
    }

    impl PackageBackend for MockBackend {
        fn name(&self) -> &'static str {
            "mock"
        }

        fn install(&self, packages: &[String], _opts: &InstallOptions) -> Result<(), AppError> {
            self.log
                .lock()
                .expect("lock")
                .push(format!("install:{}", packages.join(",")));
            Ok(())
        }

        fn remove(&self, packages: &[String], _opts: &RemoveOptions) -> Result<(), AppError> {
            self.log
                .lock()
                .expect("lock")
                .push(format!("remove:{}", packages.join(",")));
            Ok(())
        }

        fn upgrade(&self, _opts: &UpgradeOptions) -> Result<(), AppError> {
            self.log.lock().expect("lock").push("upgrade".to_owned());
            Ok(())
        }

        fn clean_cache(&self) -> Result<(), AppError> {
            self.log.lock().expect("lock").push("clean".to_owned());
            Ok(())
        }

        fn check_updates(&self) -> Result<PendingUpdates, AppError> {
            Ok(PendingUpdates::none())
        }
    }

    #[test]
    fn mock_package_backend_records_operations() {
        let backend = MockBackend {
            log: Mutex::new(Vec::new()),
        };
        backend
            .install(&["base".into()], &InstallOptions::default())
            .expect("install");
        backend
            .remove(&["old".into()], &RemoveOptions::default())
            .expect("remove");
        backend.upgrade(&UpgradeOptions::default()).expect("upgrade");
        backend.clean_cache().expect("clean");
        assert!(backend.check_updates().expect("check").is_empty());

        let log = backend.log.lock().expect("lock");
        assert_eq!(*log, vec!["install:base", "remove:old", "upgrade", "clean"]);
    }
}
