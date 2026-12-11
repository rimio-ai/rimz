use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{Interaction, Notice, Starter};
use crate::agents::{AgentState, RoomLoginErr, RoomLoginSet};
use crate::config::{AccountsConfig, MachineConfig, WorktreeConfig, effective::LaunchAgents};
use crate::harness::spec::{AgentCell, LayoutSpec};
use crate::harness::throttle::{AccountAmendment, StartRequest, Turn, admit_blocking, check_typed};
use crate::ids::{AgentKind, FireId, LaneName, LoginName};
use crate::store::writer::LaunchLogin;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartClass {
    WorkflowStep,
    Automated,
    Typed,
}

pub(super) fn classify_start(
    starter: Starter,
    has_caller: bool,
    has_loop_fire: bool,
    has_workflow_run_env: bool,
) -> StartClass {
    match starter {
        Starter::Workflow => StartClass::WorkflowStep,
        Starter::Agent => StartClass::Automated,
        Starter::Human => {
            if has_caller || has_loop_fire || has_workflow_run_env {
                StartClass::Automated
            } else {
                StartClass::Typed
            }
        }
    }
}

pub(super) fn should_forecast(class: StartClass, machine: &MachineConfig) -> bool {
    match class {
        StartClass::Automated => true,
        StartClass::Typed => machine.throttle.check.is_some(),
        StartClass::WorkflowStep => false,
    }
}

pub(super) struct ForecastSeat {
    pub(super) kind: AgentKind,
    pub(super) account: Option<LoginName>,
}

pub(super) type StartGroupSpec = (AgentKind, Option<LoginName>, usize);

pub(super) struct LayoutForecast {
    pub(super) groups: Vec<StartGroupSpec>,
    pub(super) layout: LayoutSpec,
    pub(super) team_name: Option<String>,
    pub(super) qualified_spec: Option<String>,
}

pub(super) fn forecast_account(
    kind: &AgentKind,
    requested: &LaunchLogin,
    room_logins: &RoomLoginSet,
    accounts: &AccountsConfig,
) -> std::result::Result<Option<LoginName>, RoomLoginErr> {
    match requested {
        LaunchLogin::RoomDefault => Ok(room_logins
            .default_login(kind.as_str())
            .map(|login| login.name().clone())),
        LaunchLogin::Pinned(name) => crate::agents::session_login(kind, Some(name), accounts)
            .map(|login| Some(login.name().clone())),
    }
}

pub(super) fn forecast_layout_seats(
    layout: &LayoutSpec,
    state: &crate::StatePaths,
    project_root: &Path,
    machine: &MachineConfig,
    override_login: Option<&LoginName>,
) -> Result<Vec<ForecastSeat>> {
    let room_logins = RoomLoginSet::resolve(&state.workspace_record, Some(project_root), machine);
    layout
        .agent_cells()
        .map(|cell| {
            let requested = override_login
                .or(cell.launch.login.as_ref())
                .cloned()
                .map_or(LaunchLogin::RoomDefault, LaunchLogin::Pinned);
            let account =
                forecast_account(&cell.kind, &requested, &room_logins, &machine.accounts)?;
            Ok(ForecastSeat {
                kind: cell.kind.clone(),
                account,
            })
        })
        .collect()
}

pub(super) fn forecast_layout_groups(
    snapshot: Option<&crate::store::snapshot::SidebarSnapshot>,
    machine: &MachineConfig,
    effective: &LaunchAgents,
    request: &super::LayoutRequest,
    lane: Option<&LaneName>,
    state: &crate::StatePaths,
    project_root: &Path,
) -> Result<LayoutForecast> {
    let embedded = request.embedded_workflow.as_deref().map_or(
        crate::harness::plan::EmbeddedAdmission::None,
        crate::harness::plan::EmbeddedAdmission::Workflow,
    );
    let (forecast, qualified_spec) = super::resolve::forecast_layout(
        snapshot,
        machine,
        effective,
        request.launch.profile_scope(),
        request.launch.spec.as_deref(),
        request.launch.prompt.as_deref(),
        &request.launch.overrides,
        request.launch.qualifying_lane(lane),
        request.launch.name.is_some(),
        embedded,
        request.launch.teams_scene,
    )?;
    let spec = request.launch.spec.as_deref().unwrap_or_default();
    if request.launch.one_seat {
        super::require_one_seat(spec, &forecast.layout, forecast.team_name.as_deref())?;
    }
    if request
        .launch
        .call
        .as_ref()
        .is_some_and(crate::harness::call::CallSpec::asks)
        && forecast.layout.agent_cells().next().is_none()
    {
        return Err(crate::harness::call::SeatRefusal::NoAgent {
            spec: spec.to_owned(),
        }
        .into());
    }
    let seats = forecast_layout_seats(
        &forecast.layout,
        state,
        project_root,
        machine,
        request.launch.overrides.login.as_ref(),
    )?;
    let groups = group_forecast(seats.iter().map(|seat| (&seat.kind, seat.account.as_ref())));
    Ok(LayoutForecast {
        groups,
        layout: forecast.layout,
        team_name: forecast.team_name,
        qualified_spec,
    })
}

