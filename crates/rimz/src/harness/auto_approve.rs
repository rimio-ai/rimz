//! The room host's pass over `auto-approve` agents' permission asks: an ask a client had
//! focused while it was open is left to the user for good, and any other is confirmed once
//! after a fixed delay.
//!
//! Read-only on the store: durable once-marks, focus/typing checks, pane
//! writes, transcript answers, and assist records belong to the detached
//! `rimz agents auto-approve` helper outside the sidebar import graph.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentState, AskKind, OpenAsk, PermissionMode};
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::ids::{AgentKind, AgentSessionId, AskId, PaneId, WorkspaceId};
use crate::store::snapshot::SidebarSnapshot;
use crate::{RuntimePaths, StatePaths};

/// How long a native permission ask stays open before RimZ confirms it once. It
/// outlasts Claude's own 2-minute auto-deny countdown, so Claude refuses an
/// unattended safety-check prompt before RimZ would press it (observed on
/// Claude Code 2.1.339); what remains is a prompt with no countdown, such as a
/// `permissions.ask` rule match.
const AUTO_APPROVE_DELAY: Duration = Duration::from_secs(5 * 60);

// A helper that declined for a transient reason (unreadable focus or typing,
// or pending hook ingress) released its claim: the throttle paces its retry,
// while the durable once mark prevents double-pressing an ask.
const RESPAWN_THROTTLE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
struct FireRecord {
    ask_id: AskId,
    fired_at: Timestamp,
}

/// What the helper does with the ask it claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoApproveReason {
    /// A client had the agent's pane focused while the ask was open, or the
    /// ask opened before this host started observing: the claim stands and no
    /// keys are sent, so the ask stays the user's.
    Seen,
    /// The ask opened after observation began and outlived
    /// `AUTO_APPROVE_DELAY` unseen: confirm it once.
    Due,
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
    pub reason: AutoApproveReason,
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

/// [`eligible_permission_ask`] once it has been open for `AUTO_APPROVE_DELAY`
/// at `now`.
pub fn due_permission_ask(agent: &AgentState, now: Timestamp) -> Option<&OpenAsk> {
    eligible_permission_ask(agent).filter(|ask| now >= ask.since + AUTO_APPROVE_DELAY)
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

/// The room host's auto-approve pass, with its memory of when observation
/// began, when a client last had each pane focused, and which open asks are
/// already durably settled in `records/auto-approve.json`. The memory lives in
/// the host alone: what it decides becomes durable through the helper's claim,
/// and any ask opened before `observed_since` is left to the user rather than
/// sent `Due`.
pub(crate) struct AutoApprover {
    observed_since: Timestamp,
    seen_ms: HashMap<PaneId, u64>,
    claimed: HashSet<AskId>,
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
            seen_ms: HashMap::new(),
            claimed: HashSet::new(),
            spawn: Box::new(spawn),
        }
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn set_observed_since(&mut self, observed_since: Timestamp) {
        self.observed_since = observed_since;
    }

    /// Records that a client had `pane` focused at `at_ms` (Unix milliseconds).
    pub(crate) fn saw(&mut self, pane: &PaneId, at_ms: u64) {
        // Look up before cloning: every final fold reports the same viewed panes.
        match self.seen_ms.get_mut(pane) {
            Some(seen) => *seen = (*seen).max(at_ms),
            None => {
                self.seen_ms.insert(pane.clone(), at_ms);
            }
        }
    }

    /// Spawns the helper for each bound, unclaimed eligible ask: to hold it
    /// when a client had its pane focused at or after it opened or when it
    /// opened before observation began, at any age, and otherwise to confirm
    /// it once it is due.
    pub(crate) fn run(
        &mut self,
        snapshot: &SidebarSnapshot,
        state_paths: &StatePaths,
        runtime: &RuntimePaths,
        now: Timestamp,
    ) {
        // Only bound agent panes can hold an ask; a frameless fold binds none.
        if snapshot.panes_produced_at_ms.is_some() {
            self.seen_ms.retain(|pane, _| {
                snapshot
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
        let candidates: Vec<_> = snapshot
            .agents
            .iter()
            .filter_map(|agent| {
                let ask = eligible_permission_ask(agent)?;
                if self.claimed.contains(&ask.id) {
                    return None;
                }
                let pane_id = snapshot.live_agent_pane(&agent.kind, &agent.agent_id)?;
                let seen = self.seen_ms.get(&pane_id).is_some_and(|&at_ms| {
                    i64::try_from(at_ms).is_ok_and(|at_ms| at_ms >= ask.since.as_millisecond())
                });
                let reason = if seen || ask.since < self.observed_since {
                    AutoApproveReason::Seen
                } else if now >= ask.since + AUTO_APPROVE_DELAY {
                    AutoApproveReason::Due
                } else {
                    return None;
                };
                Some((agent, ask, pane_id, reason))
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        let claims = match crate::store::auto_approve::read_strict(state_paths) {
            Ok(claims) => claims,
            Err(error) => {
                tracing::warn!(
                    workspace = %runtime.workspace_id,
                    %error,
                    "sidebar: skipping auto-approve pass on unreadable claim store",
                );
                return;
            }
        };
        let mut claimed_now = HashSet::with_capacity(claims.len());
        for claim in &claims {
            claimed_now.insert(&claim.ask_id);
            if !claim.provisional && open_eligible.contains(&claim.ask_id) {
                self.claimed.insert(claim.ask_id.clone());
            }
        }
        let mut peers = None;
        for (agent, ask, pane_id, reason) in candidates {
            if claimed_now.contains(&ask.id) {
                continue;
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
            let request = AutoApproveRequest {
                workspace_id: runtime.workspace_id.clone(),
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                pane_id,
                label: crate::address::agent_handle(agent, peers, false),
                ask_id: ask.id.clone(),
                ask_since: ask.since,
                reason,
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
