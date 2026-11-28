//! `schedule`: the job of `rimz loop add` for an agent, a team, a workflow, or a command,
//! booked in the caller's room through the write the command makes. The command's check of a
//! fire's launch parses with the binary's root parser, out of reach here, so this refuses each
//! argument the stored launch would misparse, and resolves each target the way that check
//! resolves it.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use super::Tools;
use super::room::Room;
use super::start::{Start, TaskKind};
use crate::agents::LaunchedBy;
use crate::config::effective::{self, ProfileScope};
use crate::config::{CheckOn, LaunchKind, MachineConfig, OverlapPolicy, TaskEntry};
use crate::harness::ancestry::{
    LaunchAncestryError, booking_chain, resolve_calling_agent, resolve_launch_ancestry,
};
use crate::harness::block::{On, Schedule, ScheduleOverlap, ScheduleTrigger, Stay};
use crate::harness::schedule::arm::task_label;
use crate::harness::schedule::attention::when_scope;
use crate::harness::schedule::catalog::TaskCatalog;
use crate::harness::schedule::wait::{WhenPlace, WindowAccount, at_refusal, read_when};
use crate::harness::schedule::{self, TaskShape, shell_task, timer_units};
use crate::harness::spec::Cell;
use crate::launcher::LaunchOverrides;
use crate::launcher::workflow_start;
use crate::mcp::catalog::{Booking, Call, ScheduleTarget, TOOLS, WorkflowArgs};
use crate::mcp::{Answer, Failure};
use crate::store::workflow_run::Starter;

/// What a booker hears of a fire: each one's outcome, as a message.
const REPORT: &str = "a message to you follows each fire; `tasks` lists it and `stop` removes it";
const NO_REPORT: &str = "no report comes from a fire, since this agent's provider cannot report; \
                         `tasks` lists the booking and `stop` removes it";

/// What follows each fire of a booking whose target routes to `kinds`: an agent whose provider
/// cannot report sends no report, as the direct `agent` tool says.
fn report_sentence(kinds: &[String]) -> &'static str {
    let silent = kinds
        .iter()
        .filter_map(|kind| crate::agents::registry::find_definition(kind))
        .any(|adapter| !crate::harness::run::peer_can_report(adapter));
    if silent { NO_REPORT } else { REPORT }
}

/// What a fire launches, as its stored row holds it.
struct Launch {
    kind: LaunchKind,
    target: String,
    args: Vec<String>,
    worktree: Option<String>,
    /// The directory a command's `cwd` names; the caller's checkout when `None`.
    dir: Option<PathBuf>,
    /// A command's time limit and label.
    timeout: Option<String>,
    label: Option<String>,
    /// The agent kinds the target routes to; empty for a team or a workflow.
    kinds: Vec<String>,
    warnings: Vec<String>,
}

/// Book `booking` in the caller's room, owned by the caller.
pub(super) fn book(tools: &Tools, booking: &Booking) -> Result<Answer, Failure> {
    let room = Room::open(&tools.dir(None)?)?;
    let rows = room
        .store
        .runtime_projection(crate::RuntimeScope::Audit)
        .map_err(anyhow::Error::from)?;
    let booker = resolve_calling_agent(&rows.agents).map_err(|_| {
        Failure::new("booking a schedule is only available to an agent RimZ can identify")
            .with_hint("serve this tool to an agent RimZ launched in this room")
    })?;
    let machine = MachineConfig::load_lenient();
    let booked_by = agent_chain(&rows.agents, booker, &machine)?;
    let start = book_as(tools, &room, &machine, booking, booked_by)?;
    Ok(Answer::data(&start))
}

