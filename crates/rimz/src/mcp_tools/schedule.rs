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
use crate::harness::block::{
    self, Booked, Caller, On, Schedule, ScheduleOverlap, ScheduleTool, ScheduleTrigger, Stay,
    flag_refusal, nul_refusal,
};
use crate::harness::schedule::arm::task_label;
use crate::harness::schedule::book::{BookErr, BookRequest, BookTarget};
use crate::harness::schedule::wait::{WindowAccount, at_refusal};
use crate::harness::schedule::{self, shell_task, timer_units};
use crate::harness::seat::LaunchOverrides;
use crate::harness::spec::Cell;
use crate::launcher::workflow_start;
use crate::mcp::catalog::{BookedWorkflow, Booking, ScheduleTarget};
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
    /// The directory a command's or workflow's `cwd` names; the caller's checkout when `None`.
    dir: Option<PathBuf>,
    /// A command's time limit and label.
    timeout: Option<String>,
    label: Option<String>,
    /// The agent kinds the target routes to; empty for a team or a workflow.
    kinds: Vec<String>,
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
    let start = book_as(tools, &room, &machine, booking, booked_by, None, None)?;
    Ok(Answer::data(&start))
}

/// A workflow booked from a workflow script's `schedule` block: an installed `name` plus the
/// block's `give_up` and `skip_capacity` fields that the MCP `workflow` tool omits.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptBookedWorkflow {
    name: String,
    #[serde(default, deserialize_with = "present")]
    args: Option<Value>,
    worktree: Option<String>,
    cwd: Option<PathBuf>,
    timeout: Option<String>,
    max_launches: Option<u32>,
    give_up: Option<String>,
    #[serde(default)]
    skip_capacity: bool,
    #[serde(default)]
    detach: bool,
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    use serde::Deserialize;
    Value::deserialize(deserializer).map(Some)
}

impl Booked for ScriptBookedWorkflow {
    fn parse_call(object: Value) -> Result<Self, String> {
        let parsed = serde_json::from_value::<Self>(object).map_err(|err| err.to_string())?;
        let mut components = Path::new(&parsed.name).components();
        if !matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        ) {
            return Err("`name` is an installed workflow's name, not a path".to_owned());
        }
        if parsed.worktree.is_some() && parsed.cwd.is_some() {
            return Err("give at most one of `worktree` and `cwd`".to_owned());
        }
        if parsed
            .cwd
            .as_deref()
            .is_some_and(|cwd| cwd.to_str().is_some_and(|cwd| cwd.trim().is_empty()))
        {
            return Err("`cwd` is blank".to_owned());
        }
        if parsed
            .worktree
            .as_deref()
            .is_some_and(|worktree| worktree.trim().is_empty())
        {
            return Err("`worktree` is blank".to_owned());
        }
        Ok(parsed)
    }

    fn booking_refusal(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("`arguments.name` is blank".to_owned());
        }
        nul_refusal("arguments.name", Some(&self.name))
            .or_else(|| flag_refusal("arguments.name", &self.name))
            .or_else(|| nul_refusal("arguments.timeout", self.timeout.as_deref()))
            .or_else(|| nul_refusal("arguments.give_up", self.give_up.as_deref()))
            .or_else(|| {
                let cwd = self.cwd.as_deref().map(|path| path.to_string_lossy());
                nul_refusal("arguments.cwd", cwd.as_deref())
            })
            .or_else(|| {
                self.detach
                    .then(|| "`arguments.detach`: a fire's run owes its task a report".to_owned())
            })
    }
}

impl From<ScriptBookedWorkflow> for BookedWorkflow {
    fn from(wf: ScriptBookedWorkflow) -> Self {
        Self {
            name: wf.name,
            args: wf.args,
            cwd: wf.cwd,
            timeout: wf.timeout,
            max_launches: wf.max_launches,
            give_up: wf.give_up,
            skip_capacity: wf.skip_capacity,
        }
    }
}

