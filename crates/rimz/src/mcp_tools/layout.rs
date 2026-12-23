//! `agent` and `team`: the jobs of `rimz agents <profile> --bg --new-tab` and
//! `rimz teams launch`, through the one layout launch the commands go through. The room's
//! project root and an absolute `cwd` reach the launch as values, since the server's process
//! directory can lie outside the room.

use std::path::PathBuf;
use std::sync::Arc;

use super::Tools;
use super::notices::{CollectedNotices, with_warnings};
use super::room::Room;
use super::start::{Start, TaskKind};
use crate::config::MachineConfig;
use crate::config::effective::LaunchAgents;
use crate::harness::block::{Agent, Stay, Team};
use crate::harness::call::CallSpec;
use crate::harness::plan::ResolveLaunchError;
use crate::harness::run::SupervisedRunRequest;
use crate::harness::seat::{LaunchKnobs, SeatChoices, SeatRequest};
use crate::harness::spec::{LayoutErr, SpecCandidate, SpecKind, UnknownSpec};
use crate::launcher::context::resolve_caller;
use crate::launcher::{
    BackgroundLaunchOutcome, CohortRequest, LaunchOutcome, LayoutAsk, LayoutEntry, LayoutLaunch,
    LayoutRoom, OpenedLayout, RunCompletion, SupervisedContext,
};
use crate::mcp::{Answer, Failure};
use crate::store::run::ReportTo;

/// What the two tools launch, as values the command would have parsed from its flags.
struct Launch {
    seat: SeatRequest,
    prompt: String,
    description: Option<String>,
    name: Option<String>,
    worktree: Option<String>,
    cwd: Option<PathBuf>,
    existing: bool,
    teams_scene: bool,
    report: Option<bool>,
    report_to: ReportTo,
    call: CallSpec,
}

fn agent_seat_request(spec: &str, args: &Agent) -> Result<SeatRequest, Failure> {
    let harness = crate::agents::resolve_optional_harness(args.harness.as_deref())
        .map_err(|err| Failure::new(err.to_string()))?;
    SeatRequest::from_choices(SeatChoices {
        profile: Some(spec.to_owned()),
        harness,
        model: args.model.clone(),
        effort: args.effort.clone(),
        ..Default::default()
    })
    .map_err(|err| Failure::from(anyhow::Error::from(err)))
}

