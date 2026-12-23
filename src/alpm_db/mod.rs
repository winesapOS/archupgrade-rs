pub mod vercmp;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::Path;

use regex::Regex;
use tracing::warn;

use crate::error::AppError;
use crate::spec::schema::VersionOp;

pub use vercmp::{matches_version_op, vercmp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallReason {
    Explicit,
    Dependency,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
    pub groups: Vec<String>,
    pub provides: Vec<String>,
    pub depends: Vec<String>,
    pub reason: InstallReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalAlpmDb {
    packages: BTreeMap<String, InstalledPackage>,
}

impl LocalAlpmDb {
    pub fn load_from_root(root: &Path) -> Result<Self, AppError> {
        let local_dir = root.join("var/lib/pacman/local");
        Self::load_from_local_dir(&local_dir)
    }

    pub fn load_from_local_dir(local_dir: &Path) -> Result<Self, AppError> {
        let entries = match std::fs::read_dir(local_dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                warn!(path = %local_dir.display(), "local pacman database directory not found");
                return Ok(Self::default());
            }
            Err(err) => return Err(AppError::io(local_dir, err)),
        };

        let mut packages = BTreeMap::new();
        for entry_res in entries {
            let entry = entry_res.map_err(|err| AppError::io(local_dir, err))?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let desc_path = path.join("desc");
            let content = match std::fs::read_to_string(&desc_path) {
                Ok(text) => text,
                Err(err) => {
                    warn!(path = %desc_path.display(), error = %err, "skipping unreadable package desc");
                    continue;
                }
            };
            match parse_desc(&content) {
                Some(pkg) => {
                    packages.insert(pkg.name.clone(), pkg);
                }
                None => {
                    warn!(path = %desc_path.display(), "skipping malformed package desc");
                }
            }
        }

        Ok(Self { packages })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.packages.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&InstalledPackage> {
        self.packages.get(name)
    }

    #[must_use]
    pub fn is_installed(&self, name: &str) -> bool {
        self.packages.contains_key(name)
    }

    #[must_use]
    pub fn has_group(&self, group: &str) -> bool {
        self.packages.values().any(|pkg| pkg.groups.iter().any(|g| g == group))
    }

    #[must_use]
    pub fn any_matching_regex(&self, regex: &Regex) -> bool {
        self.packages.keys().any(|name| regex.is_match(name))
    }

    #[must_use]
    pub fn matching_packages(&self, regex: &Regex) -> Vec<&InstalledPackage> {
        self.packages.values().filter(|pkg| regex.is_match(&pkg.name)).collect()
    }

    #[must_use]
    pub fn matches_version(&self, name: &str, op: VersionOp, target: &str) -> bool {
        self.packages
            .get(name)
            .is_some_and(|pkg| matches_version_op(&pkg.version, op, target))
    }

    #[must_use]
    pub fn format_inventory(&self) -> String {
        let mut out = String::new();
        for pkg in self.packages.values() {
            let _ = writeln!(out, "{} {}", pkg.name, pkg.version);
        }
        out
    }
}

#[must_use]
pub fn parse_desc(content: &str) -> Option<InstalledPackage> {
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut groups = Vec::new();
    let mut provides = Vec::new();
    let mut depends = Vec::new();
    let mut reason = InstallReason::Explicit;
    let mut section = "";

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            section = "";
            continue;
        }
        if line.starts_with('%') && line.ends_with('%') && line.len() > 2 {
            section = &line[1..line.len() - 1];
            continue;
        }
        match section {
            "NAME" => name = Some(line.to_owned()),
            "VERSION" => version = Some(line.to_owned()),
            "GROUPS" => groups.push(line.to_owned()),
            "PROVIDES" => provides.push(line.to_owned()),
            "DEPENDS" => depends.push(line.to_owned()),
            "REASON" if line == "1" => reason = InstallReason::Dependency,
            _ => {}
        }
    }

    Some(InstalledPackage {
        name: name?,
        version: version?,
        groups,
        provides,
        depends,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-test-{label}-{}-{id}", std::process::id());
            if let Some(home) = std::env::var_os("HOME") {
                let home_dir = PathBuf::from(home).join("tmp").join(&name);
                if std::fs::create_dir_all(&home_dir).is_ok() {
                    return Self(home_dir);
                }
            }
            let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(&name);
            std::fs::create_dir_all(&fallback).expect("create fallback temp test dir");
            Self(fallback)
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_pacman_desc_sections_and_reason() {
        let desc = "\
%NAME%
pacman

%VERSION%
6.1.0-3

%REASON%
1

%PROVIDES%
libalpm.so=14-64

%DEPENDS%
bash
glibc
";
        let pkg = parse_desc(desc).expect("valid desc parses");
        assert_eq!(pkg.name, "pacman");
        assert_eq!(pkg.version, "6.1.0-3");
        assert_eq!(pkg.reason, InstallReason::Dependency);
        assert_eq!(pkg.provides, vec!["libalpm.so=14-64"]);
        assert_eq!(pkg.depends, vec!["bash", "glibc"]);
    }

    #[test]
    fn loads_local_db_skipping_non_dirs_and_malformed_entries() {
        let root = TempTestDir::new("alpm-db");
        let local = root.0.join("var/lib/pacman/local");
        std::fs::create_dir_all(local.join("pacman-6.1.0-3")).expect("mkdir pacman");
        std::fs::create_dir_all(local.join("electron28-28.3.0-1")).expect("mkdir electron");
        std::fs::create_dir_all(local.join("broken-entry")).expect("mkdir broken");

        std::fs::write(local.join("ALPM_DB_VERSION"), "9\n").expect("write db version");
        std::fs::write(
            local.join("pacman-6.1.0-3/desc"),
            "%NAME%\npacman\n\n%VERSION%\n6.1.0-3\n",
        )
        .expect("write pacman desc");
        std::fs::write(
            local.join("electron28-28.3.0-1/desc"),
            "%NAME%\nelectron28\n\n%VERSION%\n28.3.0-1\n",
        )
        .expect("write electron desc");
        std::fs::write(local.join("broken-entry/desc"), "%NAME%\nmissing-version\n").expect("write broken");

        let db = LocalAlpmDb::load_from_root(&root.0).expect("db should load");
        assert_eq!(db.len(), 2);
        assert!(db.is_installed("pacman"));
        assert!(db.matches_version("pacman", VersionOp::Gte, "6.1.0"));
        assert!(db.matches_version("pacman", VersionOp::Lt, "6.1.1"));
        assert!(db.any_matching_regex(&Regex::new("^electron[0-9]+").expect("valid regex")));
        assert_eq!(db.format_inventory(), "electron28 28.3.0-1\npacman 6.1.0-3\n");
    }

    #[test]
    fn missing_local_dir_returns_empty_db() {
        let root = TempTestDir::new("alpm-missing");
        let db = LocalAlpmDb::load_from_root(&root.0).expect("missing dir returns empty db");
        assert!(db.is_empty());
    }
}
