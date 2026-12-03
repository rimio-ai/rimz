//! `stop`: end one thing the caller started, or withdraw the caller's own raised ask, by its id,
//! through the library function the command of the same job calls: the tree stop of
//! `rimz agents stop`, `rimz subagents stop`, and `rimz teams stop`, the cancel of
//! `rimz shell cancel`, `rimz watch cancel` and `rimz workflow cancel`, a schedule's removal that
//! lets each run it started finish, and `rimz asks withdraw` for the caller's own ask.

use std::str::FromStr;

use serde::Serialize;

use super::Tools;
use super::owned::{self, GONE, Named, Owners};
use super::room::Room;
use super::start::TaskKind;
use crate::harness::schedule::arm::TaskName;
use crate::harness::schedule::catalog::TaskCatalog;
use crate::harness::schedule::launches::Launch;
use crate::harness::schedule::wait::{self, CancelTarget, WaitKind};
use crate::launcher::context::{
    current_channel, resolve_caller, resolve_live_caller, resolve_me, sender_for,
};
use crate::launcher::stop::{TreeStop, stop_resolved, stop_subagents};
use crate::mcp::catalog::StopArgs;
use crate::mcp::{Answer, Failure};

/// What `stop` answers: `stopped`, or `ended` for a thing that had ended before the call, with
/// what a stopped schedule had started that runs on.
#[derive(Serialize)]
struct Stopped {
    id: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    still_running: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
}

impl Stopped {
    fn new(id: String, status: &'static str) -> Self {
        Self {
            id,
            status,
            still_running: None,
            hint: None,
        }
    }
}

