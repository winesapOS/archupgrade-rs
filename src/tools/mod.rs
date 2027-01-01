use std::cmp::Ordering;
use std::fs::{self, File, Permissions};
use std::io::{BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tracing::{info, warn};

use crate::actions::ini::write_file_atomic;
use crate::actions::shell::{CommandRunner, CommandSpec};
use crate::alpm_db::vercmp;
use crate::error::AppError;
use crate::net::HttpClient;
use crate::net::integrity::{DownloadOptions, ExpectedHash, download_to_file};
use crate::spec::schema::{ArchiveSource, ToolsSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AurHelperKind {
    Paru,
    Yay,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTools {
    pub pacman_bin: PathBuf,
    pub pacman_version: Option<String>,
    pub aur_bin: Option<PathBuf>,
    pub aur_kind: Option<AurHelperKind>,
    pub aur_user: Option<String>,
    pub flatpak_bin: Option<PathBuf>,
}

impl Default for ResolvedTools {
    fn default() -> Self {
        Self {
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            pacman_version: None,
            aur_bin: None,
            aur_kind: None,
            aur_user: None,
            flatpak_bin: None,
        }
    }
}

pub fn resolve_tools(
    runner: &dyn CommandRunner,
    client: &HttpClient,
    cli_pacman_bin: Option<&Path>,
    tools_spec: Option<&ToolsSpec>,
    temp_dir: &Path,
    offline: bool,
) -> Result<ResolvedTools, AppError> {
    let (pacman_bin, pacman_version) = resolve_pacman(runner, client, cli_pacman_bin, tools_spec, temp_dir, offline)?;

    let aur_prefer: Vec<String> = tools_spec
        .and_then(|t| t.aur.as_ref())
        .filter(|a| !a.prefer.is_empty())
        .map_or_else(
            || vec!["paru-static".to_owned(), "paru".to_owned(), "yay".to_owned()],
            |a| a.prefer.clone(),
        );
    let aur_user = tools_spec.and_then(|t| t.aur.as_ref()).and_then(|a| a.user.clone());

    let (aur_bin, aur_kind) = resolve_aur_helper(&aur_prefer);
    let flatpak_bin = find_executable("flatpak");

    Ok(ResolvedTools {
        pacman_bin,
        pacman_version,
        aur_bin,
        aur_kind,
        aur_user,
        flatpak_bin,
    })
}

fn resolve_pacman(
    runner: &dyn CommandRunner,
    client: &HttpClient,
    cli_pacman_bin: Option<&Path>,
    tools_spec: Option<&ToolsSpec>,
    temp_dir: &Path,
    offline: bool,
) -> Result<(PathBuf, Option<String>), AppError> {
    if let Some(explicit) = cli_pacman_bin {
        let ver = probe_pacman_version(runner, explicit);
        return Ok((explicit.to_path_buf(), ver));
    }

    let pacman_spec = tools_spec.and_then(|t| t.pacman_static.as_ref());
    let prefer_static = pacman_spec.is_none_or(|p| p.prefer);
    let min_ver = pacman_spec.and_then(|p| p.min_version.as_deref());

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(spec_path) = pacman_spec.and_then(|p| p.path.as_deref()) {
        candidates.push(PathBuf::from(spec_path));
    }
    if prefer_static {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("pacman-static"));
            }
        }
        candidates.push(PathBuf::from("/usr/bin/pacman-static"));
        candidates.push(PathBuf::from("/usr/local/bin/pacman-static"));
    }

    let mut best_fallback: Option<(PathBuf, Option<String>)> = None;
    for candidate in &candidates {
        if !is_executable_file(candidate) {
            continue;
        }
        let ver = probe_pacman_version(runner, candidate);
        if meets_min_version(ver.as_deref(), min_ver) {
            return Ok((candidate.clone(), ver));
        }
        if best_fallback.is_none() {
            best_fallback = Some((candidate.clone(), ver));
        }
    }

    if let Some(bootstrap) = pacman_spec.and_then(|p| p.bootstrap.as_ref()) {
        if !offline {
            match bootstrap_pacman_static(runner, client, bootstrap, temp_dir) {
                Ok((bin, ver)) if meets_min_version(ver.as_deref(), min_ver) => {
                    info!(path = %bin.display(), version = ?ver, "bootstrapped verified pacman-static");
                    return Ok((bin, ver));
                }
                Ok((bin, ver)) => {
                    warn!(
                        path = %bin.display(),
                        version = ?ver,
                        min_version = ?min_ver,
                        "bootstrapped pacman-static did not meet min_version"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "failed bootstrapping pacman-static; falling back");
                }
            }
        }
    }

    if let Some(fallback) = best_fallback {
        return Ok(fallback);
    }

    let sys_pacman = find_executable("pacman").unwrap_or_else(|| PathBuf::from("/usr/bin/pacman"));
    let ver = probe_pacman_version(runner, &sys_pacman);
    Ok((sys_pacman, ver))
}