fn build_agent_worker_request(
    spec: &str,
    args: &Agent,
    cwd: Option<PathBuf>,
    call: CallSpec,
    report_to: ReportTo,
) -> Result<SupervisedRunRequest, Failure> {
    let seat = agent_seat_request(spec, args)?;
    let mut request = SupervisedRunRequest::new(
        seat,
        args.prompt.clone(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    request.background = true;
    request.self_cleanup_on_completion = true;
    request.force_new_tab = true;
    request.report = args.report;
    request.report_to = report_to;
    request.cwd = cwd;
    request.worktree.clone_from(&args.worktree);
    request.existing = args.existing;
    request.name.clone_from(&args.name);
    request.description.clone_from(&args.description);
    request.call = Some(call);
    Ok(request)
}

fn build_agent_launch(
    spec: &str,
    args: &Agent,
    cwd: Option<PathBuf>,
    call: CallSpec,
    report_to: ReportTo,
) -> Result<Launch, Failure> {
    let seat = agent_seat_request(spec, args)?;
    Ok(Launch {
        seat,
        prompt: args.prompt.clone(),
        description: args.description.clone(),
        name: args.name.clone(),
        worktree: args.worktree.clone(),
        cwd,
        existing: args.existing,
        teams_scene: false,
        report: args.report,
        report_to,
        call,
    })
}

fn build_team_launch(team: &str, args: &Team, report_to: ReportTo) -> Result<Launch, Failure> {
    Ok(Launch {
        seat: SeatRequest::for_profile(team),
        prompt: args.prompt.clone(),
        description: args.description.clone(),
        name: None,
        worktree: Some(args.worktree.clone()),
        cwd: None,
        existing: args.existing,
        teams_scene: true,
        report: args.report,
        report_to,
        call: CallSpec {
            stay: Stay::UntilStopped,
            schema: None,
            timeout: timeout(args.timeout.as_deref())?,
        },
    })
}

/// Launch one agent in a new background tab, started by the caller: a persistent peer, or with
/// `stay: false` a run that closes itself once a turn ends with nothing owed.
pub(super) fn launch_agent(tools: &Tools, args: &Agent) -> Result<Answer, Failure> {
    let cwd = args
        .cwd
        .as_deref()
        .map(|cwd| tools.dir(Some(cwd)))
        .transpose()?;
    let (room, machine, effective) = caller_room(tools, "an agent")?;
    let spec = args.profile.trim();
    let qualified = crate::config::qualify_profile_spec(
        crate::config::ProfileReferrer::Repo,
        crate::config::effective::ProfileScope::Agents,
        spec,
        &effective,
        &machine.agents.commands,
    );
    effective
        .block_untrusted_reference(
            crate::config::effective::ProfileScope::Agents,
            Some(qualified.as_ref()),
            &machine.agents.commands,
        )
        .map_err(anyhow::Error::from)?;
    if effective.teams.0.contains_key(qualified.as_ref()) {
        return Err(Failure::new(format!(
            "`{spec}` is a team; launch it with `team`"
        )));
    }
    if let Some(name) = args.name.as_deref() {
        crate::harness::plan::validate_agent_name(name)?;
    }
    let call = CallSpec {
        stay: args.stay,
        schema: args.schema.clone(),
        timeout: timeout(args.timeout.as_deref())?,
    };
    let timed = call.timeout.is_some();
    let report_to = ReportTo::resolve(args.report, false, args.stay == Stay::TurnEnd);
    if args.stay == Stay::TurnEnd {
        let request = build_agent_worker_request(spec, args, cwd, call, report_to)?;
        return launch_worker(&room, machine, &request);
    }
    let launch = build_agent_launch(spec, args, cwd, call, report_to)?;
    let (opened, warnings) = open(&room, machine, launch)?;
    let seat = opened
        .identities
        .get(opened.leader_index.unwrap_or(0))
        .ok_or_else(|| Failure::new("the launch opened no agent"))?;
    let report = match &opened.team {
        Some((team, _)) => seat_report(
            &team_id(team, &opened)?,
            report_to,
            opened.peer.as_ref(),
            seat.launch_id(),
        ),
        None => report(TaskKind::Agent, report_to, opened.peer.is_some(), timed).to_owned(),
    };
    Ok(Answer::data(&Start {
        warnings,
        ..Start::running(TaskKind::Agent, &seat.name, report)
    }))
}

/// Launch a configured team's cohort in its worktree, started by the caller.
pub(super) fn launch_team(tools: &Tools, args: &Team) -> Result<Answer, Failure> {
    let (room, machine, effective) = caller_room(tools, "a team")?;
    let team = args.team.trim();
    require_team(&effective, &machine.agents.commands, team)?;
    let report_to = ReportTo::resolve(args.report, false, false);
    let launch = build_team_launch(team, args, report_to)?;
    let (opened, mut warnings) = open(&room, machine, launch)?;
    let id = team_id(team, &opened)?;
    let report_text = if let Some(fill) = opened.fill.as_ref() {
        let own_peer_run = opened.peer.as_ref().is_some_and(|run| {
            run.team.as_ref().is_some_and(|team_run| {
                opened
                    .identities
                    .iter()
                    .any(|seat| seat.launch_id() == &team_run.launch_id)
            })
        });
        let warning = if fill.live_prompt.is_some() {
            format!(
                "{id} was already running: started {} fresh and sent your brief to its live leader; stopping this id closes every seat",
                fill.started_label
            )
        } else {
            format!(
                "{id} was already running: started {} fresh with your brief; stopping this id closes every seat",
                fill.started_label
            )
        };
        warnings.push(warning);
        if own_peer_run {
            report(TaskKind::Team, report_to, true, false)
        } else {
            "no report comes: this launch joined a team that was already running and keeps its own report; `join` on the id is the way to the answer"
        }
    } else {
        report(TaskKind::Team, report_to, opened.peer.is_some(), false)
    };
    Ok(Answer::data(&Start {
        warnings,
        ..Start::running(TaskKind::Team, &id, report_text)
    }))
}

/// A `stay: false` agent: the background run `rimz agents <profile> --stay false` starts, which
/// reports to the caller by default and closes once a turn ends with nothing owed.
fn launch_worker(
    room: &Room,
    machine: Arc<MachineConfig>,
    request: &SupervisedRunRequest,
) -> Result<Answer, Failure> {
    let context = SupervisedContext {
        root: Some(room.workspace.project_root.clone()),
        worktree_existing_command: None,
        machine,
        mux: None,
        recovery: crate::room::AttendedRecovery::RequireExplicitReset,
        completion: RunCompletion::Detached,
    };
    let mut notices = CollectedNotices::default();
    let outcome = crate::launcher::launch_background(request, context, None, &mut notices);
    let warnings = notices.into_lines();
    let failure = match outcome {
        Ok(BackgroundLaunchOutcome::Launched(child)) => {
            let report = if request.report_to == ReportTo::Nobody {
                WORKER_NO_REPORT
            } else {
                WORKER_REPORT
            };
            return Ok(Answer::data(&Start {
                warnings,
                ..Start::running(TaskKind::Agent, &child.name, report)
            }));
        }
        Ok(BackgroundLaunchOutcome::BudgetExceeded { reason }) => Failure::new(reason),
        Ok(BackgroundLaunchOutcome::Declined | BackgroundLaunchOutcome::Aborted) => Failure::new(
            "the launch was declined or found an open launch of the same name; nothing launched",
        )
        .with_hint("call `tasks` to see what you have running"),
        Err(err) => unknown_agent_failure(&err, false)
            .unwrap_or_else(|| with_worktree_entry_hint(err, TaskKind::Agent)),
    };
    Err(with_warnings(failure, warnings))
}

/// How a `stay: false` agent's result reaches the caller.
const WORKER_REPORT: &str = "an AGENT_REPORT message to you once a turn ends with nothing owed, then it closes; keep \
     working or end your turn";
const WORKER_NO_REPORT: &str = "no report comes (`report: false`); `join` on the id is the way to its \
                                answer, and it closes once a turn ends with nothing owed";

fn timeout(raw: Option<&str>) -> Result<Option<std::time::Duration>, Failure> {
    raw.map(|raw| {
        crate::utils::time::parse_compact_duration(raw)
            .map_err(|err| Failure::new(format!("invalid timeout `{raw}`: {err}")))
    })
    .transpose()
}

/// The name under which `tasks` lists the opened lane of `team`: the team instance.
fn team_id(team: &str, opened: &OpenedLayout) -> Result<String, Failure> {
    let instance = crate::ids::TeamInstanceId::new(team, Some(opened.lane.routing_name()))
        .map_err(|err| Failure::new(err.to_string()))?;
    Ok(format!("{}#{}", instance.team(), instance.lane_text()))
}

/// The caller's room, refused for a caller RimZ cannot identify, with the configuration the
/// spec resolves against.
fn caller_room(
    tools: &Tools,
    thing: &str,
) -> Result<(Room, Arc<MachineConfig>, LaunchAgents), Failure> {
    let room = Room::open(&tools.dir(None)?)?;
    if resolve_caller(&room.store)?.is_none() {
        return Err(Failure::new(format!(
            "launching {thing} is only available to an agent RimZ can identify"
        ))
        .with_hint("serve this tool to an agent RimZ launched in this room"));
    }
    let machine = MachineConfig::load_lenient();
    machine
        .require_readable_core_for_launch()
        .map_err(|err| Failure::from(anyhow::Error::from(err)))?;
    let effective = crate::config::effective::load(&machine, &room.workspace.project_root)
        .map_err(|err| Failure::from(anyhow::Error::from(err)))?;
    Ok((room, machine, effective))
}

/// `team` launches only a configured team, and names the valid ones when it is not.
fn require_team(
    effective: &LaunchAgents,
    commands: &crate::config::CommandsConfig,
    team: &str,
) -> Result<(), Failure> {
    effective.block_set_failure().map_err(anyhow::Error::from)?;
    effective
        .block_unavailable_team(team, commands)
        .map_err(anyhow::Error::from)?;
    let teams = &effective.teams;
    if teams.0.contains_key(team) {
        return Ok(());
    }
    if teams.role_spec(team).is_some() {
        return Err(Failure::new(format!(
            "`{team}` names one role; launch it with `agent`"
        )));
    }
    let valid: Vec<&str> = teams.0.keys().map(String::as_str).collect();
    Err(unknown_choice_failure(
        "team",
        "configured teams",
        team,
        &valid,
        &valid,
        None,
        Some("`rimz packs install crew` installs the default teams"),
    ))
}

/// One failure shape for unknown `agent` profiles and `team` names: the closest of `searchable`
/// when any lie within two edits, then the `listed` choices for the called tool and
/// `list_suffix`, by which `agent` says its launch variants exist without listing each.
fn unknown_choice_failure(
    noun: &str,
    choices_label: &str,
    word: &str,
    searchable: &[&str],
    listed: &[&str],
    list_suffix: Option<&str>,
    empty_hint: Option<&str>,
) -> Failure {
    if listed.is_empty() {
        let failure = Failure::new(format!(
            "unknown {noun} `{word}`; no {noun}s are configured"
        ));
        return match empty_hint {
            Some(hint) => failure.with_hint(hint),
            None => failure,
        };
    }
    let closest = crate::utils::suggest::nearest_names(word, searchable.iter().copied());
    let list = listed.join(", ") + list_suffix.unwrap_or_default();
    let message = if closest.is_empty() {
        format!("unknown {noun} `{word}`; {choices_label}: {list}")
    } else {
        format!(
            "unknown {noun} `{word}`; did you mean: {}; {choices_label}: {list}",
            closest.join(", ")
        )
    };
    Failure::new(message)
}

/// Turn an unresolved `agent` spec into the shared unknown-choice failure. Closest-match search
/// covers every name `agent` accepts on this path (profiles, provider kinds other than `term`,
/// `<kind>-<mode>` and `-fast` launch variants, and team roles when `include_roles` holds); the
/// printed list stays profiles, kinds, and roles with one clause noting the variants.
fn unknown_agent_failure(error: &anyhow::Error, include_roles: bool) -> Option<Failure> {
    let unknown = unknown_spec(error)?;
    let names = |keep: &dyn Fn(&SpecCandidate) -> bool| -> Vec<&str> {
        unknown
            .candidates
            .iter()
            .filter(|candidate| keep(candidate))
            .map(|candidate| candidate.name.as_str())
            .collect()
    };
    let listed = names(&|candidate| match &candidate.kind {
        SpecKind::Profile(_) => true,
        SpecKind::Kind => candidate.name != "term",
        SpecKind::Role => include_roles,
        SpecKind::Team(_) | SpecKind::Command | SpecKind::Cell => false,
    });
    let variants = names(&|candidate| matches!(candidate.kind, SpecKind::Cell));
    let suffix = (!variants.is_empty()).then_some(", plus `<kind>-<mode>` and `-fast` variants");
    let searchable = [listed.as_slice(), variants.as_slice()].concat();
    Some(unknown_choice_failure(
        "profile",
        "valid profiles",
        &unknown.word,
        &searchable,
        &listed,
        suffix,
        None,
    ))
}

fn unknown_spec(error: &anyhow::Error) -> Option<&UnknownSpec> {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<crate::launcher::MiddlewareError>()
            .is_some_and(crate::launcher::MiddlewareError::is_refusal)
    }) {
        return None;
    }
    error.chain().find_map(|cause| {
        let layout = cause.downcast_ref::<LayoutErr>().or_else(|| {
            match cause.downcast_ref::<ResolveLaunchError>() {
                Some(ResolveLaunchError::Layout(layout)) => Some(layout),
                _ => None,
            }
        })?;
        match layout {
            LayoutErr::UnknownSpec(unknown) => Some(unknown.as_ref()),
            _ => None,
        }
    })
}

