//! `shell` and `watch`: the jobs of `rimz shell` and `rimz watch`.

use std::path::Path;
use std::time::Duration;

use super::Tools;
use super::room::Room;
use super::start::{Start, TaskKind};
use crate::config::CheckOn;
use crate::harness::block::{On, Shell, Watch};
use crate::harness::schedule::arm::task_label;
use crate::harness::schedule::wait::{self, WaitRequest, WaitRoom, WaitTrigger};
use crate::launcher::context::resolve_caller;
use crate::mcp::{Answer, Failure};
use crate::store::snapshot::SidebarSnapshot;

/// How a shell's outcome reaches the agent that started it.
const SHELL_REPORT: &str = "a message to you when the command exits; keep working or end your turn";
const SHELL_REPORT_ON_FAIL: &str =
    "a message to you if the command fails (silent on success); keep working or end your turn";
const SHELL_REPORT_ON_SUCCESS: &str =
    "a message to you if the command succeeds (silent on failure); keep working or end your turn";
/// How a watch's wake reaches the agent that armed it.
const WATCH_REPORT: &str =
    "a message to you when the condition reads true; keep working or end your turn";

fn shell_report(on: Option<On>) -> &'static str {
    match on {
        None => SHELL_REPORT,
        Some(On::Fail) => SHELL_REPORT_ON_FAIL,
        Some(On::Success) => SHELL_REPORT_ON_SUCCESS,
    }
}

pub(super) fn shell(tools: &Tools, args: &Shell) -> Result<Answer, Failure> {
    let request = WaitRequest {
        label: label(args.label.as_deref())?,
        trigger: WaitTrigger::Shell {
            command: args.command.clone(),
            on: match args.on {
                None => CheckOn::Any,
                Some(On::Fail) => CheckOn::Fail,
                Some(On::Success) => CheckOn::Success,
            },
            input: args.input.clone(),
        },
        check_in: duration("check_in", args.check_in.as_deref())?,
        timeout: duration("timeout", args.timeout.as_deref())?,
    };
    arm(
        tools,
        args.cwd.as_deref(),
        request,
        TaskKind::Shell,
        shell_report(args.on),
    )
}

pub(super) fn watch(tools: &Tools, args: &Watch) -> Result<Answer, Failure> {
    let request = WaitRequest {
        label: label(args.label.as_deref())?,
        trigger: WaitTrigger::Watch {
            when: args.when.clone(),
        },
        check_in: duration("check_in", args.check_in.as_deref())?,
        timeout: duration("timeout", args.timeout.as_deref())?,
    };
    arm(
        tools,
        args.cwd.as_deref(),
        request,
        TaskKind::Watch,
        WATCH_REPORT,
    )
}

fn arm(
    tools: &Tools,
    cwd: Option<&Path>,
    request: WaitRequest,
    kind: TaskKind,
    report: &str,
) -> Result<Answer, Failure> {
    request.validate()?;
    let dir = tools.dir(cwd)?;
    let room = Room::open(&dir)?;
    let caller = resolve_caller(&room.store)?;
    let snapshot = room.resolution_snapshot()?;
    let agent = wait::arming_agent(&snapshot, caller.as_ref(), request.kind())?;
    let armed = wait::arm(&wait_room(&room, &snapshot), agent, request, || {
        room.published_snapshot()
    })?;
    Ok(Answer::data(&Start::running(kind, &armed.name, report)))
}

pub(super) fn wait_room<'a>(room: &'a Room, snapshot: &'a SidebarSnapshot) -> WaitRoom<'a> {
    WaitRoom {
        workspace: &room.workspace,
        store: &room.store,
        snapshot,
        sidebar_fresh: crate::sidebar::fresh_sidebar_present,
    }
}

fn label(raw: Option<&str>) -> Result<Option<String>, Failure> {
    raw.map(|raw| {
        task_label(raw).map_err(|err| Failure::new(format!("invalid label {raw:?}: {err}")))
    })
    .transpose()
}

/// Duration `field` parsed as the command parses `--check-in`.
fn duration(field: &str, raw: Option<&str>) -> Result<Option<Duration>, Failure> {
    raw.map(|raw| {
        crate::utils::time::parse_compact_duration(raw)
            .map_err(|err| Failure::new(format!("invalid {field} `{raw}`: {err}")))
    })
    .transpose()
}
