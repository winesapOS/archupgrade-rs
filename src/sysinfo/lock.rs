use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;

use crate::error::AppError;

#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| AppError::io(parent, err))?;
            }
        }

        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|err| AppError::io(path, err))?;

        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(Self {
                _file: file,
                path: path.to_path_buf(),
            }),
            Err(Errno::WOULDBLOCK) => Err(AppError::Preflight(format!(
                "another archupgrade instance holds lock '{}'",
                path.display()
            ))),
            Err(err) => Err(AppError::io(path, std::io::Error::from(err))),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::error::EXIT_PREFLIGHT;

    fn temp_lock_path(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = format!("archupgrade-lock-{label}-{}-{id}.lock", std::process::id());
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join("tmp");
            if std::fs::create_dir_all(&dir).is_ok() {
                return dir.join(&file_name);
            }
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp");
        std::fs::create_dir_all(&dir).expect("create fallback lock dir");
        dir.join(&file_name)
    }

    #[test]
    fn flock_blocks_second_holder_and_releases_on_drop() {
        let lock_path = temp_lock_path("contention");

        let first = InstanceLock::acquire(&lock_path).expect("first lock succeeds");
        let err = InstanceLock::acquire(&lock_path).expect_err("second lock must fail");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);
        assert!(err.to_string().contains("another archupgrade instance"));

        drop(first);

        let reacquired = InstanceLock::acquire(&lock_path).expect("lock reacquired after drop");
        drop(reacquired);
        let _ = std::fs::remove_file(&lock_path);
    }
}
