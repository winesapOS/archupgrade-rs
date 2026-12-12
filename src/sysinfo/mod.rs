pub mod lock;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::AppError;

pub use lock::InstanceLock;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DistroInfo {
    pub id: String,
    pub id_like: Vec<String>,
    pub name: Option<String>,
    pub version_id: Option<String>,
    pub variant_id: Option<String>,
}

impl DistroInfo {
    #[must_use]
    pub fn matches_distro(&self, expected: &str) -> bool {
        self.id.eq_ignore_ascii_case(expected)
    }

    #[must_use]
    pub fn matches_distro_like(&self, expected: &str) -> bool {
        self.matches_distro(expected) || self.id_like.iter().any(|item| item.eq_ignore_ascii_case(expected))
    }
}

pub fn detect_distro(root: &Path) -> Result<DistroInfo, AppError> {
    let candidates = [root.join("etc/os-release"), root.join("usr/lib/os-release")];
    for candidate in &candidates {
        match std::fs::read_to_string(candidate) {
            Ok(content) => return Ok(parse_os_release(&content)),
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(AppError::io(candidate, err)),
        }
    }
    Ok(DistroInfo {
        id: "unknown".to_owned(),
        ..DistroInfo::default()
    })
}

#[must_use]
pub fn parse_os_release(content: &str) -> DistroInfo {
    let mut info = DistroInfo::default();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let value = unquote_os_release_value(raw_val.trim());
        match key.trim() {
            "ID" => info.id = value.to_ascii_lowercase(),
            "ID_LIKE" => {
                info.id_like = value.split_whitespace().map(str::to_ascii_lowercase).collect();
            }
            "NAME" => info.name = Some(value),
            "VERSION_ID" => info.version_id = Some(value),
            "VARIANT_ID" => info.variant_id = Some(value),
            _ => {}
        }
    }
    if info.id.is_empty() {
        info.id = "unknown".to_owned();
    }
    info
}

fn unquote_os_release_value(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw[1..raw.len() - 1].to_owned();
    }
    raw.to_owned()
}

#[must_use]
pub fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

pub fn sync_filesystems() {
    rustix::fs::sync();
}

pub fn parse_byte_size(input: &str) -> Result<u64, AppError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::SpecValidation("byte size must not be empty".to_owned()));
    }

    let split_idx = trimmed
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(trimmed.len());

    let (num_str, unit_raw) = trimmed.split_at(split_idx);
    let number: u64 = num_str
        .parse()
        .map_err(|_| AppError::SpecValidation(format!("invalid byte size '{input}'")))?;

    let unit = unit_raw.trim().to_ascii_lowercase();
    let multiplier: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kib" => 1_024,
        "m" | "mib" => 1_024_u64.pow(2),
        "g" | "gib" => 1_024_u64.pow(3),
        "t" | "tib" => 1_024_u64.pow(4),
        "kb" => 1_000,
        "mb" => 1_000_u64.pow(2),
        "gb" => 1_000_u64.pow(3),
        "tb" => 1_000_u64.pow(4),
        _ => {
            return Err(AppError::SpecValidation(format!(
                "unknown byte size unit '{unit_raw}' in '{input}'"
            )));
        }
    };

    number
        .checked_mul(multiplier)
        .ok_or_else(|| AppError::SpecValidation(format!("byte size '{input}' overflows u64")))
}

pub fn available_space_bytes(path: &Path) -> Result<u64, AppError> {
    let stat = rustix::fs::statvfs(path).map_err(|err| AppError::io(path, std::io::Error::from(err)))?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

pub fn check_required_space(root: &Path, required_spec: &str) -> Result<(), AppError> {
    let required = parse_byte_size(required_spec)?;
    let available = available_space_bytes(root)?;
    if available < required {
        return Err(AppError::Preflight(format!(
            "insufficient free space on '{}': {available} bytes available, {required} bytes ({required_spec}) required",
            root.display()
        )));
    }
    Ok(())
}

#[must_use]
pub fn resolve_temp_dir(root: &Path, cli_override: Option<&Path>) -> PathBuf {
    if let Some(dir) = cli_override {
        return dir.to_path_buf();
    }
    if is_root() {
        return root.join("var/cache/archupgrade/tmp");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("tmp/archupgrade");
    }
    PathBuf::from("archupgrade-tmp")
}

#[must_use]
pub fn default_lock_path(root: &Path, temp_dir: &Path) -> PathBuf {
    if is_root() {
        root.join("run/archupgrade.lock")
    } else {
        temp_dir.join("archupgrade.lock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arch_manjaro_steamos_and_winesapos_os_release() {
        let arch = parse_os_release("NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n");
        assert!(arch.matches_distro("arch"));
        assert!(arch.matches_distro_like("arch"));
        assert_eq!(arch.name.as_deref(), Some("Arch Linux"));

        let manjaro = parse_os_release("NAME=\"Manjaro Linux\"\nID=manjaro\nID_LIKE=arch\n");
        assert!(manjaro.matches_distro("manjaro"));
        assert!(manjaro.matches_distro_like("arch"));
        assert!(!manjaro.matches_distro("arch"));

        let steamos =
            parse_os_release("NAME=\"SteamOS\"\nID=steamos\nID_LIKE=\"arch\"\nVERSION_ID=3.4\nVARIANT_ID=steamdeck\n");
        assert!(steamos.matches_distro("steamos"));
        assert!(steamos.matches_distro_like("arch"));
        assert_eq!(steamos.version_id.as_deref(), Some("3.4"));
        assert_eq!(steamos.variant_id.as_deref(), Some("steamdeck"));

        let winesapos = parse_os_release("ID=winesapos\nID_LIKE=\"arch manjaro\"\n");
        assert!(winesapos.matches_distro("winesapos"));
        assert!(winesapos.matches_distro_like("manjaro"));
        assert!(winesapos.matches_distro_like("arch"));
    }

    #[test]
    fn parses_binary_decimal_and_raw_byte_sizes() {
        assert_eq!(parse_byte_size("1024").expect("raw bytes"), 1_024);
        assert_eq!(parse_byte_size("4GiB").expect("4GiB"), 4 * 1_024_u64.pow(3));
        assert_eq!(parse_byte_size("500M").expect("500M"), 500 * 1_024_u64.pow(2));
        assert_eq!(parse_byte_size("2GB").expect("2GB"), 2 * 1_000_u64.pow(3));
        assert_eq!(parse_byte_size("10 KiB").expect("10 KiB"), 10_240);
        assert!(parse_byte_size("").is_err());
        assert!(parse_byte_size("10ZB").is_err());
    }

    #[test]
    fn queries_real_available_space_on_workspace() {
        let bytes = available_space_bytes(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("statvfs works");
        assert!(bytes > 0);
        check_required_space(Path::new(env!("CARGO_MANIFEST_DIR")), "1B").expect("1 byte available");
    }

    #[test]
    fn honors_cli_temp_dir_override() {
        let custom = Path::new("/custom/tmp");
        assert_eq!(resolve_temp_dir(Path::new("/"), Some(custom)), custom);
    }
}
