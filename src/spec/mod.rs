pub mod loader;
pub mod schema;
pub mod validator;
pub mod vars;

use semver::Version;

use crate::error::AppError;
use crate::spec::schema::{RawSpec, SUPPORTED_SPEC_MAJOR};

pub fn parse_raw_spec(yaml: &str) -> Result<RawSpec, AppError> {
    let deserializer = serde_yaml_ng::Deserializer::from_str(yaml);
    let spec: RawSpec = serde_yaml_ng::with::singleton_map_recursive::deserialize(deserializer)
        .map_err(|err| AppError::SpecValidation(format!("yaml parse error: {err}")))?;
    check_spec_version(&spec.version)?;
    Ok(spec)
}

pub fn check_spec_version(version_str: &str) -> Result<Version, AppError> {
    let parsed = Version::parse(version_str)
        .map_err(|err| AppError::SpecValidation(format!("invalid semver version '{version_str}': {err}")))?;
    if parsed.major > SUPPORTED_SPEC_MAJOR {
        return Err(AppError::SpecValidation(format!(
            "spec version '{parsed}' is newer than supported major version {SUPPORTED_SPEC_MAJOR}"
        )));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::schema::{ActionKind, Backend, Condition, HashAlgorithm, PackageEntry};

    #[test]
    fn parses_minimal_spec_and_alpha_semver() {
        let yaml = r#"
version: "0.0.1-alpha"
upgrade:
  phases:
    - name: "first"
      backend: libalpm
      message: "Upgrading..."
      packages:
        - name: "package_a"
          url: "https://archive.archlinux.org/p/package_a.tar.zst"
          hash: "abc123"
          hash-algorithm: "sha256"
"#;
        let spec = parse_raw_spec(yaml).expect("minimal archupgrade-go spec should parse");
        let upgrade = spec.upgrade.expect("upgrade section present");
        assert_eq!(upgrade.phases.len(), 1);
        assert_eq!(upgrade.phases[0].backend, Some(Backend::Pacman));
        assert!(matches!(
            &upgrade.phases[0].packages[0],
            PackageEntry::Archive(pkg) if pkg.hash_algorithm == HashAlgorithm::Sha256
        ));
    }

    #[test]
    fn parses_full_v1_spec_with_conditions_and_actions() {
        let yaml = r#"
version: "1.0.0"
vars:
  user: "winesap"
includes:
  - "./upstream/arch-news-jdk21.yml"
  - url: "https://example.org/spec.yml"
    sha256: "deadbeef"
preflight:
  require_root: true
  required_space: "4GiB"
  connectivity:
    enabled: true
    url: "https://ping.archlinux.org/"
  tools:
    pacman_static:
      prefer: true
      min_version: "7.0.0"
    aur:
      prefer:
        - "paru-static"
        - "yay"
      user: "{{user}}"
upgrade:
  phases:
    - name: "prep"
      actions:
        - when:
            all:
              - distro: "manjaro"
              - not:
                  file_exists: "/etc/skip"
          package_install:
            backend: pacman
            packages:
              - "archlinux-keyring"
              - "manjaro-keyring"
        - ini_edit:
            path: "/etc/pacman.conf"
            ops:
              - delete_section: "community"
              - ensure_section:
                  section: "winesapos-rolling"
                  before: "core"
              - set_key:
                  section: "winesapos-rolling"
                  key: "Server"
                  value: "https://winesapos.lukeshort.cloud/repo/$repo/$arch"
        - set_flag: "reinstall_fatx"
finalize:
  shell:
    - "mkinitcpio -P"
  clean-caches: true
  sync: true
  verify:
    pacman_up_to_date: true
    aur_up_to_date: true
    connectivity: true
"#;
        let spec = parse_raw_spec(yaml).expect("full v1 spec should parse");
        assert_eq!(spec.includes.len(), 2);
        let phases = &spec.upgrade.expect("upgrade").phases;
        assert_eq!(phases[0].actions.len(), 3);
        assert!(matches!(phases[0].actions[0].when, Some(Condition::All(_))));
        assert!(matches!(phases[0].actions[2].action, ActionKind::SetFlag(ref f) if f == "reinstall_fatx"));
        assert!(spec.finalize.expect("finalize").clean_caches);
    }

    #[test]
    fn rejects_unsupported_future_major_version() {
        let yaml = "version: \"2.0.0\"\n";
        let err = parse_raw_spec(yaml).expect_err("major version 2 must fail");
        assert!(err.to_string().contains("newer than supported major version"));
    }

    #[test]
    fn rejects_unknown_top_level_field() {
        let yaml = "version: \"1.0.0\"\ntypo_field: true\n";
        assert!(parse_raw_spec(yaml).is_err());
    }
}