fn bootstrap_pacman_static(
    runner: &dyn CommandRunner,
    client: &HttpClient,
    src: &ArchiveSource,
    temp_dir: &Path,
) -> Result<(PathBuf, Option<String>), AppError> {
    let dl_dir = temp_dir.join("bootstrap");
    fs::create_dir_all(&dl_dir).map_err(|err| AppError::io(&dl_dir, err))?;

    let archive_path = dl_dir.join("pacman-static.download");
    let opts = DownloadOptions {
        expected_hash: Some(ExpectedHash::new(src.hash_algorithm, &src.hash)),
        continue_download: false,
        verification_retries: client.config().retries,
        speed_limit: None,
    };
    download_to_file(client, &src.url, &archive_path, &opts)?;

    let bin_dest = dl_dir.join("pacman-static");
    extract_pacman_static_from_archive(&archive_path, &src.url, &bin_dest)?;
    let _ = fs::remove_file(&archive_path);

    let ver = probe_pacman_version(runner, &bin_dest);
    Ok((bin_dest, ver))
}

pub fn extract_pacman_static_from_archive(
    archive_path: &Path,
    url_hint: &str,
    dest_bin: &Path,
) -> Result<(), AppError> {
    let lower = url_hint.to_ascii_lowercase();
    let bytes = if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        let file = File::open(archive_path).map_err(|err| AppError::io(archive_path, err))?;
        let mut reader = BufReader::new(file);
        let mut tar_bytes = Vec::new();
        lzma_rs::xz_decompress(&mut reader, &mut tar_bytes).map_err(|err| {
            AppError::Preflight(format!(
                "failed decompressing xz archive '{}': {err}",
                archive_path.display()
            ))
        })?;
        extract_binary_from_tar(tar_bytes.as_slice())?
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        let file = File::open(archive_path).map_err(|err| AppError::io(archive_path, err))?;
        let decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file)).map_err(|err| {
            AppError::Preflight(format!(
                "failed decompressing zstd archive '{}': {err}",
                archive_path.display()
            ))
        })?;
        extract_binary_from_tar(decoder)?
    } else if lower.ends_with(".tar") {
        let file = File::open(archive_path).map_err(|err| AppError::io(archive_path, err))?;
        extract_binary_from_tar(BufReader::new(file))?
    } else {
        fs::read(archive_path).map_err(|err| AppError::io(archive_path, err))?
    };

    write_file_atomic(dest_bin, &bytes)?;
    fs::set_permissions(dest_bin, Permissions::from_mode(0o755)).map_err(|err| AppError::io(dest_bin, err))?;
    Ok(())
}

fn extract_binary_from_tar<R: Read>(reader: R) -> Result<Vec<u8>, AppError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|err| AppError::Preflight(format!("failed reading tar entries: {err}")))?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|err| AppError::Preflight(format!("failed reading tar entry: {err}")))?;
        let path = entry
            .path()
            .map_err(|err| AppError::Preflight(format!("invalid tar entry path: {err}")))?;
        let file_name = path.file_name().and_then(|s| s.to_str());
        if matches!(file_name, Some("pacman-static" | "pacman")) && entry.header().entry_type().is_file() {
            let mut out = Vec::new();
            entry
                .read_to_end(&mut out)
                .map_err(|err| AppError::Preflight(format!("failed reading binary from tar: {err}")))?;
            return Ok(out);
        }
    }

    Err(AppError::Preflight(
        "pacman-static binary not found inside bootstrap archive".to_owned(),
    ))
}

#[must_use]
pub fn parse_pacman_version(output: &str) -> Option<String> {
    for line in output.lines() {
        let Some(pos) = line.find("Pacman v") else {
            continue;
        };
        let rest = &line[pos + "Pacman v".len()..];
        let token = rest.split_whitespace().next()?;
        let cleaned = token.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    None
}

#[must_use]
pub fn meets_min_version(found: Option<&str>, min: Option<&str>) -> bool {
    let Some(min_ver) = min else {
        return true;
    };
    let Some(actual) = found else {
        return false;
    };
    vercmp(actual, min_ver) != Ordering::Less
}

pub fn refresh_static_tools(tools: &mut ResolvedTools, runner: &dyn CommandRunner) -> bool {
    let mut changed = false;

    if !is_binary_named(&tools.pacman_bin, "pacman-static") {
        for candidate in ["/usr/bin/pacman-static", "/usr/local/bin/pacman-static"] {
            let path = Path::new(candidate);
            if !is_executable_file(path) {
                continue;
            }
            if let Some(ver) = probe_pacman_version(runner, path) {
                info!(
                    previous = %tools.pacman_bin.display(),
                    selected = %path.display(),
                    version = %ver,
                    "switched to newly available pacman-static"
                );
                tools.pacman_bin = path.to_path_buf();
                tools.pacman_version = Some(ver);
                changed = true;
                break;
            }
        }
    }

    if !tools
        .aur_bin
        .as_deref()
        .is_some_and(|p| is_binary_named(p, "paru-static"))
    {
        for candidate in ["/usr/bin/paru-static", "/usr/local/bin/paru-static"] {
            let path = Path::new(candidate);
            if is_executable_file(path) {
                info!(
                    selected = %path.display(),
                    "switched to newly available paru-static"
                );
                tools.aur_bin = Some(path.to_path_buf());
                tools.aur_kind = Some(AurHelperKind::Paru);
                changed = true;
                break;
            }
        }
    }

    changed
}

fn is_binary_named(path: &Path, expected: &str) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(expected)
}

