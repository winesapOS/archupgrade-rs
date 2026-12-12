pub mod cli;
pub mod error;
pub mod logging;
pub mod spec;

use tracing::info;

use crate::cli::{Cli, Command};
use crate::error::AppError;

#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[must_use]
pub fn version_banner() -> String {
    format!("archupgrade {}", version())
}

pub fn run(cli: Cli) -> Result<(), AppError> {
    info!(root = %cli.global.root.display(), dry_run = cli.global.dry_run, "starting archupgrade");

    match cli.command {
        Command::Apply { spec } => Err(AppError::NotImplemented(format!("apply {spec}"))),
        Command::Validate { spec } => Err(AppError::NotImplemented(format!("validate {spec}"))),
        Command::Plan { spec } => Err(AppError::NotImplemented(format!("plan {spec}"))),
        Command::Status => Err(AppError::NotImplemented("status".to_owned())),
        Command::Download(_) => Err(AppError::NotImplemented("download".to_owned())),
        Command::Ini(_) => Err(AppError::NotImplemented("ini".to_owned())),
        Command::SelfUpdate(_) => Err(AppError::NotImplemented("self-update".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_banner_includes_crate_version() {
        let banner = version_banner();
        assert!(banner.starts_with("archupgrade "));
        assert!(banner.ends_with(version()));
    }
}
