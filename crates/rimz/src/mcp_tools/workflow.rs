//! `workflow`: the job of `rimz workflow run` up to the created run, through the one start the
//! command goes through. The answer comes once the run exists; its passes run detached.

use std::path::Path;

use super::Tools;
use super::notices::{CollectedNotices, with_warnings};
use super::room::Room;
use super::start::{Start, TaskKind};
use crate::launcher::context::resolve_caller;
use crate::launcher::workflow_start::{self, StartBy, StartRequest};
use crate::mcp::catalog::WorkflowArgs;
use crate::mcp::{Answer, Failure};
use crate::worktree::WorktreeErr;

/// How a run's result reaches the agent that started it.
const REPORT: &str = "a WORKFLOW_REPORT message to you at your next turn boundary after the run \
                      ends; keep working or end your turn";
const DETACHED_REPORT: &str = "no message when the run ends; `join` waits on it";

/// Start the installed workflow `args` names in the caller's room, owned by the caller.
pub(super) fn start(tools: &Tools, args: &WorkflowArgs) -> Result<Answer, Failure> {
    let checkout = args
        .cwd
        .as_deref()
        .map(|cwd| tools.checkout_dir(cwd, "cwd"))
        .transpose()?;
    let room = Room::open(&tools.dir(None)?)?;
    if resolve_caller(&room.store)?.is_none() {
        return Err(Failure::new(
            "starting a workflow is only available to an agent RimZ can identify",
        )
        .with_hint("serve this tool to an agent RimZ launched in this room"));
    }
    let machine = crate::config::MachineConfig::load_lenient();
    let mut notices = CollectedNotices::default();
    let started = workflow_start::start(
        StartRequest {
            target: Path::new(&args.name),
            args: args.args.clone(),
            worktree: args.worktree.as_deref(),
            worktree_arg: "`worktree`",
            checkout: checkout.as_deref(),
            timeout: args.timeout.clone(),
            max_launches: args.max_launches,
            give_up: None,
            skip_capacity: false,
            by: StartBy::Agent {
                detach: args.detach,
            },
            inline: false,
            workspace: &room.workspace,
            store: &room.store,
            machine: &machine,
        },
        &mut notices,
    );
    let warnings = notices.into_lines();
    let failure = match started {
        Ok(Some(id)) => {
            let report = if args.detach { DETACHED_REPORT } else { REPORT };
            return Ok(Answer::data(&Start {
                warnings,
                ..Start::running(TaskKind::Workflow, id.as_str(), report)
            }));
        }
        Ok(None) => Failure::new("the worktree was declined; nothing started"),
        Err(err)
            if matches!(
                err.downcast_ref::<WorktreeErr>(),
                Some(WorktreeErr::LaunchWorktreeRequiresRepo)
            ) =>
        {
            Failure::new("`worktree` requires a git repository-backed room")
        }
        Err(err) => Failure::from(err),
    };
    Err(with_warnings(failure, warnings))
}