/// Run the command's launch, as `--bg --new-tab`, with `launch.report_to`. A launch that opens
/// nothing the caller owns is a failure, which says so when the brief still reached a cohort.
fn open(
    room: &Room,
    machine: Arc<MachineConfig>,
    launch: Launch,
) -> Result<(Box<OpenedLayout>, Vec<String>), Failure> {
    let mut notices = CollectedNotices::default();
    let tool = if launch.teams_scene {
        TaskKind::Team
    } else {
        TaskKind::Agent
    };
    let outcome = enter_and_launch(room, machine, launch, &mut notices);
    let warnings = notices.into_lines();
    let failure = match outcome {
        Ok(LaunchOutcome::Opened(opened)) => return Ok((opened, warnings)),
        Ok(LaunchOutcome::BudgetExceeded { reason }) => Failure::new(reason),
        Ok(LaunchOutcome::Declined) => Failure::new("the launch was declined; nothing launched")
            .with_hint("call `tasks` to see what you have running"),
        Ok(LaunchOutcome::Existing {
            prompt_delivered: true,
        }) => Failure::new(
            "the cohort already live in this worktree took your brief: it went to its leader, \
             and nothing new started",
        )
        .with_hint("do not send the brief again; its leader answers in its own turn"),
        Ok(LaunchOutcome::Existing {
            prompt_delivered: false,
        }) => Failure::new("a cohort is already live in this worktree; nothing launched")
            .with_hint("call `tasks` to see what you have running"),
        Err(err) => (tool == TaskKind::Agent)
            .then(|| unknown_agent_failure(&err, true))
            .flatten()
            .unwrap_or_else(|| with_worktree_entry_hint(err, tool)),
    };
    Err(with_warnings(failure, warnings))
}

