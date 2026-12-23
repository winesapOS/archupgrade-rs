pub mod actions;
pub mod alpm_db;
pub mod backends;
pub mod cli;
pub mod conditions;
pub mod engine;
pub mod error;
pub mod logging;
pub mod net;
pub mod self_update;
pub mod spec;
pub mod state;
pub mod sysinfo;
pub mod tools;

use tracing::debug;

use crate::cli::{Cli, Command, GlobalOptions, ProgressFormat};
use crate::error::AppError;
use crate::spec::{count_phases, format_plan, load_and_validate_spec};
use crate::state::{StateStore, format_status_human, format_status_json};

#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[must_use]
pub fn version_banner() -> String {
    format!("archupgrade {}", version())
}

pub fn run(cli: Cli) -> Result<(), AppError> {
    debug!(root = %cli.global.root.display(), dry_run = cli.global.dry_run, "starting archupgrade");

    match cli.command {
        Command::Apply { spec } => engine::apply_spec(&spec, &cli.global),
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
        Command::Status => run_status(&cli.global),
        Command::Download(args) => net::run_download(&args, cli.global.offline),
        Command::Ini(args) => actions::ini::run_ini_cli(&args.action),
        Command::SelfUpdate(args) => self_update::run_self_update_cli(&args, cli.global.offline),
    }
}

fn run_status(global: &GlobalOptions) -> Result<(), AppError> {
    let store = StateStore::for_root(&global.root);
    let state = store.load()?;
    match global.progress_format {
        ProgressFormat::Json => {
            println!("{}", format_status_json(state.as_ref())?);
        }
        ProgressFormat::Human | ProgressFormat::Quiet => {
            print!("{}", format_status_human(state.as_ref(), store.path()));
        }
    }
    Ok(())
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
