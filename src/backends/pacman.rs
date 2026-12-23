use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Gid, Uid, chown};
use tracing::{info, warn};

use crate::actions::file::lookup_gid;
use crate::actions::ini::write_file_atomic;
use crate::alpm_db::LocalAlpmDb;
use crate::backends::{
    CommandResult, CommandRunner, CommandSpec, InstallOptions, PackageBackend, PendingUpdates, RemoveOptions,
    UpgradeOptions,
};
use crate::conditions::{SystemProbe, resolve_rooted_path};
use crate::error::AppError;
use crate::spec::schema::KeyringRefreshAction;
use crate::sysinfo::DistroInfo;

const FALLBACK_MIRRORLIST: &str = "\
Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch
Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch
Server = https://mirrors.kernel.org/archlinux/$repo/os/$arch
Server = https://fastly.mirror.pkgbuild.com/$repo/os/$arch
";

const MANJARO_FALLBACK_MIRRORLIST: &str = "\
Server = https://mirrors.ocf.berkeley.edu/manjaro/stable/$repo/$arch
Server = https://mirror.math.princeton.edu/pub/manjaro/stable/$repo/$arch
Server = https://mirror.csclub.uwaterloo.ca/manjaro/stable/$repo/$arch
Server = https://ftp.halifax.rwth-aachen.de/manjaro/stable/$repo/$arch
Server = https://mirrors.gigenet.com/manjaro/stable/$repo/$arch
";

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

    pub fn check_corruption(&self) -> Result<bool, AppError> {
        let mut sl_args = self.root_args();
        sl_args.push("-Sl".to_owned());
        let sl = self.run_raw(&sl_args)?;
        if contains_corruption_marker(&sl.stdout) || contains_corruption_marker(&sl.stderr) {
            return Ok(true);
        }

        let mut q_args = self.root_args();
        q_args.push("-Q".to_owned());
        let q = self.run_raw(&q_args)?;
        Ok(contains_missing_db_marker(&q.stdout) || contains_missing_db_marker(&q.stderr))
    }

    pub fn sync_dbs(&self, distro: &DistroInfo, probe: &dyn SystemProbe) -> Result<(), AppError> {
        let mut args = self.root_args();
        args.push("-Syy".to_owned());
        let db_lock = resolve_rooted_path(&self.root, "/var/lib/pacman/db.lck");
        let lock_existed_before = db_lock.exists();

        let Err(first_err) = self.run_checked(&args) else {
            return Ok(());
        };

        warn!(
            error = %first_err,
            "failed to synchronize pacman databases; refreshing mirrorlist and retrying"
        );
        if !lock_existed_before && db_lock.exists() {
            warn!(path = %db_lock.display(), "removing stale pacman db.lck left by failed sync");
            let _ = fs::remove_file(&db_lock);
        }
        self.refresh_mirrors(distro, probe)?;
        self.run_checked(&args)?;
        Ok(())
    }

    pub fn repair_pacman(
        &self,
        only_if_corrupt: bool,
        distro: &DistroInfo,
        probe: &dyn SystemProbe,
    ) -> Result<bool, AppError> {
        if only_if_corrupt && !self.check_corruption()? {
            return Ok(false);
        }

        info!("repairing pacman sync databases and partial downloads");
        remove_matching_files(&resolve_rooted_path(&self.root, "/var/lib/pacman/sync"), ".db")?;
        remove_matching_files(&resolve_rooted_path(&self.root, "/var/cache/pacman/pkg"), ".part")?;
        self.sync_dbs(distro, probe)?;
        Ok(true)
    }

    pub fn refresh_mirrors(&self, distro: &DistroInfo, probe: &dyn SystemProbe) -> Result<(), AppError> {
        let mirrorlist = resolve_rooted_path(&self.root, "/etc/pacman.d/mirrorlist");
        if self.root == Path::new("/") && distro.matches_distro("manjaro") && probe.command_exists("pacman-mirrors") {
            let spec = CommandSpec::new("pacman-mirrors", ["--api", "--protocol", "https", "--country", "all"]);
            let res = self.runner.run(&spec)?;
            if res.success() {
                return Ok(());
            }
            warn!(
                exit_code = res.exit_code,
                "pacman-mirrors failed; falling back to static mirrors"
            );
        } else if probe.command_exists("reflector") {
            let spec = CommandSpec::new(
                "reflector",
                [
                    "--verbose",
                    "--latest",
                    "10",
                    "--sort",
                    "rate",
                    "--protocol",
                    "https",
                    "--threads",
                    "10",
                    "--save",
                    &mirrorlist.display().to_string(),
                ],
            );
            let res = self.runner.run(&spec)?;
            if res.success() {
                return Ok(());
            }
            warn!(
                exit_code = res.exit_code,
                "reflector failed; falling back to static mirrors"
            );
        }

        let fallback = if distro.matches_distro("manjaro") {
            MANJARO_FALLBACK_MIRRORLIST
        } else {
            FALLBACK_MIRRORLIST
        };
        write_file_atomic(&mirrorlist, fallback.as_bytes())
    }

    pub fn upgrade_with_recovery(
        &self,
        opts: &UpgradeOptions,
        distro: &DistroInfo,
        probe: &dyn SystemProbe,
    ) -> Result<(), AppError> {
        if opts.sync_dbs {
            self.sync_dbs(distro, probe)?;
        }

        let first_opts = UpgradeOptions {
            sync_dbs: false,
            ask_replace: opts.ask_replace,
            retry_with_mirror_refresh: false,
            retry_overwrite_glob: None,
        };
        let first_attempt = self.upgrade(&first_opts);
        let needs_retry =
            first_attempt.is_err() || self.check_updates().map(|pending| !pending.is_empty()).unwrap_or(true);

        if !needs_retry {
            return Ok(());
        }

        if !opts.retry_with_mirror_refresh && opts.retry_overwrite_glob.is_none() {
            return first_attempt;
        }

        if let Err(err) = &first_attempt {
            warn!(error = %err, "initial system upgrade failed; running recovery retry");
        } else {
            warn!("initial system upgrade left pending updates; running recovery retry");
        }
        if opts.retry_with_mirror_refresh {
            self.refresh_mirrors(distro, probe)?;
        }

        let mut retry_args = self.root_args();
        retry_args.push(if opts.retry_with_mirror_refresh { "-Syyu" } else { "-Su" }.to_owned());
        retry_args.push("--noconfirm".to_owned());
        if opts.ask_replace {
            retry_args.push("--ask".to_owned());
            retry_args.push("4".to_owned());
        }
        if let Some(glob) = &opts.retry_overwrite_glob {
            retry_args.push("--overwrite".to_owned());
            retry_args.push(glob.clone());
        }
        self.run_checked(&retry_args)?;
        Ok(())
    }

    pub fn keyring_refresh(&self, action: &KeyringRefreshAction) -> Result<(), AppError> {
        let mut initialized = false;
        if action.reinit_gnupg {
            let gnupg_dir = resolve_rooted_path(&self.root, "/etc/pacman.d/gnupg");
            if gnupg_dir.exists() {
                fs::remove_dir_all(&gnupg_dir).map_err(|err| AppError::io(&gnupg_dir, err))?;
            }
            self.run_pacman_key(&["--init"])?;
            initialized = true;
        }
        for key in &action.recv_keys {
            self.run_pacman_key(&["--recv-keys", key])?;
        }
        for key in &action.lsign_keys {
            self.run_pacman_key_with_auto_init(&["--lsign-key", key], &mut initialized)?;
        }
        if !action.populate.is_empty() {
            let mut args = vec!["--populate"];
            args.extend(action.populate.iter().map(String::as_str));
            self.run_pacman_key_with_auto_init(&args, &mut initialized)?;
        }
        Ok(())
    }

    fn run_pacman_key_with_auto_init(&self, extra_args: &[&str], initialized: &mut bool) -> Result<(), AppError> {
        match self.run_pacman_key(extra_args) {
            Ok(()) => Ok(()),
            Err(AppError::CommandFailed { stderr, .. })
                if !*initialized && stderr.to_ascii_lowercase().contains("no secret key available") =>
            {
                warn!("pacman keyring has no local signing key; running pacman-key --init and retrying");
                self.run_pacman_key(&["--init"])?;
                *initialized = true;
                self.run_pacman_key(extra_args)
            }
            Err(err) => Err(err),
        }
    }

    pub fn fix_pacman_permissions(&self) -> Result<(), AppError> {
        let alpm_gid = match lookup_gid(&self.root, "alpm") {
            Ok(gid) => Some(Gid::from_raw(gid)),
            Err(_) => {
                info!("alpm group not present; skipping pacman 7 permission repair");
                return Ok(());
            }
        };

        let dirs = [
            resolve_rooted_path(&self.root, "/var/cache/pacman"),
            resolve_rooted_path(&self.root, "/var/lib/pacman"),
        ];
        for dir in &dirs {
            fs::create_dir_all(dir).map_err(|err| AppError::io(dir, err))?;
            chmod_chown_recursive(dir, 0o775, Some(Uid::from_raw(0)), alpm_gid)?;
        }
        Ok(())
    }

    fn run_pacman_key(&self, extra_args: &[&str]) -> Result<(), AppError> {
        let mut args: Vec<String> = Vec::new();
        if self.root != Path::new("/") {
            args.push("--gpgdir".to_owned());
            args.push(
                resolve_rooted_path(&self.root, "/etc/pacman.d/gnupg")
                    .display()
                    .to_string(),
            );
        }
        args.extend(extra_args.iter().map(|s| (*s).to_owned()));

        let spec = CommandSpec::new("pacman-key", args.clone());
        let res = self.runner.run(&spec)?;
        if !res.success() {
            return Err(AppError::CommandFailed {
                program: format!("pacman-key {}", args.join(" ")),
                exit_code: res.exit_code,
                stderr: res.stderr.trim().to_owned(),
            });
        }
        Ok(())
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
                stderr: format_command_failure_detail(&res),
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
        let targets: Vec<String> = if opts.ignore_missing {
            let local_db_dir = resolve_rooted_path(&self.root, "/var/lib/pacman/local");
            if local_db_dir.is_dir() {
                let db = LocalAlpmDb::load_from_local_dir(&local_db_dir)?;
                packages
                    .iter()
                    .filter(|pkg| db.is_installed(pkg) || db.has_group(pkg))
                    .cloned()
                    .collect()
            } else {
                packages.to_vec()
            }
        } else {
            packages.to_vec()
        };
        if targets.is_empty() {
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
        args.extend(targets);

        let res = self.run_raw(&args)?;
        if !res.success() {
            if opts.ignore_missing && res.stderr.contains("target not found") {
                return Ok(());
            }
            return Err(AppError::CommandFailed {
                program: format!("{} {}", self.pacman_bin.display(), args.join(" ")),
                exit_code: res.exit_code,
                stderr: format_command_failure_detail(&res),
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

fn is_pending_package_url(line: &str) -> bool {
    let has_scheme = line.starts_with("http://") || line.starts_with("https://") || line.starts_with("file://");
    has_scheme && line.contains(".pkg.tar.")
}

fn contains_corruption_marker(text: &str) -> bool {
    text.contains("could not parse") || text.contains("could not read") || text.contains("invalid or corrupted")
}

fn contains_missing_db_marker(text: &str) -> bool {
    text.contains("warning: database file for")
}

fn remove_matching_files(dir: &Path, suffix: &str) -> Result<(), AppError> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(AppError::io(dir, err)),
    };
    for entry_res in entries {
        let entry = entry_res.map_err(|err| AppError::io(dir, err))?;
        let path = entry.path();
        if path.is_file()
            && path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(suffix))
        {
            fs::remove_file(&path).map_err(|err| AppError::io(&path, err))?;
        }
    }
    Ok(())
}

fn chmod_chown_recursive(dir: &Path, mode: u32, uid: Option<Uid>, gid: Option<Gid>) -> Result<(), AppError> {
    fs::set_permissions(dir, Permissions::from_mode(mode)).map_err(|err| AppError::io(dir, err))?;
    if crate::sysinfo::is_root() {
        chown(dir, uid, gid).map_err(|err| AppError::io(dir, std::io::Error::from(err)))?;
    }

    for entry_res in fs::read_dir(dir).map_err(|err| AppError::io(dir, err))? {
        let entry = entry_res.map_err(|err| AppError::io(dir, err))?;
        let path = entry.path();
        if path.is_dir() {
            chmod_chown_recursive(&path, mode, uid, gid)?;
        } else {
            fs::set_permissions(&path, Permissions::from_mode(mode)).map_err(|err| AppError::io(&path, err))?;
            if crate::sysinfo::is_root() {
                chown(&path, uid, gid).map_err(|err| AppError::io(&path, std::io::Error::from(err)))?;
            }
        }
    }
    Ok(())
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

    struct EmptyProbe;

    impl SystemProbe for EmptyProbe {
        fn command_exists(&self, _: &str) -> bool {
            false
        }
        fn service_enabled(&self, _: &str) -> bool {
            false
        }
        fn service_active(&self, _: &str) -> bool {
            false
        }
        fn command_succeeds(&self, _: &str) -> bool {
            false
        }
    }

    #[test]
    fn detects_corruption_refreshes_mirrors_and_retries_upgrade() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("archupgrade-pacman-{}-{id}", std::process::id()));
        fs::create_dir_all(root_path.join("var/lib/pacman/sync")).expect("mkdir sync");
        fs::write(root_path.join("var/lib/pacman/sync/extra.db"), b"bad").expect("write db");

        let runner = ScriptedRunner::with_responses(vec![
            CommandResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: "error: could not parse package description file".to_owned(),
            },
            CommandResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: "failed to sync".to_owned(),
            },
            ScriptedRunner::ok_result(""),
            CommandResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: "file exists in filesystem".to_owned(),
            },
            ScriptedRunner::ok_result(""),
        ]);

        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", &root_path);
        let distro = DistroInfo {
            id: "arch".to_owned(),
            ..DistroInfo::default()
        };

        let repaired = backend
            .repair_pacman(true, &distro, &EmptyProbe)
            .expect("repair succeeds after mirror refresh");
        assert!(repaired);
        assert!(!root_path.join("var/lib/pacman/sync/extra.db").exists());
        assert!(
            fs::read_to_string(root_path.join("etc/pacman.d/mirrorlist"))
                .expect("mirrorlist written")
                .contains("geo.mirror.pkgbuild.com")
        );

        backend
            .upgrade_with_recovery(
                &UpgradeOptions {
                    sync_dbs: false,
                    ask_replace: true,
                    retry_with_mirror_refresh: true,
                    retry_overwrite_glob: Some("*".into()),
                },
                &distro,
                &EmptyProbe,
            )
            .expect("upgrade recovers with overwrite");

        let calls = runner.calls.lock().expect("lock");
        let last = calls.last().expect("has retry call");
        assert!(last.args.contains(&"--overwrite".to_owned()));
        assert!(last.args.contains(&"*".to_owned()));
        let _ = fs::remove_dir_all(&root_path);
    }

    #[test]
    fn executes_keyring_refresh_steps_in_order() {
        let runner = ScriptedRunner::with_responses(vec![]);
        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", "/");
        backend
            .keyring_refresh(&KeyringRefreshAction {
                reinit_gnupg: false,
                recv_keys: vec!["KEY1".into()],
                lsign_keys: vec!["KEY1".into()],
                populate: vec!["archlinux".into()],
            })
            .expect("keyring refresh ok");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls[0].program, "pacman-key");
        assert_eq!(calls[0].args, vec!["--recv-keys", "KEY1"]);
        assert_eq!(calls[1].args, vec!["--lsign-key", "KEY1"]);
        assert_eq!(calls[2].args, vec!["--populate", "archlinux"]);
    }

    #[test]
    fn keyring_refresh_auto_initializes_when_no_secret_key_exists() {
        let runner = ScriptedRunner::with_responses(vec![
            CommandResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: "==> ERROR: There is no secret key available to sign with.".to_owned(),
            },
            ScriptedRunner::ok_result(""),
            ScriptedRunner::ok_result(""),
        ]);
        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", "/");
        backend
            .keyring_refresh(&KeyringRefreshAction {
                reinit_gnupg: false,
                recv_keys: vec![],
                lsign_keys: vec![],
                populate: vec!["archlinux".into()],
            })
            .expect("auto-init retry should succeed");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].args, vec!["--populate", "archlinux"]);
        assert_eq!(calls[1].args, vec!["--init"]);
        assert_eq!(calls[2].args, vec!["--populate", "archlinux"]);
    }

    #[test]
    fn remove_with_ignore_missing_filters_to_installed_packages_and_groups() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("archupgrade-pacman-rm-{}-{id}", std::process::id()));
        let local_dir = root_path.join("var/lib/pacman/local");
        fs::create_dir_all(local_dir.join("pipewire-0.3.50-1")).expect("mkdir pipewire");
        fs::create_dir_all(local_dir.join("lib32-pipewire-0.3.50-1")).expect("mkdir lib32-pipewire");
        fs::write(
            local_dir.join("pipewire-0.3.50-1/desc"),
            "%NAME%\npipewire\n\n%VERSION%\n0.3.50-1\n\n%GROUPS%\naudio-grp\n",
        )
        .expect("write pipewire desc");
        fs::write(
            local_dir.join("lib32-pipewire-0.3.50-1/desc"),
            "%NAME%\nlib32-pipewire\n\n%VERSION%\n0.3.50-1\n",
        )
        .expect("write lib32-pipewire desc");

        let runner = ScriptedRunner::with_responses(vec![ScriptedRunner::ok_result("")]);
        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", &root_path);
        let opts = RemoveOptions {
            recursive: false,
            nosave: true,
            nodeps: 2,
            ignore_missing: true,
        };

        backend
            .remove(
                &[
                    "pipewire".into(),
                    "pipewire-audio".into(),
                    "lib32-pipewire".into(),
                    "audio-grp".into(),
                ],
                &opts,
            )
            .expect("filtered remove ok");

        backend
            .remove(&["nonexistent-a".into(), "nonexistent-b".into()], &opts)
            .expect("all-missing remove skips pacman");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].args,
            vec![
                "--root",
                &root_path.display().to_string(),
                "-R",
                "--noconfirm",
                "-n",
                "-dd",
                "pipewire",
                "lib32-pipewire",
                "audio-grp",
            ]
        );
        let _ = fs::remove_dir_all(&root_path);
    }

    #[test]
    fn refresh_mirrors_uses_manjaro_fallback_for_manjaro_distro() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("archupgrade-manjaro-mirrors-{}-{id}", std::process::id()));
        fs::create_dir_all(root_path.join("etc/pacman.d")).expect("mkdir pacman.d");

        let runner = ScriptedRunner::with_responses(vec![]);
        let backend = PacmanBackend::new(&runner, "/usr/bin/pacman-static", &root_path);
        let distro = DistroInfo {
            id: "manjaro".to_owned(),
            ..DistroInfo::default()
        };

        backend
            .refresh_mirrors(&distro, &EmptyProbe)
            .expect("manjaro fallback mirrorlist succeeds");
        let content = fs::read_to_string(root_path.join("etc/pacman.d/mirrorlist")).expect("read mirrorlist");
        assert!(content.contains("/manjaro/stable/$repo/$arch"));
        assert!(!content.contains("geo.mirror.pkgbuild.com"));
        let _ = fs::remove_dir_all(&root_path);
    }
}