/// The way past a refused existing worktree, in the called tool's terms: the library's text
/// names the command's `--existing`, and its resume command when one exists.
fn with_worktree_entry_hint(err: anyhow::Error, tool: TaskKind) -> Failure {
    let entry_refusal = err
        .downcast_ref::<crate::launcher::worktree_entry::EntryRefusal>()
        .is_some();
    let failure = Failure::from(err);
    if !entry_refusal {
        return failure;
    }
    failure.with_hint(match tool {
        TaskKind::Team => "set `existing` to start new sessions in this worktree",
        _ => "set `existing` to start a new session in this worktree",
    })
}

fn layout_launch_of(launch: Launch) -> LayoutLaunch {
    LayoutLaunch {
        ask: LayoutAsk::fresh(launch.seat, LaunchKnobs::default()),
        prompt: Some(launch.prompt),
        name: launch.name,
        cwd: launch.cwd,
        cohort: CohortRequest {
            worktree: launch.worktree,
            description: launch.description,
            existing: launch.existing,
            bg: true,
            new_tab: true,
            ..CohortRequest::default()
        },
        teams_scene: launch.teams_scene,
        one_seat: !launch.teams_scene,
        report: launch.report,
        report_to: launch.report_to,
        call: Some(launch.call),
        ..LayoutLaunch::default()
    }
}

