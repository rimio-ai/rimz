//! A shell row's run: what starts the built-in script of its one command, and the timeout a
//! scheduled run takes when the row and the machine config name none.

use std::path::PathBuf;

use crate::config::MachineConfig;
use crate::disk::paths::StatePaths;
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
pub(crate) struct TaskCommand {
    pub(crate) state: StatePaths,
    pub(crate) checkout: PathBuf,
    pub(crate) command: String,
    pub(crate) timeout: String,
    pub(crate) starter: Starter,
}
