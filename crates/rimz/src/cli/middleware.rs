use std::io::Write;

use anyhow::Result;
use clap::{Args, Subcommand};
use jiff::Timestamp;
use rimz::config::MachineConfig;
use rimz::harness::middleware_data::refresh::{self, Outcome};

use super::render;
use super::usage::UsageError;

#[derive(Debug, Args)]
pub struct MiddlewareArgs {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run due middleware data sources and cache their JSON output.
    Refresh(RefreshArgs),
}

#[derive(Debug, Args)]
struct RefreshArgs {
    /// Data sources to refresh, by `[middleware.data.<name>]` name (default: all declared).
    #[arg(value_name = "NAME")]
    names: Vec<String>,
    /// Run each selected source even when it is not due, waiting for a refresh in progress.
    #[arg(long)]
    force: bool,
}

pub fn run(args: MiddlewareArgs) -> Result<()> {
    match args.command {
        Command::Refresh(args) => run_refresh(&args),
    }
}

fn run_refresh(args: &RefreshArgs) -> Result<()> {
    let config = super::machine_config();
    config.require_readable_core("refresh middleware data")?;
    let declared = &config.middleware.data;
    if let Some(unknown) = args.names.iter().find(|name| !declared.contains_key(*name)) {
        let names = declared.keys().map(String::as_str).collect::<Vec<_>>();
        let names = if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        };
        return Err(UsageError::new(format!(
            "unknown middleware data source `{unknown}`; declared: {names}"
        ))
        .into());
    }
    let mut out = render::out();
    if declared.is_empty() {
        writeln!(
            out,
            "no middleware data sources declared; add [middleware.data.<name>] to {}",
            render::home_relative_path(&MachineConfig::config_path())
        )?;
        return Ok(());
    }
    let mut failed = 0;
    for (name, source) in declared
        .iter()
        .filter(|(name, _)| args.names.is_empty() || args.names.contains(name))
    {
        let outcome =
            refresh::run(name, source, args.force).unwrap_or_else(|error| Outcome::Failed {
                error: error.to_string(),
            });
        let status = match outcome {
            Outcome::Refreshed => "refreshed".to_owned(),
            Outcome::NotDue { age_ms, next_due } => {
                let read = age_ms.map_or_else(
                    || "no successful read".to_owned(),
                    |age_ms| format!("read {} ago", render::age_label(age_ms / 1000)),
                );
                let wait_ms = u64::try_from(next_due.duration_since(Timestamp::now()).as_millis())
                    .unwrap_or(0);
                format!(
                    "not due ({read}, next refresh in {})",
                    render::age_label(wait_ms.div_ceil(1000))
                )
            }
            Outcome::Busy => "skipped, a refresh is in progress".to_owned(),
            Outcome::Failed { error } => {
                failed += 1;
                format!("failed: {error}")
            }
        };
        writeln!(out, "{name}: {status}")?;
    }
    if failed > 0 {
        anyhow::bail!("{failed} middleware data source(s) failed to refresh");
    }
    Ok(())
}