fn enter_and_launch(
    room: &Room,
    machine: Arc<MachineConfig>,
    launch: Launch,
    notices: &mut CollectedNotices,
) -> anyhow::Result<LaunchOutcome> {
    let entered = LayoutRoom::enter(LayoutEntry {
        root: Some(room.workspace.project_root.clone()),
        mux: None,
        machine,
        worktree: launch.worktree.as_deref(),
        existing: launch.existing,
        cwd: launch.cwd.as_deref(),
        under_fire: false,
        caller_repo: true,
    })?;
    let layout = layout_launch_of(launch);
    crate::launcher::launch_layout(&entered, layout, false, notices)
}

/// How a seat of `team`, launched through `agent`, answers: a seat never sends `AGENT_REPORT`,
/// though launching the team's first prompted seat with `report: true` opens a reporting team run.
fn seat_report(
    team: &str,
    report_to: ReportTo,
    peer: Option<&crate::store::run::RunRecord>,
    seat_launch_id: &crate::ids::AgentSessionId,
) -> String {
    let name = team.split_once('#').map_or(team, |(name, _)| name);
    if report_to == ReportTo::Nobody {
        return format!(
            "no AGENT_REPORT comes, since this agent is a seat of team `{name}`: `join` on the id is \
             the way to its answer, and `tasks` lists it under `team:{team}`"
        );
    }
    match peer {
        Some(run)
            if run
                .team
                .as_ref()
                .is_some_and(|team| team.launch_id == *seat_launch_id) =>
        {
            format!(
                "no AGENT_REPORT comes, since this agent is a seat of team `{name}`: a TEAM_REPORT \
                 message reaches you each time `team:{team}`'s board reaches Done; `join` on the \
                 id is the way to this seat's answer, and `tasks` lists it under `team:{team}`"
            )
        }
        Some(_) => format!(
            "no AGENT_REPORT comes, since this agent is a seat of team `{name}`: a seat does not \
             report on its own; `join` on the id is the way to its answer, and `tasks` lists it \
             under `team:{team}`"
        ),
        None => format!(
            "no report comes, since this agent's provider cannot report; this agent is a seat of team \
             `{name}`, `join` on the id is the way to its answer, and `tasks` lists it under \
             `team:{team}`"
        ),
    }
}

