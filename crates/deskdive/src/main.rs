//! DeskDive binary entrypoint.

mod cli;
mod commands;
mod fixture;
mod hud;
mod runtime;

use clap::Parser;
use cli::Cli;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let _log_guard = match runtime::init_logging(&cli) {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    hud::run_with_hud_main_thread(cli, |cli, hud_handle| {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!("error: failed to initialize async runtime: {err}");
                return ExitCode::FAILURE;
            }
        };

        let exit_code = match rt.block_on(runtime::run_cli(cli, hud_handle)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                if !err.is_empty() {
                    eprintln!("error: {err}");
                }
                ExitCode::FAILURE
            }
        };
        // Bounded shutdown guarantees open stdin / stalled stdout on MCP pipes never hang exit.
        rt.shutdown_timeout(Duration::from_millis(250));
        exit_code
    })
}
