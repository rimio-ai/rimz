use std::path::Path;

use jiff::Timestamp;

use super::row::SidebarRow;
use super::view::SidebarSnapshot;
use crate::agents::lifecycle;
use crate::agents::{
    AgentContext, AgentLifecycleObservation, AgentRateLimits, AgentTurnError, RateLimitWindow,
    TurnErrorClass, TurnSettle, TurnSettleOutcome,
};
use crate::agents::{AgentState, AgentStatus, ProviderCapacity};
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::store::event::EventEnvelope;

pub(super) fn checkpoint_paths(
    workspace_id: WorkspaceId,
    home: &Path,
) -> crate::store::Result<StatePaths> {
    let mut state = StatePaths::under(workspace_id, home)?;
    let runtime = RuntimePaths::for_state_under(&state, home);
    state.bind_runtime_checkpoint(&runtime);
    state.ensure_dirs()?;
    runtime.ensure_dirs()?;
    Ok(state)
}

pub(super) fn epoch() -> Timestamp {
    Timestamp::from_second(1_750_000_000).expect("fixed test epoch is valid")
}

pub(super) fn ago(secs: i64) -> Timestamp {
    Timestamp::from_second(epoch().as_second() - secs).expect("offset from the test epoch is valid")
}

pub(super) fn workspace() -> WorkspaceId {
    WorkspaceId::from_project_root(Path::new("/tmp/x"))
}

pub(super) fn room(agents: Vec<AgentState>) -> SidebarSnapshot {
    SidebarSnapshot::build_with_agents(workspace(), agents, epoch())
}

pub(super) fn room_with_agent_panes(agents: Vec<AgentState>) -> SidebarSnapshot {
    room_with_agent_panes_and_capacities(agents, std::collections::BTreeMap::new())
}

pub(super) fn room_with_agent_panes_and_capacities(
    mut agents: Vec<AgentState>,
    provider_capacities: std::collections::BTreeMap<crate::ids::LoginKey, ProviderCapacity>,
) -> SidebarSnapshot {
    let mut panes = Vec::new();
    for (idx, agent) in agents.iter_mut().enumerate() {
        if agent.is_provider_subagent() {
            continue;
        }
        let mut pane = agent.pane.clone().unwrap_or_else(|| {
            let raw = format!("%agent-{idx}");
            pane(
                &raw,
                agent.kind.as_str(),
                agent.worktree_path.as_deref().unwrap_or("/repo/main"),
            )
        });
        if pane.command.is_none() {
            pane.command = Some(agent.kind.as_str().to_owned());
        }
        if pane.cwd.is_none() {
            pane.cwd = Some(
                agent
                    .worktree_path
                    .as_deref()
                    .unwrap_or("/repo/main")
                    .to_owned(),
            );
        }
        agent.pane = Some(pane.clone());
        panes.push(pane);
    }
    list_agent_checkouts(SidebarSnapshot::build_with_agents(
        workspace(),
        agents,
        epoch(),
    ))
    .with_live_panes_and_provider_capacities(panes, &provider_capacities)
}

pub(super) fn list_agent_checkouts(snapshot: SidebarSnapshot) -> SidebarSnapshot {
    let roots = snapshot
        .agents
        .iter()
        .filter_map(|agent| agent.worktree_path.as_deref())
        .map(std::path::PathBuf::from)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    snapshot.with_worktree_roots(roots, std::collections::BTreeMap::new())
}

pub(super) fn provider_capacity(
    kind: &str,
    windows: Vec<RateLimitWindow>,
) -> std::collections::BTreeMap<crate::ids::LoginKey, ProviderCapacity> {
    let mut capacities = std::collections::BTreeMap::new();
    capacities.insert(
        crate::ids::LoginKey::default_for(AgentKind::new_unchecked(kind)),
        ProviderCapacity::from_windows(windows),
    );
    capacities
}

pub(super) fn rows(snapshot: &SidebarSnapshot) -> Vec<&SidebarRow> {
    snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .collect()
}

pub(super) fn row<'a>(snapshot: &'a SidebarSnapshot, id: &str) -> &'a SidebarRow {
    rows(snapshot)
        .into_iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("row {id} present in {:?}", rows(snapshot)))
}

pub(super) fn rollup_agent<'a>(snapshot: &'a SidebarSnapshot, id: &str) -> &'a AgentState {
    snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == id)
        .unwrap_or_else(|| panic!("agent {id} in rollup"))
}

pub(super) fn agent(kind: &str, id: &str, status: AgentStatus, recency_rank: i64) -> AgentState {
    let offset_ms = (100_000 - recency_rank).max(0) as u64;
    let timestamp = epoch() - std::time::Duration::from_millis(offset_ms);
    AgentState {
        status,
        waiting_since: (status == AgentStatus::Waiting).then_some(timestamp),
        open_ask: None,
        ..crate::testkit::agent_state(kind, id, timestamp)
    }
}

pub(super) trait AgentStateFx: Sized {
    fn in_pane(self, raw: &str) -> Self;
    fn parked(self) -> Self;
    fn worktree(self, path: &str) -> Self;
    fn branch(self, branch: &str) -> Self;
    fn active_ago(self, secs: i64) -> Self;
    fn turn_started_ago(self, secs: i64) -> Self;
    fn limits(self, windows: Vec<RateLimitWindow>) -> Self;
    fn turn_error(self, secs_ago: i64, label: &str) -> Self;
    fn turn_error_class(self, secs_ago: i64, label: &str, class: TurnErrorClass) -> Self;
    fn paused_turn_error(self, secs_ago: i64, label: &str) -> Self;
    fn spend_limit_turn_error(self, secs_ago: i64, label: &str) -> Self;
    fn overloaded_turn_error(self, secs_ago: i64, label: &str) -> Self;
    fn settle(self, secs_ago: i64, outcome: TurnSettleOutcome) -> Self;
    fn compacting_ago(self, secs: i64) -> Self;
}

