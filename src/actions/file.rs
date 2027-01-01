use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use rustix::fs::{Gid, Uid, chown};

use crate::actions::ini::write_file_atomic;
use crate::conditions::resolve_rooted_path;
use crate::error::AppError;
use crate::net::HttpClient;
use crate::net::integrity::{DownloadOptions, ExpectedHash, download_to_file};
use crate::spec::schema::{CopyAction, FileDownloadAction, FileWriteEntry, HashAlgorithm, SymlinkAction};

pub fn execute_file_write(root: &Path, entry: &FileWriteEntry) -> Result<(), AppError> {
    let dest = resolve_rooted_path(root, &entry.path);
    write_file_atomic(&dest, entry.content.as_bytes())?;
    apply_mode_and_owner(root, &dest, entry.mode.as_deref(), entry.owner.as_deref())
}

pub fn execute_file_remove(root: &Path, paths: &[String]) -> Result<(), AppError> {
    for raw_path in paths {
        let target = resolve_rooted_path(root, raw_path);
        let meta = match fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(AppError::io(&target, err)),
        };

        if meta.file_type().is_dir() {
            fs::remove_dir_all(&target).map_err(|err| AppError::io(&target, err))?;
        } else {
            fs::remove_file(&target).map_err(|err| AppError::io(&target, err))?;
        }
    }
    Ok(())
}

pub fn execute_file_download(
    root: &Path,
    client: &HttpClient,
    action: &FileDownloadAction,
    offline: bool,
) -> Result<(), AppError> {
    if offline {
        return Err(AppError::Preflight(format!(
            "cannot execute file_download '{}' while --offline is enabled",
            action.url
        )));
    }

    let dest = resolve_rooted_path(root, &action.path);
    let expected_hash = download_expected_hash(action)?;
    let opts = DownloadOptions {
        expected_hash,
        continue_download: false,
        verification_retries: client.config().retries,
        speed_limit: None,
    };

    download_to_file(client, &action.url, &dest, &opts)?;
    apply_mode_and_owner(root, &dest, action.mode.as_deref(), None)
}

pub fn execute_symlink(root: &Path, action: &SymlinkAction) -> Result<(), AppError> {
    let link_path = resolve_rooted_path(root, &action.link);
    if let Some(parent) = link_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| AppError::io(parent, err))?;
        }
    }

    if fs::symlink_metadata(&link_path).is_ok() {
        if action.force {
            fs::remove_file(&link_path).map_err(|err| AppError::io(&link_path, err))?;
        } else {
            return Ok(());
        }
    }

    symlink(&action.target, &link_path).map_err(|err| AppError::io(&link_path, err))
}

pub fn execute_copy(root: &Path, action: &CopyAction) -> Result<(), AppError> {
    let src = resolve_rooted_path(root, &action.from);
    let dest = resolve_rooted_path(root, &action.to);
    let bytes = fs::read(&src).map_err(|err| AppError::io(&src, err))?;
    write_file_atomic(&dest, &bytes)?;
    apply_mode_and_owner(root, &dest, action.mode.as_deref(), action.owner.as_deref())
}

fn download_expected_hash(action: &FileDownloadAction) -> Result<Option<ExpectedHash>, AppError> {
    let mut found: Option<ExpectedHash> = None;
    for (alg, opt) in [
        (HashAlgorithm::Sha256, &action.sha256),
        (HashAlgorithm::Sha512, &action.sha512),
        (HashAlgorithm::Blake3, &action.blake3),
    ] {
        if let Some(hex) = opt {
            if found.is_some() {
                return Err(AppError::SpecValidation(
                    "file_download must specify at most one hash (sha256, sha512, or blake3)".to_owned(),
                ));
            }
            found = Some(ExpectedHash::new(alg, hex));
        }
    }
    Ok(found)
}

fn apply_mode_and_owner(root: &Path, path: &Path, mode: Option<&str>, owner: Option<&str>) -> Result<(), AppError> {
    if let Some(mode_str) = mode {
        let parsed = parse_octal_mode(mode_str)?;
        fs::set_permissions(path, Permissions::from_mode(parsed)).map_err(|err| AppError::io(path, err))?;
    }
    if let Some(owner_spec) = owner {
        let (uid, gid) = resolve_owner(root, owner_spec)?;
        chown(path, uid, gid).map_err(|err| AppError::io(path, std::io::Error::from(err)))?;
    }
    Ok(())
}

pub fn parse_octal_mode(mode: &str) -> Result<u32, AppError> {
    let trimmed = mode.trim().trim_start_matches("0o");
    u32::from_str_radix(trimmed, 8).map_err(|_| AppError::SpecValidation(format!("invalid octal file mode '{mode}'")))
}

pub fn resolve_owner(root: &Path, owner_spec: &str) -> Result<(Option<Uid>, Option<Gid>), AppError> {
    let (user_part, group_part) = match owner_spec.split_once(':') {
        Some((u, g)) => (u.trim(), Some(g.trim())),
        None => (owner_spec.trim(), None),
    };

    let uid = if user_part.is_empty() {
        None
    } else {
        Some(Uid::from_raw(lookup_uid(root, user_part)?))
    };

    let gid = match group_part {
        Some(g) if !g.is_empty() => Some(Gid::from_raw(lookup_gid(root, g)?)),
        _ => None,
    };

    Ok((uid, gid))
}

pub fn lookup_uid(root: &Path, user: &str) -> Result<u32, AppError> {
    if let Ok(id) = user.parse::<u32>() {
        return Ok(id);
    }
    let passwd_path = resolve_rooted_path(root, "/etc/passwd");
    let content = fs::read_to_string(&passwd_path).map_err(|err| AppError::io(&passwd_path, err))?;
    for line in content.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(_), Some(uid_str)) = (fields.next(), fields.next(), fields.next()) {
            if name == user {
                return uid_str
                    .parse::<u32>()
                    .map_err(|_| AppError::SpecValidation(format!("invalid uid '{uid_str}' for user '{user}'")));
            }
        }
    }
    Err(AppError::SpecValidation(format!(
        "user '{user}' not found in '{}'",
        passwd_path.display()
    )))
}