fn probe_pacman_version(runner: &dyn CommandRunner, bin: &Path) -> Option<String> {
    let spec = CommandSpec::new(bin.display().to_string(), ["--version"]);
    let res = runner.run(&spec).ok()?;
    if !res.success() {
        return None;
    }
    parse_pacman_version(&res.stdout)
}

fn resolve_aur_helper(prefer: &[String]) -> (Option<PathBuf>, Option<AurHelperKind>) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));

    for name in prefer {
        if let Some(dir) = &exe_dir {
            let sibling = dir.join(name);
            if is_executable_file(&sibling) {
                let kind = classify_aur_helper(name);
                return (Some(sibling), Some(kind));
            }
        }
        if let Some(path) = find_executable(name) {
            let kind = classify_aur_helper(name);
            return (Some(path), Some(kind));
        }
    }
    (None, None)
}

#[must_use]
pub fn classify_aur_helper(name_or_path: &str) -> AurHelperKind {
    let lower = name_or_path.to_ascii_lowercase();
    if lower.contains("yay") {
        AurHelperKind::Yay
    } else {
        AurHelperKind::Paru
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    for standard in ["/usr/bin", "/usr/local/bin"] {
        let path = Path::new(standard).join(name);
        if is_executable_file(&path) {
            return Some(path);
        }
    }

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let path = dir.join(name);
        if is_executable_file(&path) {
            return Some(path);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let name = format!("archupgrade-tools-{label}-{}-{id}", std::process::id());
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
    fn parses_pacman_5_6_and_7_version_banners() {
        assert_eq!(
            parse_pacman_version(" .--.                  Pacman v5.2.2 - libalpm v12.0.2\n"),
            Some("5.2.2".to_owned())
        );
        assert_eq!(
            parse_pacman_version(" .--.                  Pacman v6.1.0 - libalpm v14.0.0\n"),
            Some("6.1.0".to_owned())
        );
        assert_eq!(
            parse_pacman_version(" .--.                  Pacman v7.0.0 - libalpm v15.0.0\n"),
            Some("7.0.0".to_owned())
        );
        assert!(meets_min_version(Some("7.0.0"), Some("7.0.0")));
        assert!(!meets_min_version(Some("6.1.0"), Some("7.0.0")));
    }

    #[test]
    fn extracts_pacman_static_binary_from_tar_archive() {
        let dir = TempDir::new("tar");
        let tar_path = dir.0.join("pacman-static.tar");
        {
            let file = File::create(&tar_path).expect("create tar");
            let mut builder = tar::Builder::new(file);
            let payload = b"#!/bin/sh\necho Pacman v7.0.0\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "usr/bin/pacman-static", &payload[..])
                .expect("append tar entry");
            builder.finish().expect("finish tar");
        }

        let dest = dir.0.join("extracted-pacman-static");
        extract_pacman_static_from_archive(&tar_path, "https://example.org/pacman-static.tar", &dest)
            .expect("extract tar succeeds");

        assert_eq!(
            fs::read(&dest).expect("read extracted"),
            b"#!/bin/sh\necho Pacman v7.0.0\n"
        );
        assert_eq!(fs::metadata(&dest).expect("meta").permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn classifies_paru_and_yay_helpers() {
        assert_eq!(classify_aur_helper("paru-static"), AurHelperKind::Paru);
        assert_eq!(classify_aur_helper("/usr/bin/paru"), AurHelperKind::Paru);
        assert_eq!(classify_aur_helper("/usr/local/bin/yay"), AurHelperKind::Yay);
    }

    #[test]
    fn is_binary_named_matches_exact_filename() {
        assert!(is_binary_named(Path::new("/usr/bin/pacman-static"), "pacman-static"));
        assert!(!is_binary_named(Path::new("/usr/bin/pacman"), "pacman-static"));
        assert!(is_binary_named(Path::new("/usr/local/bin/paru-static"), "paru-static"));
    }
}
