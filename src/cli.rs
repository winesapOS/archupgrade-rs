use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use clap::{Args, Parser, Subcommand, ValueEnum};

pub const LOCKED_CLIENT_NAMES: &[&str] = &["pacman", "pacman-static", "paru", "paru-static", "yay", "pamac"];

#[must_use]
pub fn locked_client_guard_message(argv0: &str) -> Option<String> {
    let name = Path::new(argv0).file_name().and_then(OsStr::to_str)?;
    if LOCKED_CLIENT_NAMES.contains(&name) {
        return Some(format!(
            "error: '{name}' is disabled while system packages are managed by archupgrade; \
             run 'archupgrade status' or 'archupgrade apply <spec>' instead"
        ));
    }
    None
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ProgressFormat {
    #[default]
    Human,
    Json,
    Quiet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarAssignment {
    pub key: String,
    pub value: String,
}

impl FromStr for VarAssignment {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let Some((key, value)) = input.split_once('=') else {
            return Err(format!("expected KEY=VALUE, got '{input}'"));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err("variable name must not be empty".to_owned());
        }
        Ok(Self {
            key: key.to_owned(),
            value: value.to_owned(),
        })
    }
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "archupgrade",
    version,
    about = "Statically compiled, declarative upgrade engine for Arch Linux distributions"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOptions,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Args)]
pub struct GlobalOptions {
    #[arg(long, global = true, default_value = "/")]
    pub root: PathBuf,

    #[arg(long, global = true, env = "TMPDIR")]
    pub temp_dir: Option<PathBuf>,

    #[arg(long, global = true)]
    pub log_file: Option<PathBuf>,

    #[arg(long, global = true, value_enum, default_value_t = ProgressFormat::Human)]
    pub progress_format: ProgressFormat,

    #[arg(long, global = true)]
    pub progress_hook: Option<String>,

    #[arg(long = "var", global = true, value_name = "KEY=VALUE")]
    pub vars: Vec<VarAssignment>,

    #[arg(long, global = true)]
    pub dry_run: bool,

    #[arg(long, global = true)]
    pub offline: bool,

    #[arg(long, global = true)]
    pub no_reboot: bool,

    #[arg(long, global = true, conflicts_with = "fresh")]
    pub resume: bool,

    #[arg(long, global = true, conflicts_with = "resume")]
    pub fresh: bool,

    #[arg(long, global = true)]
    pub pacman_bin: Option<PathBuf>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    Apply { spec: String },
    Validate { spec: String },
    Plan { spec: String },
    Status,
    Download(DownloadArgs),
    Ini(IniArgs),
    SelfUpdate(SelfUpdateArgs),
}

#[derive(Debug, Clone, Args)]
pub struct DownloadArgs {
    pub url: String,

    #[arg(short = 'o', long, conflicts_with = "output_dir")]
    pub output: Option<PathBuf>,

    #[arg(long, conflicts_with = "output")]
    pub output_dir: Option<PathBuf>,

    #[arg(long, default_value_t = 30)]
    pub connect_timeout: u64,

    #[arg(long, default_value_t = 300)]
    pub timeout: u64,

    #[arg(long, default_value_t = 3)]
    pub retry: u32,

    #[arg(long, default_value_t = 5)]
    pub retry_delay: u64,

    #[arg(short = 'C', long = "continue")]
    pub continue_download: bool,

    #[arg(short = 'Y', long, default_value_t = 0)]
    pub speed_limit: u64,

    #[arg(short = 'y', long, default_value_t = 30)]
    pub speed_time: u64,

    #[arg(long)]
    pub sha256: Option<String>,

    #[arg(long)]
    pub sha512: Option<String>,