pub(super) fn group_forecast<'a>(
    seats: impl IntoIterator<Item = (&'a AgentKind, Option<&'a LoginName>)>,
) -> Vec<StartGroupSpec> {
    let mut groups: Vec<StartGroupSpec> = Vec::new();
    for (kind, account) in seats {
        match groups
            .iter_mut()
            .find(|(k, a, _)| k == kind && a.as_ref() == account)
        {
            Some(group) => group.2 += 1,
            None => groups.push((kind.clone(), account.cloned(), 1)),
        }
    }
    groups
}

pub(super) fn existing_checkout(
    cwd: Option<&Path>,
    workspace: &crate::ResolvedWorkspace,
    worktree_config: &WorktreeConfig,
    worktree_name: Option<&str>,
) -> Result<PathBuf> {
    if let Some(worktree) =
        super::existing_launch_worktree(workspace, worktree_config, worktree_name)?
    {
        return Ok(std::fs::canonicalize(&worktree.worktree_root).unwrap_or(worktree.worktree_root));
    }
    if let Some(path) = cwd.filter(|path| path.is_dir()) {
        return Ok(path.to_path_buf());
    }
    if workspace.worktree_root.is_dir() {
        return Ok(workspace.worktree_root.clone());
    }
    Ok(workspace.project_root.clone())
}

pub(super) fn gate_task_and_fire(
    explicit_task: Option<&str>,
    explicit_fire: Option<&FireId>,
    caller: Option<&AgentState>,
    fire_env: Option<&crate::harness::loop_task::FireEnv>,
) -> (String, Option<FireId>) {
    let task = explicit_task
        .or_else(|| caller.and_then(|caller| caller.loop_task.as_deref()))
        .or_else(|| fire_env.map(|fire| fire.task.as_str()))
        .unwrap_or("")
        .to_owned();
    let fire = explicit_fire
        .cloned()
        .or_else(|| caller.and_then(|caller| caller.loop_fire.clone()))
        .or_else(|| fire_env.map(|fire| fire.fire.clone()));
    (task, fire)
}

pub(super) struct GateContext<'a> {
    pub(super) machine: &'a MachineConfig,
    pub(super) root: &'a Path,
    pub(super) checkout: &'a Path,
    pub(super) task: &'a str,
    pub(super) fire: Option<FireId>,
    pub(super) automation_stamped: bool,
}

pub(super) struct GateDecision {
    pub(super) turn: Option<Turn>,
    pub(super) amendments: Vec<AccountAmendment>,
}

pub(super) fn run_gate(
    class: StartClass,
    ctx: &GateContext<'_>,
    groups: &[StartGroupSpec],
    interaction: &mut dyn Interaction,
) -> Result<GateDecision> {
    if groups.is_empty() {
        return Ok(GateDecision {
            turn: None,
            amendments: Vec::new(),
        });
    }
    match class {
        StartClass::WorkflowStep => Ok(GateDecision {
            turn: None,
            amendments: Vec::new(),
        }),
        StartClass::Automated => {
            let request = StartRequest {
                root: ctx.root,
                checkout: ctx.checkout,
                groups,
                task: ctx.task,
                fire: ctx.fire.clone(),
                automation_stamped: ctx.automation_stamped,
            };
            let (turn, amendments) = admit_blocking(ctx.machine, &request, |_kind, reason| {
                let _ = interaction.notice(Notice::Warning(&format!(
                    "rimz: waiting to start: {reason}"
                )));
            })?;
            Ok(GateDecision {
                turn: Some(turn),
                amendments,
            })
        }
        StartClass::Typed => {
            let checked = check_typed(ctx.machine, ctx.root, ctx.checkout, groups)?;
            for notice in checked.notices {
                interaction.notice(Notice::Warning(&format!(
                    "rimz: capacity check reported no capacity ({notice}); launching anyway"
                )))?;
            }
            Ok(GateDecision {
                turn: None,
                amendments: checked.amendments,
            })
        }
    }
}

pub(super) fn apply_amendment(cell: &mut AgentCell, amendment: &AccountAmendment) {
    cell.launch.login = Some(amendment.answered.clone());
    if amendment.asked.as_ref() != Some(&amendment.answered) {
        cell.launch.account_amendment = Some(crate::agents::AccountAmendmentStamp {
            from: amendment.asked.clone(),
        });
    }
}

pub(super) fn notify_applied_amendments(
    layout: &LayoutSpec,
    interaction: &mut dyn Interaction,
) -> Result<()> {
    let mut moves: Vec<(&AgentKind, Option<&LoginName>, LoginName)> = Vec::new();
    for cell in layout.agent_cells() {
        let Some(stamp) = cell.launch.account_amendment.as_ref() else {
            continue;
        };
        let to = cell.launch.login.clone().unwrap_or_default();
        if !moves.iter().any(|(kind, from, dest)| {
            *kind == &cell.kind && *from == stamp.from.as_ref() && dest == &to
        }) {
            moves.push((&cell.kind, stamp.from.as_ref(), to));
        }
    }
    if moves.is_empty() {
        return Ok(());
    }
    let changes = moves
        .into_iter()
        .map(|(kind, from, to)| match from {
            Some(from) => format!("{kind} account {from} → {to}"),
            None => format!("{kind} account (unresolved) → {to}"),
        })
        .collect::<Vec<_>>()
        .join("; ");
    interaction.notice(Notice::Warning(&format!(
        "rimz: start check moved {changes}"
    )))
}

#[cfg(test)]
mod tests;
