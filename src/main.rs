use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--version" | "-V") => {
            println!("{}", archupgrade::version_banner());
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: archupgrade --version");
            ExitCode::from(2)
        }
    }
}