/// Book the `schedule` call `object` of a workflow run working in `checkout` as this tool books
/// it, for the run's `starter`: an agent as that agent's own call would, a loop fire with the
/// booking chain the fire's launches carry, and a hand start with no booker, as `rimz loop add`
/// books. The booking's id, or the sentence that refuses it.
pub(crate) fn book_for_run(
    checkout: &Path,
    starter: &Starter,
    object: Value,
) -> std::result::Result<String, String> {
    let booked = || -> Result<Start, Failure> {
        let tools = Tools {
            start_dir: checkout.to_owned(),
            pinned_room: None,
            follower: None,
        };
        let booking = match TOOLS.iter().find(|tool| tool.name == "schedule") {
            Some(tool) => match tool.call(object) {
                Ok(Call::Schedule(booking)) => booking,
                Ok(_) => return Err(Failure::new("the `schedule` tool parsed another call")),
                Err(error) => return Err(Failure::new(error.to_string())),
            },
            None => return Err(Failure::new("the tool catalog lists no `schedule` tool")),
        };
        let room = Room::open(&tools.dir(None)?)?;
        let machine = MachineConfig::load_lenient();
        let booked_by = match starter {
            Starter::Hand => Vec::new(),
            Starter::Task { booked_by, .. } => booked_by.clone(),
            Starter::Agent { kind, launch, .. } => {
                let rows = room
                    .store
                    .runtime_projection(crate::RuntimeScope::Audit)
                    .map_err(anyhow::Error::from)?;
                let agent =
                    crate::address::launch_row(&rows.agents, kind, launch).ok_or_else(|| {
                        Failure::new("the agent that started this run is not in its room")
                    })?;
                agent_chain(&rows.agents, agent, &machine)?
            }
        };
        book_as(&tools, &room, &machine, &booking, booked_by)
    };
    booked()
        .map(|start| start.id)
        .map_err(|failure| match failure.hint {
            Some(hint) => format!("{}; {hint}", failure.error),
            None => failure.error,
        })
}

/// The booking chain of a booking `booker` makes, refused where a launch `booker` made would be.
fn agent_chain(
    agents: &[crate::agents::AgentState],
    booker: &crate::agents::AgentState,
    machine: &MachineConfig,
) -> Result<Vec<LaunchedBy>, Failure> {
    refuse_chain_limit(booker, machine.agents.max_chain_length)?;
    Ok(booking_chain(agents, booker))
}

/// Book `booking` in `room` under the booking chain `booked_by`.
fn book_as(
    tools: &Tools,
    room: &Room,
    machine: &MachineConfig,
    booking: &Booking,
    booked_by: Vec<LaunchedBy>,
) -> Result<Start, Failure> {
    let args = &booking.schedule;
    crate::harness::name::validate_name(&args.name).map_err(anyhow::Error::from)?;
    let root = room.workspace.project_root.clone();
    let launch = launch(tools, room, machine, booking)?;
    let mut entry = TaskEntry {
        kind: Some(launch.kind),
        target: (launch.kind != LaunchKind::Shell).then(|| launch.target.clone()),
        args: launch.args.clone(),
        worktree: launch.worktree.clone(),
        dir: Some(match &launch.dir {
            Some(dir) => dir.clone(),
            None => room.workspace.worktree_root.clone(),
        }),
        timeout: launch.timeout.clone(),
        label: launch.label.clone(),
        max_strikes: args.max_strikes,
        overlap: args.overlap.map(|overlap| match overlap {
            ScheduleOverlap::Skip => OverlapPolicy::Skip,
            ScheduleOverlap::Coalesce => OverlapPolicy::Coalesce,
            ScheduleOverlap::Queue => OverlapPolicy::Queue,
            ScheduleOverlap::Replace => OverlapPolicy::Replace,
            ScheduleOverlap::Allow => OverlapPolicy::Allow,
        }),
        on: args.on.map(|on| match on {
            On::Fail => CheckOn::Fail,
            On::Success => CheckOn::Success,
        }),
        root: root.clone(),
        repeat: args.repeat,
        booked_by,
        ..TaskEntry::default()
    };
    set_trigger(&mut entry, args, machine)?;
    if let Some(clauses) = &entry.when {
        let scope = when_scope(&entry);
        let place = WhenPlace {
            root: &root,
            scope: Some(&scope),
            sidebar_fresh: crate::sidebar::fresh_sidebar_present,
        };
        let armed = read_when(clauses, "`when`", &place, || {
            window_account(&launch.kinds, &entry)
        })?;
        entry.provider = armed.provider;
    }
    let shape = TaskShape::compile(&args.name, &entry);
    shape
        .trigger()
        .as_ref()
        .map_err(|err| Failure::new(err.to_string()))?;
    shape
        .action()
        .map_err(|err| Failure::new(err.to_string()))?;
    let _held = TaskCatalog::lock_edits()?;
    let catalog = TaskCatalog::load(Some(&root))?;
    refuse_held_name(&catalog, &args.name, &entry.booked_by)?;
    catalog.replace_machine(&args.name, &entry)?;
    let mut warnings = launch.warnings;
    warnings.extend(idle_warning(booking));
    warnings.extend(timer_warning());
    Ok(Start {
        warnings,
        ..Start::running(
            TaskKind::Schedule,
            &args.name,
            report_sentence(&launch.kinds),
        )
    })
}