pub(super) fn stop(tools: &Tools, args: &StopArgs) -> Result<Answer, Failure> {
    let (kind, name) = TaskKind::parse(&args.id)?;
    let id = args.id.clone();
    let room = Room::open(&tools.start_dir)?;
    let snapshot = room.alive_snapshot()?;
    // Asks are keyed on the registered session id, so withdrawing one requires a registered
    // session rather than a provisional launch row.
    let caller = if kind == TaskKind::Ask {
        resolve_me(&room.store, &snapshot)?
    } else {
        resolve_live_caller(&room.store, &snapshot)?
    };
    let audit = room.store.audit_rows().map_err(anyhow::Error::from)?;
    let owners = Owners::new(caller, &snapshot.agents, &audit, room.store.paths());
    let root = room.workspace.project_root.clone();
    let named = owned::resolve(&owners, kind, name, || TaskCatalog::load(Some(&root)))?;
    let mut notices = Vec::new();
    let stopped = match named {
        Named::Gone => Stopped {
            hint: Some(GONE),
            ..Stopped::new(id, "ended")
        },
        Named::Agent { live: None, .. } => Stopped::new(id, "ended"),
        Named::Agent {
            live: Some(agent), ..
        } => {
            let stop = if kind == TaskKind::Subagent {
                let stops = stop_subagents(room.stop_room(), &snapshot, vec![agent], &mut notices)?;
                if let Some((_, err)) = stops.unsettled.into_iter().next() {
                    return Err(Failure::new(format!(
                        "{id} was not stopped: its report could not be settled: {err:#}"
                    )));
                }
                stops.stops.into_iter().map(|(_, stop)| stop).next()
            } else {
                stop_resolved(room.stop_room(), &snapshot, &[agent], &mut notices)?
                    .into_iter()
                    .next()
            };
            failed(&id, stop.iter(), &notices)?;
            Stopped::new(id, "stopped")
        }
        Named::Team(cohort) => {
            let stops = stop_resolved(room.stop_room(), &snapshot, &cohort.members, &mut notices)?;
            failed(&id, stops.iter(), &notices)?;
            Stopped::new(id, "stopped")
        }
        Named::Workflow { id: run, record } => {
            if record.ended.is_some() {
                Stopped::new(id, "ended")
            } else {
                crate::launcher::workflow_start::cancel(room.store.paths(), &run)?;
                Stopped::new(id, "stopped")
            }
        }
        Named::Schedule { booked_by } => {
            let catalog = TaskCatalog::load(Some(&root))?;
            let (removed, alive) = catalog.remove_keeping_runs(name, &booked_by, audit.iter())?;
            if removed.changed() {
                Stopped {
                    still_running: Some(
                        alive
                            .iter()
                            .filter_map(|alive| launch_id(&owners, &alive.launch))
                            .collect(),
                    ),
                    ..Stopped::new(id, "stopped")
                }
            } else {
                Stopped::new(id, "ended")
            }
        }
        Named::Wait { target: None } => Stopped::new(id, "ended"),
        Named::Wait {
            target: Some(target),
        } => {
            let task = TaskName::from_str(name).map_err(|err| {
                Failure::new(format!("invalid {} name `{name}`: {err}", kind.as_str()))
            })?;
            let wait_kind = if kind == TaskKind::Shell {
                WaitKind::Shell
            } else {
                WaitKind::Watch
            };
            let canceled = wait::cancel(
                &super::wait::wait_room(&room, &snapshot),
                target,
                wait_kind,
                CancelTarget::Name(task),
            );
            match canceled {
                Ok(_) => Stopped::new(id, "stopped"),
                // A wait that fired since the call read it has ended.
                Err(_) if !TaskCatalog::load(Some(&root))?.visible().contains_key(name) => {
                    Stopped::new(id, "ended")
                }
                Err(err) => return Err(err.into()),
            }
        }
        Named::Ask(None) => Stopped::new(id, "ended"),
        Named::Ask(Some(ask_id)) => {
            let resolved_caller = resolve_caller(&room.store)?;
            let channel = current_channel(&room.workspace, Some(&room.store));
            let actor = resolved_caller
                .as_ref()
                .map(|_| sender_for(resolved_caller.as_ref(), channel.as_deref(), false).render());
            let withdrawn = crate::store::raised::withdraw_audited(
                &room.store,
                &room.workspace.session_name,
                &caller.kind,
                &caller.agent_id,
                Some(&ask_id),
                actor.as_deref(),
            )
            .map_err(anyhow::Error::from)?;
            Stopped::new(
                id,
                if withdrawn.is_some() {
                    "stopped"
                } else {
                    "ended"
                },
            )
        }
    };
    for notice in notices {
        tracing::info!(%notice, "stop");
    }
    Ok(Answer::data(&stopped))
}

/// A failure naming each member a tree stop could not stop, with the backend's notices.
fn failed<'a>(
    id: &str,
    stops: impl Iterator<Item = &'a TreeStop>,
    notices: &[String],
) -> Result<(), Failure> {
    let errors: Vec<String> = stops.filter_map(TreeStop::error).collect();
    if errors.is_empty() {
        return Ok(());
    }
    let failure = Failure::new(format!(
        "{id} was not wholly stopped: {}",
        errors.join("; ")
    ));
    Err(match notices {
        [] => failure.with_hint("`tasks` shows what still runs; stop it again"),
        notices => failure.with_hint(notices.join("; ")),
    })
}

/// The id a schedule's still-running launch answers by, when it has one.
fn launch_id(owners: &Owners<'_>, launch: &Launch) -> Option<String> {
    match launch {
        Launch::Workflow(record) => Some(TaskKind::Workflow.id(record.id.as_str())),
        Launch::Supervised(run) => run.agent_name.as_deref().map(|name| {
            let kind = if run.subagent {
                TaskKind::Subagent
            } else {
                TaskKind::Agent
            };
            kind.id(name)
        }),
        Launch::Agent(row) => {
            let kind = if row.is_launched_child() {
                TaskKind::Subagent
            } else {
                TaskKind::Agent
            };
            Some(kind.id(&owned::agent_name(owners.rows(), row)))
        }
        Launch::Child { .. } => None,
    }
}
