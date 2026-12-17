use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentState, AskKind, OpenAsk, PermissionMode};
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::ids::{AgentKind, AgentSessionId, AskId, MuxClientId, PaneId, WorkspaceId};
use crate::pane::ClientPaneView;
use crate::store::snapshot::SidebarSnapshot;
use crate::{RuntimePaths, StatePaths};

const RESPAWN_THROTTLE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
struct FireRecord {
    ask_id: AskId,
    fired_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoApproveRequest {
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub pane_id: PaneId,
    pub label: String,
    pub ask_id: AskId,
    pub ask_since: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounted_viewers: Option<BTreeSet<MuxClientId>>,
}

fn clock_is_due(clock_start: Timestamp, now: Timestamp, delay: Duration) -> bool {
    let elapsed = now.duration_since(clock_start);
    !elapsed.is_negative() && elapsed.unsigned_abs() >= delay
}

/// The open native blocking permission ask RimZ may confirm for `agent`, at
/// any age. Uses [`AgentState::actionable_blocking_ask`] (matching
/// [`AgentState::actionable_asks`]) so a row whose turn ended or whose ask
/// settled is never selected. Never matches raised asks (`raised_ask`), async
/// asks (`ask_queue`), questions, plan approvals, provider subagents, ended or
/// hibernated rows, non-`AutoApprove` modes, ineligible adapters, or prompts
/// whose hook did not report granted `auto` permission mode (so a provider
/// Manual fallback stays manual).
pub fn eligible_permission_ask(agent: &AgentState) -> Option<&OpenAsk> {
    if agent.ended_at.is_some()
        || agent.is_provider_subagent()
        || agent.hibernation.is_some()
        || agent.mode != Some(PermissionMode::AutoApprove)
    {
        return None;
    }
    let eligible = crate::agents::find_definition(agent.kind.as_str())
        .is_some_and(|adapter| adapter.spec().launch.permission.auto_approve_eligible());
    if !eligible {
        return None;
    }
    let ask = agent.actionable_blocking_ask()?;
    (ask.kind == AskKind::Permission && ask.granted_mode == Some(PermissionMode::Auto))
        .then_some(ask)
}

pub fn due_permission_ask(
    agent: &AgentState,
    clock_floor: Option<Timestamp>,
    now: Timestamp,
    delay: Duration,
) -> Option<&OpenAsk> {
    eligible_permission_ask(agent).filter(|ask| {
        let start = clock_floor.map_or(ask.since, |floor| ask.since.max(floor));
        clock_is_due(start, now, delay)
    })
}

fn spawn_auto_approve(runtime: &RuntimePaths, request: &AutoApproveRequest) -> bool {
    let args = crate::child_process::agent_helper_argv("auto-approve", request);
    if let Err(error) =
        crate::child_process::spawn_detached_rimz(runtime, args, "agent-auto-approve")
    {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            tags.operation = "auto_approve.spawn",
            %error,
            "sidebar: failed to spawn auto-approve helper",
        );
        return false;
    }
    true
}

#[derive(Default)]
struct ClientViewTracker {
    at_ms: Option<u64>,
    views: BTreeSet<ClientPaneView>,
}

impl ClientViewTracker {
    fn observe(&mut self, views: &[ClientPaneView], at_ms: u64) -> Vec<PaneId> {
        if self.at_ms.is_some_and(|prev| at_ms <= prev) {
            return Vec::new();
        }
        let next: BTreeSet<_> = views.iter().cloned().collect();
        let changed = self
            .views
            .symmetric_difference(&next)
            .map(|view| view.pane_id.clone())
            .collect();
        self.at_ms = Some(at_ms);
        self.views = next;
        changed
    }

    fn viewers_on(&self, pane_id: &PaneId) -> Option<BTreeSet<MuxClientId>> {
        self.at_ms?;
        Some(
            self.views
                .iter()
                .filter(|view| view.pane_id == *pane_id)
                .map(|view| view.client_id.clone())
                .collect(),
        )
    }

    fn has_pane(&self, pane_id: &PaneId) -> bool {
        self.views.iter().any(|view| view.pane_id == *pane_id)
    }
}

pub(crate) struct AutoApprover {
    observed_since: Timestamp,
    client_views: ClientViewTracker,
    seen_ms: HashMap<PaneId, u64>,
    /// Open eligible asks with a settled durable claim in
    /// `records/auto-approve.json`; pruned to open eligible asks on every pass.
    claimed: HashSet<AskId>,
    restarted_at: HashMap<AskId, Timestamp>,
    spawn: Box<dyn FnMut(&AutoApproveRequest) -> bool + Send>,
}

impl AutoApprover {
    pub(crate) fn new(runtime: &RuntimePaths, observed_since: Timestamp) -> Self {
        let runtime = runtime.clone();
        Self::with_spawner(observed_since, move |request| {
            spawn_auto_approve(&runtime, request)
        })
    }