/// A fire resolves no caller, so a booking is refused where a direct launch from the booker
/// would be: past the chain limit, or from a child.
fn refuse_chain_limit(booker: &crate::agents::AgentState, max: u8) -> Result<(), Failure> {
    match resolve_launch_ancestry(Some(booker), false, max) {
        Ok(_) => Ok(()),
        Err(LaunchAncestryError::ChainExceeded { current, max }) => Err(Failure::new(format!(
            "booking refused: this agent is {current} launches deep in an agent chain, and a \
             fire's launch would exceed this workspace's maximum chain length of {max}; do not \
             retry this booking"
        ))),
        Err(_) => Err(Failure::new(
            "booking refused: a subagent cannot book a launch; do the work yourself and report \
             the result to your caller",
        )),
    }
}

/// A name is replaced only by the agent that booked it, matched by launch id, which a molt to
/// another provider keeps: a row with no booker, a project row, and a row loading skipped are
/// all someone else's.
fn refuse_held_name(
    catalog: &TaskCatalog,
    name: &str,
    booked_by: &[LaunchedBy],
) -> Result<(), Failure> {
    let mine = catalog.visible().get(name).is_none_or(|task| {
        let launch = |chain: &[LaunchedBy]| chain.first().map(|link| link.agent_id.clone());
        launch(&task.entry().booked_by) == launch(booked_by)
    });
    if mine && !catalog.skipped_machine_row(name) {
        return Ok(());
    }
    Err(Failure::new(format!(
        "a schedule named `{name}` exists that you did not book; choose another name"
    )))
}