/// Book the `schedule` call `object` of a workflow run in `state` working in `checkout` as this
/// tool books it, in that run's room, with target `cwd` defaulting to and reading against `base`,
/// for the run's `starter`: an agent as that agent's own call would, a loop fire with the booking
/// chain the fire's launches carry, and a hand start with no booker, as `rimz loop add` books. The
/// booking's id, or the sentence that refuses it.
pub(crate) fn book_for_run(
    state: &crate::StatePaths,
    checkout: &Path,
    base: &Path,
    starter: &Starter,
    object: Value,
    booked_tier: Option<crate::agents::WorkflowTier>,
) -> std::result::Result<String, String> {
    let booked = || -> Result<Start, Failure> {
        let checkout_tools = Tools {
            start_dir: checkout.to_owned(),
            pinned_room: None,
            follower: None,
        };
        let schedule = block::parse::<Schedule>(object, Caller::Tool).map_err(Failure::new)?;
        let target = match schedule.tool {
            ScheduleTool::Agent => schedule.booked().map(ScheduleTarget::Agent),
            ScheduleTool::Team => schedule.booked().map(ScheduleTarget::Team),
            ScheduleTool::Workflow => schedule
                .booked::<ScriptBookedWorkflow>()
                .map(|wf| ScheduleTarget::Workflow(wf.into())),
            ScheduleTool::Shell => schedule.booked().map(ScheduleTarget::Shell),
        }
        .map_err(Failure::new)?;
        let booking = Booking { schedule, target };
        let room = Room::open_state(state, checkout_tools.dir(None)?)?;
        let target_tools = Tools {
            start_dir: base.to_owned(),
            pinned_room: None,
            follower: None,
        };
        let default_dir = (base != checkout)
            .then(|| target_tools.dir(None))
            .transpose()?;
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
        book_as(
            &target_tools,
            &room,
            &machine,
            &booking,
            booked_by,
            default_dir.as_deref(),
            booked_tier,
        )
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

/// Book `booking` in `room` under the booking chain `booked_by`. When `default_dir` is set, a
/// target with no `cwd` or `worktree` defaults there instead of `room.workspace.worktree_root`.
fn book_as(
    tools: &Tools,
    room: &Room,
    machine: &MachineConfig,
    booking: &Booking,
    booked_by: Vec<LaunchedBy>,
    default_dir: Option<&Path>,
    booked_tier: Option<crate::agents::WorkflowTier>,
) -> Result<Start, Failure> {
    let args = &booking.schedule;
    crate::harness::name::validate_name(&args.name).map_err(anyhow::Error::from)?;
    let root = room.workspace.project_root.clone();
    let launch = launch(tools, room, machine, booking, default_dir, booked_tier)?;
    let mut entry = TaskEntry {
        kind: Some(launch.kind),
        target: (launch.kind != LaunchKind::Shell).then(|| launch.target.clone()),
        args: launch.args.clone(),
        worktree: launch.worktree.clone(),
        dir: Some(match &launch.dir {
            Some(dir) => dir.clone(),
            None => default_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| room.workspace.worktree_root.clone()),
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
        booked_by: booked_by.clone(),
        booked_tier: booked_tier.filter(|_| launch.kind != LaunchKind::Shell),
        ..TaskEntry::default()
    };
    set_trigger(&mut entry, args, machine)?;
    schedule::book::book(
        BookRequest {
            project_root: &root,
            target: BookTarget::Machine,
            name: Some(args.name.clone()),
            entry,
            when_field: "`when`",
            sidebar_fresh: crate::sidebar::fresh_sidebar_present,
            window_account: None,
            require_booker: Some(&booked_by),
        },
        |entry| window_account(&launch.kinds, entry),
    )
    .map_err(|err| match err {
        BookErr::Trigger(err) => Failure::new(err.to_string()),
        BookErr::Action(err) => Failure::new(err.to_string()),
        BookErr::NameHeld { .. } => Failure::new(err.to_string()),
        other => Failure::from(anyhow::Error::from(other)),
    })?;
    let mut warnings: Vec<String> = idle_warning(booking).into_iter().collect();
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

fn launch(
    tools: &Tools,
    room: &Room,
    machine: &MachineConfig,
    booking: &Booking,
    default_dir: Option<&Path>,
    booked_tier: Option<crate::agents::WorkflowTier>,
) -> Result<Launch, Failure> {
    let allow_repo = booked_tier.is_none_or(crate::agents::WorkflowTier::allows_repo);
    let embedded = if allow_repo {
        crate::harness::plan::EmbeddedAdmission::None
    } else {
        crate::harness::plan::EmbeddedAdmission::Machine
    };
    let args = &booking.schedule;
    let root = &room.workspace.project_root;
    if let Some(worktree) = &args.worktree {
        crate::worktree::parse_requested_name(worktree).map_err(anyhow::Error::from)?;
    }
    // A fire meeting an existing worktree an earlier fire's agent or team left launches fresh
    // there; without `--existing` a tree holding work is refused. Emit it once even if the caller
    // also set `arguments.existing`.
    let existing = args.worktree.as_ref().map(|_| "--existing".to_owned());
    match &booking.target {
        ScheduleTarget::Agent(agent) => {
            let profile = agent.profile.trim();
            let effective = effective::load(machine, root).map_err(anyhow::Error::from)?;
            let referrer = if allow_repo {
                crate::config::ProfileReferrer::Repo
            } else {
                crate::config::ProfileReferrer::Machine
            };
            let qualified = crate::config::qualify_profile_spec(
                referrer,
                ProfileScope::Agents,
                profile,
                &effective,
                &machine.agents.commands,
            );
            let teams = if allow_repo {
                &effective.teams
            } else {
                &effective.machine_teams
            };
            if teams.0.contains_key(qualified.as_ref()) {
                return Err(Failure::new(format!(
                    "`arguments.profile` `{profile}` is a team; book it with `tool` `team`"
                )));
            }
            let harness = crate::agents::resolve_optional_harness(agent.harness.as_deref())
                .map_err(|err| Failure::new(err.to_string()))?;
            let model = crate::harness::seat::normalized_preset_value(agent.model.as_deref());
            let effort = crate::harness::seat::normalized_preset_value(agent.effort.as_deref());
            let lane = crate::harness::lanes::directory_channel(root, root);
            let snapshot = lane
                .as_ref()
                .map(|_| room.store.snapshot_cached())
                .transpose()
                .map_err(anyhow::Error::from)?;
            let overrides = LaunchOverrides {
                harness,
                preset: crate::agents::LaunchPreset {
                    model: model.clone(),
                    effort: effort.clone(),
                    ..Default::default()
                },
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
                embedded,
                jiff::Timestamp::now(),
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
            let cwd = match agent.cwd.as_deref() {
                Some(cwd) => Some(host_dir(tools, cwd)?),
                None if args.worktree.is_none() => default_dir.map(Path::to_path_buf),
                None => None,
            }
            .map(|dir| {
                dir.to_str()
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
                embedded,
            )?;
            let mut tail = Vec::new();
            tail.extend(existing);
            if let Some(description) = &agent.description {
                tail.push(format!("--description={description}"));
            }
            if let Some(name) = &agent.name {
                tail.push(format!("--name={name}"));
            }
            if let Some(harness) = harness {
                tail.push(format!("--harness={}", harness.name()));
            }
            if let Some(model) = &model {
                tail.push(format!("--model={model}"));
            }
            if let Some(effort) = &effort {
                tail.push(format!("--effort={effort}"));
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
                tail.push(format!("--schema={}", schema.as_str()));
            }
            if let Some(timeout) = &agent.timeout {
                tail.push(format!("--timeout={timeout}"));
            }
            tail.push(format!("--prompt={}", agent.prompt));
            Ok(Launch {
                kind: LaunchKind::Agent,
                target: profile.to_owned(),
                args: tail,
                worktree: args.worktree.clone(),
                dir: None,
                timeout: None,
                label: None,
                kinds,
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
            effective
                .block_unavailable_team_with_repo(team_name, &strict.agents.commands, allow_repo)
                .map_err(anyhow::Error::from)?;
            let teams = if allow_repo {
                &effective.teams
            } else {
                &effective.machine_teams
            };
            if !teams.0.contains_key(team_name) {
                if allow_repo && let Some(detail) = effective.definition_failure_for(team_name) {
                    return Err(Failure::new(detail));
                }
                return Err(Failure::new(format!("unknown team `{team_name}`")));
            }
            let mut tail = Vec::new();
            tail.extend(existing);
            if let Some(description) = &team.description {
                tail.push(format!("--description={description}"));
            }
            if let Some(timeout) = &team.timeout {
                tail.push(format!("--timeout={timeout}"));
            }
            tail.push("--".to_owned());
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
            })
        }
        ScheduleTarget::Workflow(run) => {
            workflow_launch(tools, root, args.worktree.as_deref(), run, allow_repo)
        }
        ScheduleTarget::Shell(shell) => Ok(Launch {
            kind: LaunchKind::Shell,
            target: String::new(),
            args: vec!["sh".to_owned(), "-c".to_owned(), shell.command.clone()],
            worktree: args.worktree.clone(),
            dir: shell
                .cwd
                .as_deref()
                .map(|cwd| host_dir(tools, cwd))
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
        }),
    }
}

/// The host directory `cwd` names from the caller's, where a fire, which runs outside the
/// caller's sandbox, finds it.
fn host_dir(tools: &Tools, cwd: &Path) -> Result<PathBuf, Failure> {
    tools.dir(Some(cwd))
}
fn workflow_launch(
    tools: &Tools,
    project_root: &Path,
    worktree: Option<&str>,
    run: &BookedWorkflow,
    allow_repo: bool,
) -> Result<Launch, Failure> {
    let name = run.name.as_str();
    workflow_start::check_installed_args(name, run.args.as_ref(), project_root, allow_repo)?;
    if let Some(timeout) = &run.timeout {
        crate::harness::duration::duration(timeout)
            .map_err(|err| Failure::new(format!("invalid arguments.timeout `{timeout}`: {err}")))?;
    }
    if let Some(give_up) = &run.give_up {
        crate::harness::duration::parse_when(give_up)
            .map_err(|err| Failure::new(format!("invalid arguments.give_up `{give_up}`: {err}")))?;
    }
    let dir = run
        .cwd
        .as_deref()
        .map(|cwd| tools.checkout_dir(cwd, "arguments.cwd"))
        .transpose()?;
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
        dir,
        timeout: None,
        label: None,
        kinds: Vec::new(),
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

    #[test]
    fn script_booked_workflow_takes_name_with_script_fields_and_refuses_old_and_non_name_shapes() {
        let schedule_of = |worktree: Option<&str>, arguments: Value| {
            let mut body = serde_json::json!({
                "name": "nightly",
                "trigger": "cron",
                "value": "0 9 * * *",
                "tool": "workflow",
                "arguments": arguments,
            });
            if let Some(worktree) = worktree {
                body["worktree"] = Value::String(worktree.to_owned());
            }
            block::parse::<Schedule>(body, Caller::Tool).expect("top-level schedule parses")
        };

        let ok = schedule_of(
            None,
            serde_json::json!({
                "name": "land",
                "args": null,
                "cwd": "../main",
                "give_up": "18:00",
                "skip_capacity": true,
                "timeout": "2h",
                "max_launches": 5,
            }),
        )
        .booked::<ScriptBookedWorkflow>()
        .map(BookedWorkflow::from);
        let booked = ok.expect("new script workflow booking shape must parse");
        assert_eq!(booked.name, "land");
        assert_eq!(booked.args, Some(Value::Null));
        assert_eq!(booked.cwd.as_deref(), Some(Path::new("../main")));
        assert_eq!(booked.give_up.as_deref(), Some("18:00"));
        assert!(booked.skip_capacity);
        assert_eq!(booked.timeout.as_deref(), Some("2h"));
        assert_eq!(booked.max_launches, Some(5));

        let expected_fields = "expected one of `name`, `args`, `cwd`, `timeout`, `max_launches`, \
                               `give_up`, `skip_capacity`, `detach`";
        let refusals = [
            (
                "old source object",
                None,
                serde_json::json!({ "source": "name", "value": "land" }),
                format!("`arguments`: unknown field `source`, {expected_fields}"),
            ),
            (
                "path",
                None,
                serde_json::json!({ "path": "child.js" }),
                format!("`arguments`: unknown field `path`, {expected_fields}"),
            ),
            (
                "script",
                None,
                serde_json::json!({ "script": "export default () => 1" }),
                format!("`arguments`: unknown field `script`, {expected_fields}"),
            ),
            (
                "worktree with cwd",
                Some("fix"),
                serde_json::json!({ "name": "land", "cwd": "../main" }),
                "`arguments` (with top-level `worktree`): give at most one of `worktree` and `cwd`"
                    .to_owned(),
            ),
            (
                "blank cwd",
                None,
                serde_json::json!({ "name": "land", "cwd": "" }),
                "`arguments`: `cwd` is blank".to_owned(),
            ),
            (
                "whitespace cwd",
                None,
                serde_json::json!({ "name": "land", "cwd": " " }),
                "`arguments`: `cwd` is blank".to_owned(),
            ),
            (
                "NUL in cwd",
                None,
                serde_json::json!({ "name": "land", "cwd": "a\0b" }),
                "`arguments.cwd` holds a NUL character, which a fire's launch cannot pass"
                    .to_owned(),
            ),
            (
                "missing name",
                None,
                serde_json::json!({}),
                "`arguments`: missing field `name`".to_owned(),
            ),
            (
                "path in name",
                None,
                serde_json::json!({ "name": "a/b" }),
                "`arguments`: `name` is an installed workflow's name, not a path".to_owned(),
            ),
            (
                "blank name",
                None,
                serde_json::json!({ "name": " " }),
                "`arguments.name` is blank".to_owned(),
            ),
            (
                "flag name",
                None,
                serde_json::json!({ "name": "-land" }),
                "`arguments.name` starts with `-`, which a fire's launch reads as a flag"
                    .to_owned(),
            ),
            (
                "detach",
                None,
                serde_json::json!({ "name": "land", "detach": true }),
                "`arguments.detach`: a fire's run owes its task a report".to_owned(),
            ),
        ];
        let got: Vec<_> = refusals
            .iter()
            .map(|(label, worktree, args, _)| {
                (
                    *label,
                    schedule_of(*worktree, args.clone())
                        .booked::<ScriptBookedWorkflow>()
                        .err(),
                )
            })
            .collect();
        let want: Vec<_> = refusals
            .iter()
            .map(|(label, _, _, expected)| (*label, Some(expected.clone())))
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn book_for_run_refuses_carried_fault_for_agent_team_and_shell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let checkout = dir.path().join("repo");
        std::fs::create_dir_all(&checkout).expect("checkout dir");
        let state =
            crate::StatePaths::for_project_root_under(&checkout, dir.path()).expect("state paths");
        let cases = [
            (
                "agent",
                serde_json::json!({
                    "name": "nightly",
                    "trigger": "cron",
                    "value": "0 9 * * *",
                    "tool": "agent",
                    "arguments": {
                        "profile": "coder",
                        "prompt": "go",
                        "report": false,
                    },
                }),
                "`arguments.report`: a fire's launch always reports to its booker",
            ),
            (
                "team",
                serde_json::json!({
                    "name": "nightly",
                    "trigger": "cron",
                    "value": "0 9 * * *",
                    "tool": "team",
                    "worktree": "fix",
                    "arguments": {
                        "team": "forge#lane",
                        "prompt": "go",
                    },
                }),
                "`arguments.team` cannot include `#lane`; pass top-level `worktree` instead",
            ),
            (
                "shell",
                serde_json::json!({
                    "name": "nightly",
                    "trigger": "cron",
                    "value": "0 9 * * *",
                    "tool": "shell",
                    "arguments": {
                        "command": "make",
                        "on": "fail",
                    },
                }),
                "`arguments.on`: pass top-level `on`",
            ),
        ];
        let got: Vec<_> = cases
            .iter()
            .map(|(tool_name, body, _)| {
                (
                    *tool_name,
                    book_for_run(
                        &state,
                        &checkout,
                        &checkout,
                        &Starter::Hand,
                        body.clone(),
                        None,
                    )
                    .err(),
                )
            })
            .collect();
        let want: Vec<_> = cases
            .iter()
            .map(|(tool_name, _, expected)| (*tool_name, Some((*expected).to_owned())))
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn script_booked_workflow_with_blank_name_and_blank_cwd_keeps_cwd_sentence() {
        let schedule = block::parse::<Schedule>(
            serde_json::json!({
                "name": "nightly",
                "trigger": "cron",
                "value": "0 9 * * *",
                "tool": "workflow",
                "arguments": {
                    "name": " ",
                    "cwd": " ",
                },
            }),
            Caller::Tool,
        )
        .expect("top-level schedule parses");
        assert_eq!(
            schedule.booked::<ScriptBookedWorkflow>().err(),
            Some("`arguments`: `cwd` is blank".to_owned())
        );
    }
}