    /// An approver that hands each request to `spawn`, which returns whether
    /// the request was handed off.
    pub(crate) fn with_spawner(
        observed_since: Timestamp,
        spawn: impl FnMut(&AutoApproveRequest) -> bool + Send + 'static,
    ) -> Self {
        Self {
            observed_since,
            client_views: ClientViewTracker::default(),
            seen_ms: HashMap::new(),
            claimed: HashSet::new(),
            restarted_at: HashMap::new(),
            spawn: Box::new(spawn),
        }
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn set_observed_since(&mut self, observed_since: Timestamp) {
        self.observed_since = observed_since;
    }

    pub(crate) fn saw(&mut self, pane: &PaneId, at_ms: u64) {
        match self.seen_ms.get_mut(pane) {
            Some(seen) => *seen = (*seen).max(at_ms),
            None => {
                self.seen_ms.insert(pane.clone(), at_ms);
            }
        }
    }

    pub(crate) fn observe_client_views(&mut self, views: &[ClientPaneView], at_ms: u64) {
        for pane in self.client_views.observe(views, at_ms) {
            self.saw(&pane, at_ms);
        }
    }

    pub(crate) fn run(
        &mut self,
        snapshot: &SidebarSnapshot,
        state_paths: &StatePaths,
        runtime: &RuntimePaths,
        now: Timestamp,
        delay: Duration,
    ) {
        if snapshot.panes_produced_at_ms.is_some() {
            self.seen_ms.retain(|pane, _| {
                self.client_views.has_pane(pane)
                    || snapshot
                        .agent_panes
                        .iter()
                        .any(|bound| bound.pane_id == *pane)
            });
        }
        let open_eligible: HashSet<&AskId> = snapshot
            .agents
            .iter()
            .filter_map(eligible_permission_ask)
            .map(|ask| &ask.id)
            .collect();
        self.claimed.retain(|ask_id| open_eligible.contains(ask_id));
        self.restarted_at
            .retain(|ask_id, _| open_eligible.contains(ask_id));

        let mut candidates = Vec::new();
        for agent in snapshot.agents.iter() {
            let Some(ask) = eligible_permission_ask(agent) else {
                continue;
            };
            if self.claimed.contains(&ask.id) {
                continue;
            }
            let Some(pane_id) = snapshot.live_agent_pane(&agent.kind, &agent.agent_id) else {
                continue;
            };
            if let Some(&at_ms) = self.seen_ms.get(&pane_id) {
                let seen_ts = crate::utils::time::timestamp_from_unix_ms(at_ms);
                if seen_ts >= ask.since {
                    self.restarted_at
                        .entry(ask.id.clone())
                        .and_modify(|floor| *floor = (*floor).max(seen_ts))
                        .or_insert(seen_ts);
                }
            }
            let mut clock_start = ask.since.max(self.observed_since);
            if let Some(&floor) = self.restarted_at.get(&ask.id) {
                clock_start = clock_start.max(floor);
            }
            if !clock_is_due(clock_start, now, delay) {
                continue;
            }
            candidates.push((agent, ask, pane_id, clock_start));
        }
        if candidates.is_empty() {
            return;
        }
        let state = match crate::store::auto_approve::read_strict(state_paths) {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(
                    workspace = %runtime.workspace_id,
                    %error,
                    "sidebar: skipping auto-approve pass on unreadable claim store",
                );
                return;
            }
        };
        let mut claimed_now = HashSet::with_capacity(state.claims.len());
        for claim in &state.claims {
            claimed_now.insert(&claim.ask_id);
            if !claim.provisional && open_eligible.contains(&claim.ask_id) {
                self.claimed.insert(claim.ask_id.clone());
            }
        }
        for (ask_id, &floor) in &state.restarts {
            if open_eligible.contains(ask_id) {
                self.restarted_at
                    .entry(ask_id.clone())
                    .and_modify(|prev| *prev = (*prev).max(floor))
                    .or_insert(floor);
            }
        }
        let mut peers = None;
        for (agent, ask, pane_id, mut clock_start) in candidates {
            if claimed_now.contains(&ask.id) {
                continue;
            }
            if let Some(&floor) = state.restarts.get(&ask.id) {
                clock_start = clock_start.max(floor);
                if !clock_is_due(clock_start, now, delay) {
                    continue;
                }
            }
            let path = runtime.live_path("auto-approve").join(format!(
                "{}.json",
                crate::store::sidecar::digest(agent.kind.as_str(), agent.agent_id.as_str())
            ));
            let record = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<FireRecord>(&bytes).ok());
            if record.is_some_and(|record| {
                record.ask_id == ask.id
                    && now.duration_since(record.fired_at).as_secs()
                        < RESPAWN_THROTTLE.as_secs() as i64
            }) {
                continue;
            }
            let peers = peers.get_or_insert_with(|| crate::address::addressable_agents(snapshot));
            let accounted_viewers = self.client_views.viewers_on(&pane_id);
            let request = AutoApproveRequest {
                workspace_id: runtime.workspace_id.clone(),
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                pane_id,
                label: crate::address::agent_handle(agent, peers, false),
                ask_id: ask.id.clone(),
                ask_since: ask.since,
                accounted_viewers,
            };
            if !(self.spawn)(&request) {
                continue;
            }
            let _ = write_temp_then_rename_cache(
                &path,
                &FireRecord {
                    ask_id: ask.id.clone(),
                    fired_at: now,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests;