fn launch(
    tools: &Tools,
    room: &Room,
    machine: &MachineConfig,
    booking: &Booking,
) -> Result<Launch, Failure> {
    let args = &booking.schedule;
    let root = &room.workspace.project_root;
    if let Some(worktree) = &args.worktree {
        crate::worktree::parse_requested_name(worktree).map_err(anyhow::Error::from)?;
    }
    // A fire meeting the closed worktree an earlier fire's agent or team left launches fresh
    // there; without `--fresh` an unattended launch refuses it. Emit it once even if the caller
    // also set `arguments.fresh`.
    let fresh = args.worktree.as_ref().map(|_| "--fresh".to_owned());
    match &booking.target {
        ScheduleTarget::Agent(agent) => {
            let profile = agent.profile.trim();
            let effective = effective::load(machine, root).map_err(anyhow::Error::from)?;
            if effective.teams.0.contains_key(profile) {
                return Err(Failure::new(format!(
                    "`arguments.profile` `{profile}` is a team; book it with `tool` `team`"
                )));
            }
            let agent_override =
                crate::harness::plan::normalized_preset_value(agent.agent.as_deref());
            let lane = crate::harness::lanes::directory_channel(root, root);
            let snapshot = lane
                .as_ref()
                .map(|_| room.store.snapshot_cached())
                .transpose()
                .map_err(anyhow::Error::from)?;
            let overrides = LaunchOverrides {
                agent: agent_override.clone(),
                ..LaunchOverrides::default()
            };
            let finalized = crate::launcher::resolve::resolve_finalized_layout(
                snapshot.as_ref(),
                machine,
                &effective,
                ProfileScope::Agents,
                Some(profile),
                Some(&agent.prompt),
                &overrides,
                None,
                None,
                lane.as_ref(),
                false,
                None,
            )?;
            let cells: Vec<&Cell> = finalized
                .resolved
                .layout
                .columns
                .iter()
                .flat_map(|column| &column.rows)
                .collect();
            match cells.as_slice() {
                [Cell::Agent(_)] => {}
                [_] => {
                    return Err(Failure::new(format!(
                        "`arguments.profile` `{profile}` names a command, not an agent; name an \
                         agent profile"
                    )));
                }
                _ => {
                    return Err(Failure::new(format!(
                        "`arguments.profile` `{profile}` names more than one cell; name one agent \
                         profile"
                    )));
                }
            }
            if agent.stay == Stay::TurnEnd
                && let Some(team) = &finalized.resolved.team_name
            {
                return Err(Failure::new(format!(
                    "`arguments.profile` `{profile}` is a seat of team `{team}`; with `stay: false` \
                     a fire runs one agent outside any team, so book it with `stay: true` or book \
                     the team with `tool` `team`"
                )));
            }
            if let Some(name) = agent.name.as_deref() {
                crate::harness::plan::validate_agent_name(name)
                    .map_err(|err| Failure::new(format!("`arguments.name`: {err}")))?;
            }
            let cwd = agent
                .cwd
                .as_deref()
                .map(|cwd| {
                    host_dir(tools, room, cwd)?
                        .to_str()
                        .map(str::to_owned)
                        .ok_or_else(|| Failure::new("`arguments.cwd` is not valid UTF-8"))
                })
                .transpose()?;
            let kinds = crate::launcher::resolve::routable_kinds(
                snapshot.as_ref(),
                machine,
                &effective,
                ProfileScope::Agents,
                Some(profile),
                Some(&agent.prompt),
                &overrides,
                None,
                None,
                lane.as_ref(),
                agent.name.is_some(),
            )?;
            let mut tail = Vec::new();
            tail.extend(fresh);
            if let Some(description) = &agent.description {
                tail.push(format!("--description={description}"));
            }
            if let Some(name) = &agent.name {
                tail.push(format!("--name={name}"));
            }
            if let Some(agent_override) = &agent_override {
                tail.push(format!("--agent={agent_override}"));
            }
            if let Some(cwd) = &cwd {
                tail.push(format!("--cwd={cwd}"));
            }
            match agent.stay {
                Stay::UntilStopped => {}
                Stay::TurnEnd => tail.push("--stay=false".to_owned()),
                Stay::Rest(rest) => tail.push(format!(
                    "--stay={}",
                    crate::utils::time::format_duration_compact(rest)
                )),
            }
            if let Some(schema) = &agent.schema {
                tail.push(format!(
                    "--schema={}",
                    serde_json::Value::Object(schema.clone())
                ));
            }
            if let Some(timeout) = &agent.timeout {
                tail.push(format!("--timeout={timeout}"));
            }
            tail.push(agent.prompt.clone());
            Ok(Launch {
                kind: LaunchKind::Agent,
                target: profile.to_owned(),
                args: tail,
                worktree: args.worktree.clone(),
                dir: None,
                timeout: None,
                label: None,
                kinds,
                warnings: Vec::new(),
            })
        }
        ScheduleTarget::Team(team) => {
            let team_name = team.team.trim();
            // A team's fire loads the machine config strictly, where this tool reads it
            // leniently.
            let strict = MachineConfig::load().map_err(|err| {
                Failure::new(format!(
                    "the machine config does not load, so a team's fire cannot launch: {err:#}"
                ))
            })?;
            let effective = effective::load(&strict, root).map_err(anyhow::Error::from)?;
            effective.block_set_failure().map_err(anyhow::Error::from)?;
            if !effective.teams.0.contains_key(team_name) {
                if let Some(detail) = effective.definition_failure_for(team_name) {
                    return Err(Failure::new(detail));
                }
                return Err(Failure::new(format!("unknown team `{team_name}`")));
            }
            let mut tail = Vec::new();
            tail.extend(fresh);
            if let Some(description) = &team.description {
                tail.push(format!("--description={description}"));
            }
            if let Some(timeout) = &team.timeout {
                tail.push(format!("--timeout={timeout}"));
            }
            tail.push(team.prompt.clone());
            Ok(Launch {
                kind: LaunchKind::Team,
                target: team_name.to_owned(),
                args: tail,
                worktree: args.worktree.clone(),
                dir: None,
                timeout: None,
                label: None,
                kinds: Vec::new(),
                warnings: Vec::new(),
            })
        }
        ScheduleTarget::Workflow(run) => workflow_launch(args.worktree.as_deref(), run),
        ScheduleTarget::Shell(shell) => Ok(Launch {
            kind: LaunchKind::Shell,
            target: String::new(),
            args: vec!["sh".to_owned(), "-c".to_owned(), shell.command.clone()],
            worktree: args.worktree.clone(),
            dir: shell
                .cwd
                .as_deref()
                .map(|cwd| host_dir(tools, room, cwd))
                .transpose()?,
            timeout: Some(shell.timeout.as_deref().map_or_else(
                || shell_task::default_timeout(machine),
                |timeout| timeout.trim().to_owned(),
            )),
            label: shell
                .label
                .as_deref()
                .map(|raw| {
                    task_label(raw).map_err(|err| Failure::new(format!("`arguments.label`: {err}")))
                })
                .transpose()?,
            kinds: Vec::new(),
            warnings: Vec::new(),
        }),
    }
}

