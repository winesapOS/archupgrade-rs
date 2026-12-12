use std::process::ExitCode;

use clap::Parser;
use tracing::error;

use archupgrade::cli::{Cli, locked_client_guard_message};
use archupgrade::error::EXIT_PREFLIGHT;
use archupgrade::logging;

fn main() -> ExitCode {
    if let Some(argv0) = std::env::args().next() {
        if let Some(message) = locked_client_guard_message(&argv0) {
            eprintln!("{message}");
            return ExitCode::from(EXIT_PREFLIGHT);
        }
    }

    let cli = Cli::parse();

    if let Err(err) = logging::init_logging(cli.global.log_file.as_deref()) {
        eprintln!("error: {err}");
        return err.to_exit_code();
    }

    match archupgrade::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!(exit_code = err.exit_code(), error = %err, "archupgrade exited with error");
            err.to_exit_code()
        }
    }
}