impl AgentStateFx for AgentState {
    fn in_pane(mut self, raw: &str) -> Self {
        self.pane = Some(PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, raw)));
        self
    }

    fn parked(mut self) -> Self {
        self.phase = lifecycle::TurnPhase::Parked;
        self
    }

    fn worktree(mut self, path: &str) -> Self {
        self.worktree_path = Some(path.to_owned());
        self
    }

    fn branch(mut self, branch: &str) -> Self {
        self.worktree_branch = Some(branch.to_owned());
        self
    }

    fn active_ago(mut self, secs: i64) -> Self {
        let at = Timestamp::from_second(epoch().as_second() - secs).unwrap();
        self.last_activity = at;
        self.last_seen = at;
        if self.status == AgentStatus::Waiting {
            self.waiting_since = Some(at);
        }
        self
    }

    fn turn_started_ago(mut self, secs: i64) -> Self {
        self.turn_started_at = Some(ago(secs));
        self
    }

    fn limits(mut self, windows: Vec<RateLimitWindow>) -> Self {
        self.context.get_or_insert_with(bare_context).rate_limits =
            Some(AgentRateLimits { windows });
        self
    }

    fn turn_error(mut self, secs_ago: i64, label: &str) -> Self {
        self.context.get_or_insert_with(bare_context).turn_error = Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::Failed,
            at: epoch() - std::time::Duration::from_secs(secs_ago as u64),
            label: Some(label.to_owned()),
            refill_at: None,
        });
        self
    }

    fn turn_error_class(mut self, secs_ago: i64, label: &str, class: TurnErrorClass) -> Self {
        self.context.get_or_insert_with(bare_context).turn_error = Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class,
            at: epoch() - std::time::Duration::from_secs(secs_ago as u64),
            label: Some(label.to_owned()),
            refill_at: None,
        });
        self
    }

    fn paused_turn_error(self, secs_ago: i64, label: &str) -> Self {
        self.turn_error_class(secs_ago, label, TurnErrorClass::PausedRateLimit)
    }

    fn spend_limit_turn_error(self, secs_ago: i64, label: &str) -> Self {
        self.turn_error_class(secs_ago, label, TurnErrorClass::PausedSpendLimit)
    }

    fn overloaded_turn_error(self, secs_ago: i64, label: &str) -> Self {
        self.turn_error_class(secs_ago, label, TurnErrorClass::PausedOverloaded)
    }

    fn settle(mut self, secs_ago: i64, outcome: TurnSettleOutcome) -> Self {
        self.context.get_or_insert_with(bare_context).settle = Some(TurnSettle::new(
            epoch() - std::time::Duration::from_secs(secs_ago as u64),
            outcome,
        ));
        self
    }

    fn compacting_ago(mut self, secs: i64) -> Self {
        self.compacting_since = Some(epoch() - std::time::Duration::from_secs(secs as u64));
        self
    }
}

pub(super) fn bare_context() -> AgentContext {
    AgentContext::new("claude", epoch())
}

pub(super) fn window(used: u8, resets_in_secs: i64) -> RateLimitWindow {
    let resets_at = Timestamp::from_second(epoch().as_second() + resets_in_secs).unwrap();
    RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(resets_at),
        duration_mins: Some(300),
        ..Default::default()
    }
}

pub(super) fn pane(raw: &str, command: &str, cwd: &str) -> PaneRef {
    PaneRef {
        pane_id: PaneId::from_parts(MuxName::Tmux, raw),
        session_name: "rimz-test".to_owned(),
        view_id: Some("@0".to_owned()),
        view_kind: Some(crate::ids::ViewKind::Window),
        view_name: None,
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some(cwd.to_owned()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

pub(super) fn agent_in(id: &str, path: &str, status: AgentStatus, rank: i64) -> AgentState {
    agent("claude", id, status, rank).worktree(path)
}

pub(super) fn lifecycle_at(
    workspace: &WorkspaceId,
    source: &str,
    event_name: &str,
    agent_id: &str,
    signal: lifecycle::LifecycleSignal,
) -> EventEnvelope {
    let observation = AgentLifecycleObservation::new(Some(agent_id.into()), signal);
    EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        source,
        event_name,
        &observation,
    )
}

pub(super) fn sorted_value(mut agents: Vec<AgentState>) -> serde_json::Value {
    agents.sort_by_key(|a| (a.kind.clone(), a.agent_id.clone()));
    serde_json::to_value(agents).unwrap()
}

pub(super) fn open_raised_ask(brief: &str, at: Timestamp) -> crate::agents::state::RaisedAsk {
    crate::agents::state::RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: crate::agents::state::RaisedAskState::Open,
        raised_at: at,
        basis_at: at,
        opened_at: Some(at),
        raised_by: None,
        text: None,
        brief: Some(brief.to_owned()),
    }
}

pub(super) fn child_state(
    parent: &str,
    id: &str,
    status: AgentStatus,
    secs_ago: i64,
) -> AgentState {
    let mut child = agent("claude", id, status, 0);
    child.parent_agent_id = Some(parent.into());
    child.task = Some("Explore".to_owned());
    child.active_ago(secs_ago)
}