/// The host directory `cwd` names from the caller's, where a fire, which runs outside the
/// caller's sandbox, finds it.
fn host_dir(tools: &Tools, room: &Room, cwd: &Path) -> Result<PathBuf, Failure> {
    let resolved = tools.dir(Some(cwd))?;
    Ok(
        crate::launcher::checkout::resolve_launch_cwd(Some(&resolved), room.store.paths())?
            .unwrap_or(resolved),
    )
}
fn workflow_launch(worktree: Option<&str>, run: &WorkflowArgs) -> Result<Launch, Failure> {
    let name = run.value.as_str();
    workflow_start::resolve_target(Path::new(name))?;
    if let Some(timeout) = &run.timeout {
        crate::harness::duration::duration(timeout)
            .map_err(|err| Failure::new(format!("invalid arguments.timeout `{timeout}`: {err}")))?;
    }
    if let Some(give_up) = &run.give_up {
        crate::harness::duration::parse_when(give_up)
            .map_err(|err| Failure::new(format!("invalid arguments.give_up `{give_up}`: {err}")))?;
    }
    let mut tail = Vec::new();
    if let Some(args) = &run.args {
        tail.push(format!("--args={args}"));
    }
    for (flag, value) in [("--timeout", &run.timeout), ("--give-up", &run.give_up)] {
        if let Some(value) = value {
            tail.push(format!("{flag}={value}"));
        }
    }
    if let Some(cap) = run.max_launches {
        tail.push(format!("--max-launches={cap}"));
    }
    if run.skip_capacity {
        tail.push("--skip-capacity".to_owned());
    }
    let worktree = worktree.map(str::to_owned);
    Ok(Launch {
        kind: LaunchKind::Workflow,
        target: name.to_owned(),
        args: tail,
        worktree,
        dir: None,
        timeout: None,
        label: None,
        kinds: Vec::new(),
        warnings: Vec::new(),
    })
}

fn set_trigger(
    entry: &mut TaskEntry,
    args: &Schedule,
    machine: &MachineConfig,
) -> Result<(), Failure> {
    let now = Timestamp::now().to_zoned_datetime(machine.time_zone());
    match args.trigger {
        ScheduleTrigger::At => {
            let fire_at = schedule::resolve_once_at(&args.name, &args.value, &now)
                .map_err(|err| at_refusal(err, "`at`"))?;
            entry.fire_at = Some(fire_at);
        }
        ScheduleTrigger::Cron => entry.cron = Some(args.value.clone()),
        ScheduleTrigger::When => {
            entry.when = Some(vec![args.value.clone()]);
            entry.hold.clone_from(&args.hold);
        }
    }
    Ok(())
}

/// The account a booking's window terms read: the room's, on the one kind an agent target
/// runs on.
fn window_account(kinds: &[String], entry: &TaskEntry) -> anyhow::Result<WindowAccount> {
    let [kind] = kinds else {
        anyhow::bail!("`when` reads a usage window, which needs an `agent` target on one provider");
    };
    let root = entry.resolved_root();
    let runtime = crate::RuntimePaths::for_project_root(&root)?;
    let login = crate::harness::task_login::task_login(
        &crate::store::writer::LaunchLogin::RoomDefault,
        kind,
        &runtime,
    )?
    .map(|login| login.key());
    Ok(WindowAccount {
        kind: Some(kind.clone()),
        login,
        root,
        runtime,
    })
}

/// Without the loop timer, only an open room's sidebar fires a booking.
fn timer_warning() -> Option<String> {
    (!timer_units::installed()).then(|| {
        "warning: no loop timer is installed, so this booking fires only while a room is open; \
         run `rimz loop timer install` to fire it without one"
            .to_owned()
    })
}

/// The note `rimz loop add` owes a repeating agent or team booking with no overlap policy; a
/// `stay: false` agent closes itself, so it owes none.
fn idle_warning(booking: &Booking) -> Option<String> {
    if !booking.schedule.repeats() || booking.schedule.overlap.is_some() {
        return None;
    }
    let choices = match &booking.target {
        ScheduleTarget::Team(_) => "`replace`",
        ScheduleTarget::Agent(agent) if agent.stay == Stay::TurnEnd => return None,
        ScheduleTarget::Agent(_) => "`replace` or `allow`",
        ScheduleTarget::Workflow(_) | ScheduleTarget::Shell(_) => return None,
    };
    Some(format!(
        "note: an agent left idle holds later fires; say in `arguments.prompt` when it ends its \
         session, or set `overlap` to {choices}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_booking_says_no_report_comes_from_an_agent_whose_provider_cannot_report() {
        assert_eq!(report_sentence(&[]), REPORT);
        for definition in crate::agents::registry::all_definitions() {
            let reports = crate::harness::run::peer_can_report(definition);
            assert_eq!(
                report_sentence(&[definition.spec().kind.to_owned()]),
                if reports { REPORT } else { NO_REPORT },
                "{}",
                definition.spec().kind
            );
        }
        assert!(NO_REPORT.starts_with("no report comes") && NO_REPORT.contains("cannot report"));
    }
}
