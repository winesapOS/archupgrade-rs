pub mod actions;
pub mod alpm_db;
pub mod backends;
pub mod cli;
pub mod conditions;
pub mod engine;
pub mod error;
pub mod logging;
pub mod net;
pub mod spec;
pub mod state;
pub mod sysinfo;
pub mod tools;

use tracing::info;

use crate::cli::{Cli, Command};
use crate::error::AppError;
use crate::spec::{count_phases, format_plan, load_and_validate_spec};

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
        Command::Validate { spec } => {
            let graph = load_and_validate_spec(&spec, &cli.global.root, &cli.global.vars, cli.global.offline)?;
            println!(
                "Valid specification: {} spec(s), {} phase(s)",
                graph.specs.len(),
                count_phases(&graph)
            );
            Ok(())
        }
        Command::Plan { spec } => {
            let graph = load_and_validate_spec(&spec, &cli.global.root, &cli.global.vars, cli.global.offline)?;
            print!("{}", format_plan(&graph));
            Ok(())
        }
        Command::Status => Err(AppError::NotImplemented("status".to_owned())),
        Command::Download(args) => net::run_download(&args, cli.global.offline),
        Command::Ini(args) => actions::ini::run_ini_cli(&args.action),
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
