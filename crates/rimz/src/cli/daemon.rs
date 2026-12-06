//! Hidden background-view helpers: dashboard stats supervisor and foreground
//! daemon host wrapper.

use anyhow::{Context, Result};
use clap::{Args, Subcommand};

use super::GlobalFlags;

#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    command: DaemonSubcmd,
}

#[derive(Debug, Subcommand)]
enum DaemonSubcmd {
    /// Supervise the dashboard stats pane. Humans do not run this.
    #[command(hide = true)]
    Content(ContentArgs),
    /// Supervise one rimzd host. Humans do not run this.
    #[command(hide = true)]
    Host(HostArgs),
}

#[derive(Debug, Args)]
struct ContentArgs {
    #[arg(long)]
    workspace_id: rimz::ids::WorkspaceId,
}

#[derive(Debug, Args)]
struct HostArgs {
    #[arg(long)]
    workspace_id: rimz::ids::WorkspaceId,
    #[arg(last = true, required = true)]
    command: Vec<std::ffi::OsString>,
}

pub fn run(args: DaemonArgs, _globals: &GlobalFlags) -> Result<()> {
    match args.command {
        DaemonSubcmd::Content(args) => run_content(args),
        DaemonSubcmd::Host(args) => {
            let status = rimz::daemon_content::run_host(&args.workspace_id, &args.command)
                .context("running daemon host wrapper")?;
            std::process::exit(status.code().unwrap_or(1));
        }
    }
}

fn run_content(args: ContentArgs) -> Result<()> {
    let status = rimz::daemon_content::run_supervisor(&args.workspace_id)
        .context("running daemon content supervisor")?;
    std::process::exit(status.code().unwrap_or(1));
}
