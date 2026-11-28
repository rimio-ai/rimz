//! A shell row's run: what starts the built-in script of its one command, and the timeout a
//! scheduled run takes when the row and the machine config name none.

use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Context, Result};

use crate::config::MachineConfig;
use crate::disk::paths::StatePaths;
use crate::ids::WorkflowRunId;
use crate::store::workflow_run::Starter;

pub const SCHEDULED_RUN_DEFAULT_TIMEOUT_LABEL: &str = "2h";

/// The time limit a command task stores when it is given none: `loop.default-timeout`, else
/// [`SCHEDULED_RUN_DEFAULT_TIMEOUT_LABEL`].
pub fn default_timeout(machine: &MachineConfig) -> String {
    machine
        .r#loop
        .default_timeout
        .clone()
        .unwrap_or_else(|| SCHEDULED_RUN_DEFAULT_TIMEOUT_LABEL.to_owned())
}

/// What starts the run of one fire of a shell task: the room, the checkout its command runs in,
/// the command line that execs the row's argv, the task's timeout, and the fire as the run's
/// starter.
pub struct TaskCommand {
    pub state: StatePaths,
    pub checkout: PathBuf,
    pub command: String,
    pub timeout: String,
    pub starter: Starter,
}

/// The launcher's start of a [`TaskCommand`]'s run. The launcher sits in a later atlas layer
/// than `harness`, so the binary registers it at dispatch, in every process, as it does the
/// strike-out notice.
static START: OnceLock<fn(&TaskCommand) -> Result<WorkflowRunId>> = OnceLock::new();

/// Register the start of a shell fire's run; later registrations are ignored.
pub fn on_task_command(start: fn(&TaskCommand) -> Result<WorkflowRunId>) {
    let _ = START.set(start);
}

/// Start the run of `command` through the registered start.
pub(super) fn start(command: &TaskCommand) -> Result<WorkflowRunId> {
    let start = START
        .get()
        .copied()
        .or_else(unit_test_start)
        .context("this process registered no start for a shell task's run")?;
    start(command)
}

/// Unit tests run in no binary that registers the start, so they take the launcher's directly.
#[cfg(test)]
fn unit_test_start() -> Option<fn(&TaskCommand) -> Result<WorkflowRunId>> {
    Some(crate::launcher::workflow_start::start_task_command)
}

#[cfg(not(test))]
fn unit_test_start() -> Option<fn(&TaskCommand) -> Result<WorkflowRunId>> {
    None
}