/// How the launch's result reaches the caller; a launch that opened no reporting run says so.
/// `timed`: the call has a `timeout`, whose stop of a reporting agent reports once whatever its
/// provider.
fn report(kind: TaskKind, report_to: ReportTo, opened_peer: bool, timed: bool) -> &'static str {
    match (kind, report_to, opened_peer) {
        (TaskKind::Team, _, false) => {
            "no report comes, since the leader's provider cannot report; `join` on the id is the \
             way to the answer"
        }
        (TaskKind::Team, ReportTo::Launcher, true) => {
            "a TEAM_REPORT message to you each time the team's board reaches Done; keep working \
             or end your turn"
        }
        (TaskKind::Team, ReportTo::Nobody, true) => {
            "no report comes; `join` on the id is the way to the answer (pass `report: true` for \
             a TEAM_REPORT at Done)"
        }
        (_, ReportTo::Launcher, false) if timed => {
            "no report comes for its turns, since this agent's provider cannot report; `join` on \
             the id is the way to its answers, and its `timeout` sends one AGENT_REPORT when it \
             stops the agent"
        }
        (_, _, false) => {
            "no report comes, since this agent's provider cannot report; `join` on the id is \
             the way to its answers"
        }
        (_, ReportTo::Launcher, true) => {
            "an AGENT_REPORT message to you once every reporting agent you launched has settled; \
             keep working or end your turn"
        }
        (_, ReportTo::Nobody, true) => {
            "no report comes; `join` on the id is the way to its answers (pass `report: true` \
             for an AGENT_REPORT)"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_worktree_entry_refusal_gets_a_hint_in_the_called_tools_terms() {
        let entry_refusal = || {
            anyhow::Error::from(crate::launcher::worktree_entry::EntryRefusal::new(
                "pr-1",
                Vec::new(),
                vec![
                    "rimz".to_owned(),
                    "agents".to_owned(),
                    "claude".to_owned(),
                    "-w".to_owned(),
                    "pr-1".to_owned(),
                    "--existing".to_owned(),
                ],
                None,
            ))
        };
        assert_eq!(
            with_worktree_entry_hint(entry_refusal(), TaskKind::Agent).hint,
            Some("set `existing` to start a new session in this worktree".to_owned()),
        );
        assert_eq!(
            with_worktree_entry_hint(entry_refusal(), TaskKind::Team).hint,
            Some("set `existing` to start new sessions in this worktree".to_owned()),
        );
        let names_the_flag = "cannot relaunch 'demo' fresh; or resume without --existing";
        for tool in [TaskKind::Agent, TaskKind::Team] {
            assert_eq!(
                with_worktree_entry_hint(anyhow::anyhow!("{names_the_flag}"), tool).hint,
                None
            );
        }
    }

    #[test]
    fn the_report_sentence_says_whether_a_report_comes() {
        let reporting_agent = report(TaskKind::Agent, ReportTo::Launcher, true, false);
        assert_eq!(
            reporting_agent,
            "an AGENT_REPORT message to you once every reporting agent you launched has settled; \
             keep working or end your turn"
        );
        assert_eq!(
            report(TaskKind::Team, ReportTo::Launcher, true, false),
            "a TEAM_REPORT message to you each time the team's board reaches Done; keep working \
             or end your turn"
        );
        for kind in [TaskKind::Agent, TaskKind::Team] {
            let unreportable = report(kind, ReportTo::Launcher, false, false);
            assert!(
                unreportable.contains("cannot report")
                    && unreportable.contains("`join`")
                    && !unreportable.contains("keep working or end your turn"),
                "{unreportable}"
            );
            let default_off = report(kind, ReportTo::Nobody, true, true);
            assert!(
                default_off.contains("no report comes")
                    && default_off.contains("`join`")
                    && default_off.contains("`report: true`")
                    && !default_off.contains("sends one AGENT_REPORT")
                    && !default_off.contains("keep working or end your turn"),
                "{default_off}"
            );
            let unreportable_off = report(kind, ReportTo::Nobody, false, true);
            assert!(
                unreportable_off.contains("cannot report")
                    && !unreportable_off.contains("`report: true`")
                    && !unreportable_off.contains("sends one AGENT_REPORT")
                    && !unreportable_off.contains("keep working or end your turn"),
                "{unreportable_off}"
            );
        }
        // The timeout's stop of a reporting agent whose provider cannot report still reports once.
        let timed = report(TaskKind::Agent, ReportTo::Launcher, false, true);
        assert!(
            timed.contains("`join`")
                && timed.contains("its `timeout` sends one AGENT_REPORT")
                && !timed.contains("keep working or end your turn"),
            "{timed}"
        );
    }

    #[test]
    fn unknown_choice_failure_shares_one_shape_for_near_far_and_empty_lists() {
        let near = unknown_choice_failure(
            "team",
            "configured teams",
            "sol",
            &["peer", "solo"],
            &["peer", "solo"],
            None,
            Some("install crew"),
        );
        assert_eq!(
            near.error,
            "unknown team `sol`; did you mean: solo; configured teams: peer, solo"
        );
        assert_eq!(near.hint, None);

        let far = unknown_choice_failure(
            "team",
            "configured teams",
            "worker",
            &["peer", "solo"],
            &["peer", "solo"],
            None,
            Some("install crew"),
        );
        assert_eq!(
            far.error,
            "unknown team `worker`; configured teams: peer, solo"
        );
        assert_eq!(far.hint, None);

        let empty = unknown_choice_failure(
            "team",
            "configured teams",
            "solo",
            &[],
            &[],
            None,
            Some("`rimz packs install crew` installs the default teams"),
        );
        assert_eq!(empty.error, "unknown team `solo`; no teams are configured");
        assert_eq!(
            empty.hint.as_deref(),
            Some("`rimz packs install crew` installs the default teams")
        );
    }

    #[test]
    fn unknown_agent_failure_filters_non_agent_candidates_and_unwraps_resolve_error() {
        let unknown = UnknownSpec {
            word: "workr".to_owned(),
            candidates: vec![
                SpecCandidate {
                    name: "worker".to_owned(),
                    kind: SpecKind::Profile(Box::default()),
                },
                SpecCandidate {
                    name: "build".to_owned(),
                    kind: SpecKind::Command,
                },
                SpecCandidate {
                    name: "solo".to_owned(),
                    kind: SpecKind::Team(None),
                },
                SpecCandidate {
                    name: "claude".to_owned(),
                    kind: SpecKind::Kind,
                },
                SpecCandidate {
                    name: "claude-yolo".to_owned(),
                    kind: SpecKind::Cell,
                },
                SpecCandidate {
                    name: "term".to_owned(),
                    kind: SpecKind::Kind,
                },
                SpecCandidate {
                    name: "solo.lead".to_owned(),
                    kind: SpecKind::Role,
                },
            ],
        };
        let wrapped: anyhow::Error =
            ResolveLaunchError::Layout(LayoutErr::UnknownSpec(Box::new(unknown.clone()))).into();

        let with_roles = unknown_agent_failure(&wrapped, true).expect("unwrapped");
        assert_eq!(
            with_roles.error,
            "unknown profile `workr`; did you mean: worker; valid profiles: worker, claude, solo.lead, plus `<kind>-<mode>` and `-fast` variants"
        );

        let direct: anyhow::Error = LayoutErr::UnknownSpec(Box::new(unknown.clone())).into();
        let without_roles = unknown_agent_failure(&direct, false).expect("unwrapped");
        assert_eq!(
            without_roles.error,
            "unknown profile `workr`; did you mean: worker; valid profiles: worker, claude, plus `<kind>-<mode>` and `-fast` variants"
        );

        // A typo of a launch variant (`SpecKind::Cell`) suggests that variant while keeping the
        // listed choices to profiles, kinds, and roles plus the variant clause.
        let variant_typo: anyhow::Error = LayoutErr::UnknownSpec(Box::new(UnknownSpec {
            word: "claude-yol".to_owned(),
            ..unknown.clone()
        }))
        .into();
        let suggested = unknown_agent_failure(&variant_typo, true).expect("unwrapped");
        assert_eq!(
            suggested.error,
            "unknown profile `claude-yol`; did you mean: claude-yolo; valid profiles: worker, claude, solo.lead, plus `<kind>-<mode>` and `-fast` variants"
        );

        // Teams and commands are still neither suggested nor listed.
        for word in ["sol", "buil"] {
            let err: anyhow::Error = LayoutErr::UnknownSpec(Box::new(UnknownSpec {
                word: word.to_owned(),
                ..unknown.clone()
            }))
            .into();
            let failure = unknown_agent_failure(&err, true).expect("unwrapped");
            assert!(
                !failure.error.contains("did you mean"),
                "{word}: {}",
                failure.error
            );
            assert!(
                !failure.error.contains("solo,") && !failure.error.contains("build"),
                "{word}: {}",
                failure.error
            );
        }
    }

    #[test]
    fn unknown_agent_failure_preserves_middleware_refusal() {
        let u = || {
            Box::new(UnknownSpec {
                word: "workr".into(),
                candidates: vec![],
            })
        };
        let change = crate::harness::middleware::MiddlewareChange {
            stem: "route".into(),
            file: PathBuf::from("/mw/route.js"),
            fields: vec![crate::harness::middleware::RequestField::Profile],
        };
        for include_roles in [true, false] {
            for source in [
                anyhow::Error::from(LayoutErr::UnknownSpec(u())),
                anyhow::Error::from(ResolveLaunchError::Layout(LayoutErr::UnknownSpec(u()))),
            ] {
                let mw = crate::launcher::MiddlewareError::refusal(source, vec![change.clone()]);
                let err = anyhow::Error::new(mw);
                assert!(unknown_agent_failure(&err, include_roles).is_none());
                let msg = with_worktree_entry_hint(err, TaskKind::Agent).error;
                assert!(msg.contains("/mw/route.js") && msg.contains("profile"));
            }
        }
    }

    #[test]
    fn layout_launch_of_normalizes_padded_and_blank_model_and_effort() {
        let build = |model: Option<&str>, effort: Option<&str>| {
            let args = Agent {
                profile: "opus".to_owned(),
                prompt: "work".to_owned(),
                description: None,
                name: None,
                harness: None,
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
                worktree: None,
                cwd: None,
                existing: false,
                report: None,
                stay: Stay::UntilStopped,
                schema: None,
                timeout: None,
                _agent: (),
            };
            layout_launch_of(
                build_agent_launch(
                    "opus",
                    &args,
                    None,
                    CallSpec {
                        stay: Stay::UntilStopped,
                        schema: None,
                        timeout: None,
                    },
                    ReportTo::Nobody,
                )
                .unwrap(),
            )
        };

        let padded = build(Some(" opus "), Some(" high "));
        let LayoutAsk::Fresh { seat, .. } = padded.ask else {
            panic!("expected fresh layout ask");
        };
        assert_eq!(seat.profile.as_deref(), Some("opus"));
        assert_eq!(seat.model.as_deref(), Some("opus"));
        assert_eq!(seat.effort.as_deref(), Some("high"));

        let blank = build(Some("   "), Some("\t "));
        let LayoutAsk::Fresh { seat, .. } = blank.ask else {
            panic!("expected fresh layout ask");
        };
        assert_eq!(seat.model, None);
        assert_eq!(seat.effort, None);
    }

    #[test]
    fn mcp_layout_builders_build_seat_requests_and_refuse_tier_in_model() {
        let worker_args = Agent {
            profile: "opus".to_owned(),
            prompt: "work".to_owned(),
            description: None,
            name: None,
            harness: Some("claude".to_owned()),
            model: Some(" opus ".to_owned()),
            effort: Some(" high ".to_owned()),
            worktree: None,
            cwd: None,
            existing: false,
            report: None,
            stay: Stay::TurnEnd,
            schema: None,
            timeout: None,
            _agent: (),
        };
        let worker = build_agent_worker_request(
            "opus",
            &worker_args,
            None,
            CallSpec {
                stay: Stay::TurnEnd,
                schema: None,
                timeout: None,
            },
            ReportTo::Launcher,
        )
        .unwrap();
        assert_eq!(
            worker.seat,
            SeatRequest {
                profile: Some("opus".to_owned()),
                harness: Some(crate::agents::resolve_harness("claude").unwrap()),
                model: Some("opus".to_owned()),
                effort: Some("high".to_owned()),
                ..Default::default()
            }
        );

        let tier_args = Agent {
            profile: "opus".to_owned(),
            prompt: "work".to_owned(),
            description: None,
            name: None,
            harness: Some("claude".to_owned()),
            model: Some(" senior ".to_owned()),
            effort: Some(" high ".to_owned()),
            worktree: None,
            cwd: None,
            existing: false,
            report: None,
            stay: Stay::TurnEnd,
            schema: None,
            timeout: None,
            _agent: (),
        };
        let tier_err = build_agent_worker_request(
            "opus",
            &tier_args,
            None,
            CallSpec {
                stay: Stay::TurnEnd,
                schema: None,
                timeout: None,
            },
            ReportTo::Launcher,
        )
        .unwrap_err();
        assert!(
            tier_err.error.contains("use `--tier senior`"),
            "{}",
            tier_err.error
        );

        let team_args = Team {
            team: "crew".to_owned(),
            prompt: "ship".to_owned(),
            worktree: "feat".to_owned(),
            description: None,
            existing: false,
            report: None,
            timeout: None,
        };
        let team_layout =
            layout_launch_of(build_team_launch("crew", &team_args, ReportTo::Nobody).unwrap());
        let LayoutAsk::Fresh { seat, knobs } = team_layout.ask else {
            panic!("expected fresh layout ask for team");
        };
        assert_eq!(seat, SeatRequest::for_profile("crew"));
        assert_eq!(knobs, LaunchKnobs::default());
    }

    #[test]
    fn require_team_refuses_held_repo_team_and_keeps_unrelated_home_team() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let write = |root: &std::path::Path, rel: &str, content: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        let team_md = |desc: &str| {
            format!(
                "---\ndescription: {desc}\nlayout: lead,worker\nleader: lead\nstages: [Implement, Review]\nroles:\n  - role: lead\n    profile: dev\n    owns: [Implement]\n  - role: worker\n    profile: dev\n    owns: [Review]\n---\nCoordinate.\n"
            )
        };
        write(
            home.path(),
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nBase.\n",
        );
        write(
            home.path(),
            "agents/dev.md",
            "---\ndescription: Dev\nharness: claude\nmodel: opus\ntools: [Bash]\n---\nDev.\n",
        );
        write(home.path(), "teams/home-crew.md", &team_md("Home crew"));
        write(
            home.path(),
            "teams/home-only.md",
            &team_md("Home-only team"),
        );
        write(
            project.path(),
            ".rimz/teams/home-crew.md",
            &team_md("Held repo override"),
        );
        write(
            project.path(),
            ".rimz/teams/repo-crew.md",
            &team_md("Held repo-only team"),
        );

        let machine = crate::config::MachineConfig::parse_text(
            &home.path().join("config.toml"),
            "",
            home.path(),
        )
        .unwrap();
        assert!(
            machine.notices.definition_errors.is_empty(),
            "fixture machine errors: {:?}",
            machine.notices.definition_errors
        );
        let effective =
            crate::config::effective::load_with_roots(&machine, project.path(), home.path())
                .unwrap();

        let held_err = require_team(&effective, &machine.agents.commands, "repo-crew")
            .expect_err("held repo-only team");
        assert!(
            held_err.error.contains("rimz trust grant team:repo-crew"),
            "held repo-only team must refuse with trust error, got: {}",
            held_err.error
        );
        let held_role = require_team(&effective, &machine.agents.commands, "repo-crew.lead")
            .expect_err("held repo-only team role");
        assert!(
            held_role.error.contains("rimz trust grant team:repo-crew"),
            "held repo-only team role must refuse with trust error, got: {}",
            held_role.error
        );
        let held_override = require_team(&effective, &machine.agents.commands, "home-crew")
            .expect_err("held repo team override must refuse without stepping aside");
        assert!(
            held_override
                .error
                .contains("rimz trust grant team:home-crew"),
            "held repo team override must refuse with trust error, got: {}",
            held_override.error
        );
        let held_override_role =
            require_team(&effective, &machine.agents.commands, "home-crew.lead")
                .expect_err("held repo team override role must refuse without stepping aside");
        assert!(
            held_override_role
                .error
                .contains("rimz trust grant team:home-crew"),
            "held repo team override role must refuse with trust error, got: {}",
            held_override_role.error
        );
        assert!(require_team(&effective, &machine.agents.commands, "home-only").is_ok());
        let role_err = require_team(&effective, &machine.agents.commands, "home-only.lead")
            .expect_err("home team role");
        assert_eq!(
            role_err.error,
            "`home-only.lead` names one role; launch it with `agent`"
        );
        let unknown =
            require_team(&effective, &machine.agents.commands, "nosuch").expect_err("unknown team");
        assert!(
            unknown.error.starts_with("unknown team `nosuch`"),
            "unexpected error: {}",
            unknown.error
        );
    }
}
