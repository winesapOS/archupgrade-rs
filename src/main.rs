use std::process::ExitCode;

use clap::Parser;
use tracing::error;

use archupgrade::cli::Cli;
use archupgrade::logging;

fn main() -> ExitCode {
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