pub fn lookup_gid(root: &Path, group: &str) -> Result<u32, AppError> {
    if let Ok(id) = group.parse::<u32>() {
        return Ok(id);
    }
    let group_path = resolve_rooted_path(root, "/etc/group");
    let content = fs::read_to_string(&group_path).map_err(|err| AppError::io(&group_path, err))?;
    for line in content.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(_), Some(gid_str)) = (fields.next(), fields.next(), fields.next()) {
            if name == group {
                return gid_str
                    .parse::<u32>()
                    .map_err(|_| AppError::SpecValidation(format!("invalid gid '{gid_str}' for group '{group}'")));
            }
        }
    }
    Err(AppError::SpecValidation(format!(
        "group '{group}' not found in '{}'",
        group_path.display()
    )))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::net::HttpConfig;
    use crate::net::integrity::hash_bytes;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-file-{label}-{}-{id}", std::process::id());
            if let Some(home) = std::env::var_os("HOME") {
                let dir = PathBuf::from(home).join("tmp").join(&name);
                if fs::create_dir_all(&dir).is_ok() {
                    return Self(dir);
                }
            }
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(&name);
            fs::create_dir_all(&dir).expect("create fallback dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn file_write_copy_symlink_and_remove_work_atomically() {
        let root = TempDir::new("ops");
        execute_file_write(
            &root.0,
            &FileWriteEntry {
                path: "/etc/test/script.sh".into(),
                content: "#!/bin/sh\necho hi\n".into(),
                mode: Some("0755".into()),
                owner: None,
            },
        )
        .expect("file_write succeeds");

        let script = root.0.join("etc/test/script.sh");
        assert_eq!(fs::metadata(&script).expect("meta").permissions().mode() & 0o777, 0o755);

        execute_copy(
            &root.0,
            &CopyAction {
                from: "/etc/test/script.sh".into(),
                to: "/etc/test/script-copy.sh".into(),
                mode: Some("0644".into()),
                owner: None,
            },
        )
        .expect("copy succeeds");
        assert_eq!(
            fs::read_to_string(root.0.join("etc/test/script-copy.sh")).expect("read"),
            "#!/bin/sh\necho hi\n"
        );

        execute_symlink(
            &root.0,
            &SymlinkAction {
                target: "/etc/test/script.sh".into(),
                link: "/usr/bin/test-link".into(),
                force: true,
            },
        )
        .expect("symlink succeeds");
        assert!(fs::symlink_metadata(root.0.join("usr/bin/test-link")).is_ok());

        execute_file_remove(
            &root.0,
            &[
                "/usr/bin/test-link".into(),
                "/etc/test".into(),
                "/does/not/exist".into(),
            ],
        )
        .expect("file_remove succeeds");
        assert!(!root.0.join("etc/test").exists());
        assert!(fs::symlink_metadata(root.0.join("usr/bin/test-link")).is_err());
    }

    #[test]
    fn file_download_preserves_existing_file_on_checksum_failure() {
        let payload = b"new-content";
        let sha = hash_bytes(payload, HashAlgorithm::Sha256);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", payload.len());
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(payload);
            }
        });

        let root = TempDir::new("dl");
        let target = root.0.join("etc/target.conf");
        fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
        fs::write(&target, b"original-safe-content").expect("seed original");

        let client = HttpClient::new(HttpConfig {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            retries: 0,
            retry_delay: Duration::from_millis(5),
            user_agent: "archupgrade-test".to_owned(),
        });

        let bad = execute_file_download(
            &root.0,
            &client,
            &FileDownloadAction {
                url: format!("http://{addr}/target.conf"),
                path: "/etc/target.conf".into(),
                sha256: Some("0".repeat(64)),
                sha512: None,
                blake3: None,
                mode: None,
            },
            false,
        );
        assert!(bad.is_err());
        assert_eq!(fs::read(&target).expect("read original"), b"original-safe-content");

        execute_file_download(
            &root.0,
            &client,
            &FileDownloadAction {
                url: format!("http://{addr}/target.conf"),
                path: "/etc/target.conf".into(),
                sha256: Some(sha),
                sha512: None,
                blake3: None,
                mode: Some("0640".into()),
            },
            false,
        )
        .expect("valid download succeeds");
        assert_eq!(fs::read(&target).expect("read new"), payload);
        handle.join().expect("server joins");
    }

    #[test]
    fn resolves_owner_names_from_rooted_passwd_and_group() {
        let root = TempDir::new("owner");
        fs::create_dir_all(root.0.join("etc")).expect("mkdir etc");
        fs::write(
            root.0.join("etc/passwd"),
            "root:x:0:0:root:/root:/bin/bash\nwinesap:x:1000:1000::/home/winesap:/bin/bash\n",
        )
        .expect("write passwd");
        fs::write(root.0.join("etc/group"), "root:x:0:\nalpm:x:970:\n").expect("write group");

        let (uid, gid) = resolve_owner(&root.0, "root:alpm").expect("resolve root:alpm");
        assert_eq!(uid.map(Uid::as_raw), Some(0));
        assert_eq!(gid.map(Gid::as_raw), Some(970));

        let (uid2, gid2) = resolve_owner(&root.0, "1000:1000").expect("resolve numeric");
        assert_eq!(uid2.map(Uid::as_raw), Some(1000));
        assert_eq!(gid2.map(Gid::as_raw), Some(1000));
    }
}
