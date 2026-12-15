mod cli;
mod commands;
mod fmt;
mod progress;
mod repair;
mod resolve;

use anyhow::{Context, Result};
use clap::Parser;
use cli::{Cli, Command};
use salvage_core::{CancelToken, SalvageError};
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.verbose);
    match run(cli) {
        Ok(code) => code,
        Err(e) if is_cancelled(&e) => {
            eprintln!("Cancelled.");
            ExitCode::from(commands::EXIT_CANCELLED)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let cancel = install_ctrlc()?;
    match cli.command {
        Command::List { json } => commands::list(json),
        Command::Image(a) => commands::image(&a, &cancel),
        Command::Scan(a) => commands::scan(&a, &cancel),
        Command::Ls(a) => commands::ls(&a, &cancel),
        Command::Recover(a) => commands::recover(&a, &cancel),
        Command::Repair(a) => repair::run(&a),
    }
}

fn is_cancelled(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<SalvageError>(),
        Some(SalvageError::Cancelled)
    )
}

/// First Ctrl+C asks workers to stop cleanly; a second one exits immediately.
fn install_ctrlc() -> Result<CancelToken> {
    let token = CancelToken::new();
    let handler_token = token.clone();
    ctrlc::set_handler(move || {
        if handler_token.is_cancelled() {
            std::process::exit(i32::from(commands::EXIT_CANCELLED));
        }
        eprintln!("\nStopping... (press Ctrl+C again to force quit)");
        handler_token.cancel();
    })
    .context("could not install Ctrl+C handler")?;
    Ok(token)
}

fn init_logging(verbose: u8) {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"));
    match verbose {
        0 => {}
        1 => {
            builder.filter_level(log::LevelFilter::Info);
        }
        2 => {
            builder.filter_level(log::LevelFilter::Debug);
        }
        _ => {
            builder.filter_level(log::LevelFilter::Trace);
        }
    }
    builder.init();
}