    #[arg(long)]
    pub blake3: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct IniArgs {
    #[command(subcommand)]
    pub action: IniAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum IniAction {
    Get {
        file: PathBuf,
        section: String,
        key: Option<String>,
    },
    Set {
        file: PathBuf,
        section: String,
        key: String,
        value: Option<String>,
        #[arg(long)]
        no_spaces: bool,
        #[arg(long)]
        create: bool,
    },
    Del {
        file: PathBuf,
        section: String,
        key: Option<String>,
    },
    RenameSection {
        file: PathBuf,
        old_section: String,
        new_section: String,
    },
    EnsureSection {
        file: PathBuf,
        section: String,
        #[arg(long, conflicts_with = "after")]
        before: Option<String>,
        #[arg(long, conflicts_with = "before")]
        after: Option<String>,
    },
}

#[derive(Debug, Clone, Args)]
pub struct SelfUpdateArgs {
    #[arg(long)]
    pub manifest_url: Option<String>,

    #[arg(long)]
    pub check_only: bool,

    #[arg(long)]
    pub auto_reexec: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_apply_with_global_flags_and_vars() {
        let cli = Cli::try_parse_from([
            "archupgrade",
            "--root",
            "/mnt",
            "--dry-run",
            "--progress-format",
            "json",
            "--var",
            "user=winesap",
            "--var",
            "image_type=performance",
            "apply",
            "specs/arch-base.yml",
        ])
        .expect("valid apply arguments should parse");

        assert_eq!(cli.global.root, PathBuf::from("/mnt"));
        assert!(cli.global.dry_run);
        assert_eq!(cli.global.progress_format, ProgressFormat::Json);
        assert_eq!(cli.global.vars.len(), 2);
        assert_eq!(cli.global.vars[0].key, "user");
        assert_eq!(cli.global.vars[0].value, "winesap");
        assert!(matches!(cli.command, Command::Apply { ref spec } if spec == "specs/arch-base.yml"));
    }

    #[test]
    fn parses_download_xfercommand_shape() {
        let cli = Cli::try_parse_from([
            "archupgrade",
            "download",
            "--connect-timeout",
            "60",
            "--retry",
            "10",
            "--retry-delay",
            "5",
            "--speed-limit",
            "102400",
            "--speed-time",
            "30",
            "-o",
            "/var/cache/pacman/pkg/foo.pkg.tar.zst.part",
            "https://geo.mirror.pkgbuild.com/core/os/x86_64/foo.pkg.tar.zst",
        ])
        .expect("xfercommand shape should parse");

        let Command::Download(args) = cli.command else {
            panic!("expected download command");
        };
        assert_eq!(args.connect_timeout, 60);
        assert_eq!(args.retry, 10);
        assert_eq!(args.retry_delay, 5);
        assert_eq!(args.speed_limit, 102_400);
        assert_eq!(args.speed_time, 30);
        assert_eq!(
            args.output,
            Some(PathBuf::from("/var/cache/pacman/pkg/foo.pkg.tar.zst.part"))
        );
    }

    #[test]
    fn parses_ini_subcommands_including_sectionless_grub() {
        let cli = Cli::try_parse_from([
            "archupgrade",
            "ini",
            "set",
            "/etc/default/grub",
            "",
            "GRUB_GFXMODE",
            "1280x720,auto",
            "--no-spaces",
        ])
        .expect("ini set should parse");

        let Command::Ini(args) = cli.command else {
            panic!("expected ini command");
        };
        assert!(matches!(
            args.action,
            IniAction::Set {
                ref section,
                ref key,
                no_spaces: true,
                ..
            } if section.is_empty() && key == "GRUB_GFXMODE"
        ));
    }

    #[test]
    fn rejects_conflicting_resume_and_fresh() {
        let result = Cli::try_parse_from(["archupgrade", "--resume", "--fresh", "status"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_invalid_var_assignment() {
        assert!("missing_equals".parse::<VarAssignment>().is_err());
        assert!("=empty_key".parse::<VarAssignment>().is_err());
    }

    #[test]
    fn detects_locked_client_symlink_names() {
        assert!(locked_client_guard_message("pacman").is_some());
        assert!(locked_client_guard_message("/usr/bin/pacman").is_some());
        assert!(locked_client_guard_message("/usr/local/bin/paru-static").is_some());
        assert!(locked_client_guard_message("/usr/bin/yay").is_some());
        assert!(locked_client_guard_message("/usr/bin/pamac").is_some());
        assert!(locked_client_guard_message("archupgrade").is_none());
        assert!(locked_client_guard_message("/usr/bin/archupgrade").is_none());
    }
}
