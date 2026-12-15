//! Hibernation admission, read-only selection, pacing, and record projection.
//! Detached freeze, reclaim, and unload writes live in the helper module; the exec wrapper stays
//! live.

use crate::config::HibernateConfig;
use crate::ids::WorkspaceId;
use std::path::{Path, PathBuf};

use super::cache_keepalive::SeatPolicy;
use crate::agents::AgentState;
use crate::config::{MachineConfig, RemoteControlConfig};
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::proc::cgroup::ScopePath;
use crate::{Store, store::StoreErr};

const FOCUS_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
const TRANSIENT_BACKOFF_INITIAL: std::time::Duration = std::time::Duration::from_secs(60);
const TRANSIENT_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(15 * 60);
pub(super) const BATCH_LOCK_NAME: &str = "hibernate-batch.lock";

mod execute;
#[cfg(all(test, target_os = "linux"))]
pub(in crate::harness) use execute::session_persistence_hold_from_argv;
pub use execute::{
    EnteredStage, HibernateOutcome, HibernateTarget, RequestedStage, claim_unload_assist,
    hibernate_agent, publish_unloaded_if_unloading, run_batch,
};
mod wake;
pub(crate) use crate::proc::cgroup::scope_prefix;
pub use wake::{
    ClosingWithdrawal, ReconcileReport, RefaultHelperRequest, Thawed, Woken, reconcile,
    reconcile_at, sample_wake_refault, thaw_pane, thaw_pane_at, wake_pane, wake_pane_at,
    wake_request,
};
pub(super) use wake::{reconcile_keeping_unloaded_at, withdraw_dead_unloaded_at};
pub(crate) use wake::{thaw_pane_in, wake_swap_pane};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProducerAction {
    Swap(SwapAction),
    Unload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwapAction {
    Freeze,
    Deepen { step: u32 },
}

enum CachedVerdicts<'a> {
    Lazy(std::cell::OnceCell<Verdicts>),
    Borrowed(&'a Verdicts),
}

pub(super) struct RuntimeReads<'a> {
    runtime: &'a crate::RuntimePaths,
    paths: Option<&'a crate::StatePaths>,
    pane_session_name: Option<&'a str>,
    resolved_session_name: std::cell::OnceCell<Option<String>>,
    focus_anchor: std::cell::OnceCell<Option<crate::mux::focus_anchor::FocusAnchor>>,
    workspace_wake_stamp: std::cell::OnceCell<Option<WakeStamp>>,
    focus_trail: std::cell::OnceCell<FocusTrail>,
    unload_wake_dir_exists: std::cell::OnceCell<bool>,
    verdicts: CachedVerdicts<'a>,
}

impl<'a> RuntimeReads<'a> {
    pub(super) fn new(runtime: &'a crate::RuntimePaths) -> Self {
        Self {
            runtime,
            paths: None,
            pane_session_name: None,
            resolved_session_name: std::cell::OnceCell::new(),
            focus_anchor: std::cell::OnceCell::new(),
            workspace_wake_stamp: std::cell::OnceCell::new(),
            focus_trail: std::cell::OnceCell::new(),
            unload_wake_dir_exists: std::cell::OnceCell::new(),
            verdicts: CachedVerdicts::Lazy(std::cell::OnceCell::new()),
        }
    }

    pub(super) fn with_session(
        mut self,
        pane_session_name: Option<&'a str>,
        paths: Option<&'a crate::StatePaths>,
    ) -> Self {
        self.pane_session_name = pane_session_name;
        self.paths = paths;
        self
    }

    pub(super) fn with_verdicts(runtime: &'a crate::RuntimePaths, verdicts: &'a Verdicts) -> Self {
        Self {
            verdicts: CachedVerdicts::Borrowed(verdicts),
            ..Self::new(runtime)
        }
    }

    fn with_focus_trail(runtime: &'a crate::RuntimePaths, trail: FocusTrail) -> Self {
        Self {
            focus_trail: std::cell::OnceCell::from(trail),
            ..Self::new(runtime)
        }
    }

    fn runtime(&self) -> &'a crate::RuntimePaths {
        self.runtime
    }

    fn verdicts(&self) -> &Verdicts {
        match &self.verdicts {
            CachedVerdicts::Lazy(cell) => cell.get_or_init(|| read_verdicts(self.runtime)),
            CachedVerdicts::Borrowed(verdicts) => verdicts,
        }
    }

    pub(super) fn verdict(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
    ) -> Option<&VerdictRecord> {
        self.verdicts().get(kind, agent_id)
    }

    fn focus_anchor(&self) -> Option<&crate::mux::focus_anchor::FocusAnchor> {
        self.focus_anchor
            .get_or_init(|| crate::mux::focus_anchor::load(self.runtime))
            .as_ref()
    }

    fn session_name(&self) -> Option<&str> {
        if let Some(session) = self.pane_session_name.filter(|session| !session.is_empty()) {
            return Some(session);
        }
        self.resolved_session_name
            .get_or_init(|| {
                let paths = self.paths?;
                crate::workspace::record::read_optional(&paths.workspace_record)
                    .ok()
                    .flatten()
                    .map(|record| record.session_name)
                    .filter(|session| !session.is_empty())
            })
            .as_deref()
    }

    fn pane_focus_anchor_active(&self, pane: &PaneId) -> bool {
        self.focus_anchor().is_some_and(|anchor| {
            &anchor.pane_id == pane
                && anchor.is_fresh_at(crate::utils::time::unix_now_ms())
                && self
                    .session_name()
                    .is_none_or(|session| anchor.session_name == session)
        })
    }

    fn workspace_wake_stamp(&self) -> Option<&WakeStamp> {
        self.workspace_wake_stamp
            .get_or_init(|| read_wake_stamp(self.runtime, None))
            .as_ref()
    }

    fn focus_trail(&self) -> &FocusTrail {
        self.focus_trail
            .get_or_init(|| read_focus_trail(self.runtime))
    }

    fn active_unload_wake_pending(
        &self,
        pane: &PaneId,
        agent: Option<&AgentState>,
        now: jiff::Timestamp,
    ) -> Option<UnloadWakePending> {
        if !*self
            .unload_wake_dir_exists
            .get_or_init(|| unload_wake_pending_dir(self.runtime).is_dir())
        {
            return None;
        }
        active_unload_wake_pending(self.runtime, pane, agent, now)
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_agent_action(
    agent: &AgentState,
    peers: &[AgentState],
    entry: Option<&crate::store::hibernate::Entry>,
    pane_id: &PaneId,
    focused: bool,
    policy: &Policy,
    admission: &Admission,
    reads: &RuntimeReads<'_>,
    identity: &StructuralIdentity,
    now: jiff::Timestamp,
) -> Option<ProducerAction> {
    if entry.is_some_and(|entry| entry.stage().is_unload() || entry.is_stripped_unload()) {
        return None;
    }
    if reads
        .active_unload_wake_pending(pane_id, Some(agent), now)
        .is_some()
    {
        return None;
    }
    let verdict = reads.verdict(&agent.kind, &agent.agent_id);
    let agent_rested_at = rested_at(agent);
    if admission.unload_available
        && let Some(unload_after) = policy.unload_after
        && unload_cheap_eligible(agent)
        && !verdict.is_some_and(|record| {
            record.suppresses(StageSlot::Unload, identity, agent_rested_at, now)
        })
        && common_holds(
            reads,
            agent,
            peers,
            Some(pane_id),
            focused,
            policy,
            now,
            Some(unload_after),
        )
        .is_none()
    {
        return Some(ProducerAction::Unload);
    }
    plan_swap_action_with(
        agent, peers, entry, pane_id, focused, policy, admission, reads, verdict, identity, now,
    )
    .map(ProducerAction::Swap)
}

#[allow(clippy::too_many_arguments)]
fn plan_swap_action(
    agent: &AgentState,
    peers: &[AgentState],
    entry: Option<&crate::store::hibernate::Entry>,
    pane_id: &PaneId,
    focused: bool,
    policy: &Policy,
    admission: &Admission,
    reads: &RuntimeReads<'_>,
    identity: &StructuralIdentity,
    now: jiff::Timestamp,
) -> Option<SwapAction> {
    let verdict = reads.verdict(&agent.kind, &agent.agent_id);
    plan_swap_action_with(
        agent, peers, entry, pane_id, focused, policy, admission, reads, verdict, identity, now,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_swap_action_with(
    agent: &AgentState,
    peers: &[AgentState],
    entry: Option<&crate::store::hibernate::Entry>,
    pane_id: &PaneId,
    focused: bool,
    policy: &Policy,
    admission: &Admission,
    reads: &RuntimeReads<'_>,
    verdict: Option<&VerdictRecord>,
    identity: &StructuralIdentity,
    now: jiff::Timestamp,
) -> Option<SwapAction> {
    if !admission.available {
        return None;
    }
    let schedule = policy.swap_schedule?;
    let agent_rested_at = rested_at(agent);
    let swap_suppressed = verdict
        .and_then(|record| record.slot(StageSlot::Swap))
        .is_some_and(|swap| {
            entry.is_none_or(|entry| swap.recorded_at >= entry.frozen_at)
                && swap.suppresses(identity, agent_rested_at, now)
        });
    if swap_suppressed {
        return None;
    }
    if let Some(entry) = entry {
        return next_step(entry, schedule, now).map(|step| SwapAction::Deepen { step });
    }
    if common_holds(
        reads,
        agent,
        peers,
        Some(pane_id),
        focused,
        policy,
        now,
        Some(schedule.after),
    )
    .is_some()
    {
        return None;
    }
    Some(SwapAction::Freeze)
}

fn unload_cheap_eligible(agent: &AgentState) -> bool {
    !agent.agent_id.is_provisional()
        && agent.turn_ended_at.is_some()
        && !agent.is_child_session()
        && crate::agents::registry::session_resumable(agent.kind.as_str(), &agent.agent_id)
}

pub struct Policy {
    swap_schedule: Option<crate::config::Schedule>,
    unload_after: Option<std::time::Duration>,
    remote_control: RemoteControlConfig,
    harness: crate::config::HarnessConfig,
    keep_warm: SeatPolicy,
}

impl Policy {
    #[cfg(test)]
    fn new(
        config: &MachineConfig,
        keep_warm: &SeatPolicy,
    ) -> Result<Self, crate::config::HibernateScheduleErr> {
        let swap_schedule = config.agents.hibernate.swap_schedule()?;
        let unload_after = config.agents.hibernate.unload_after()?;
        Ok(Self {
            swap_schedule: Some(swap_schedule),
            unload_after,
            remote_control: config.remote_control.clone(),
            harness: config.harness.clone(),
            keep_warm: keep_warm.clone(),
        })
    }

    fn lenient(config: &MachineConfig, keep_warm: &SeatPolicy) -> Self {
        Self {
            swap_schedule: config.agents.hibernate.swap_schedule().ok(),
            unload_after: config.agents.hibernate.unload_after().ok().flatten(),
            remote_control: config.remote_control.clone(),
            harness: config.harness.clone(),
            keep_warm: keep_warm.clone(),
        }
    }

    fn any_configured(&self) -> bool {
        self.swap_schedule.is_some() || self.unload_after.is_some()
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub(super) enum BatchStage {
    Deepen,
    Freeze,
    Unload,
}

impl BatchStage {
    pub(super) fn slot(self) -> StageSlot {
        match self {
            Self::Deepen | Self::Freeze => StageSlot::Swap,
            Self::Unload => StageSlot::Unload,
        }
    }
}

impl From<ProducerAction> for BatchStage {
    fn from(action: ProducerAction) -> Self {
        match action {
            ProducerAction::Swap(SwapAction::Deepen { .. }) => Self::Deepen,
            ProducerAction::Swap(SwapAction::Freeze) => Self::Freeze,
            ProducerAction::Unload => Self::Unload,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct HibernateHelperRequest {
    pub(super) kind: AgentKind,
    pub(super) agent_id: AgentSessionId,
    pub(super) pane_id: PaneId,
    pub(super) root_pid: u32,
    pub(super) stage: BatchStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) planned_past: Option<jiff::Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HibernateBatchRequest {
    pub workspace_id: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) build_id: Option<String>,
    pub(super) requests: Vec<HibernateHelperRequest>,
}

impl HibernateBatchRequest {
    pub fn take_file(path: &Path) -> Result<Self, HibernateErr> {
        let bytes = std::fs::read(path);
        let _ = std::fs::remove_file(path);
        let bytes = bytes.map_err(|source| HibernateErr::RequestRead {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|source| HibernateErr::RequestParse {
            path: path.to_path_buf(),
            source,
        })
    }

    pub fn mux(&self) -> Option<crate::ids::MuxName> {
        self.requests.first().map(|request| request.pane_id.mux())
    }
}

fn batch_request_path(runtime: &crate::RuntimePaths) -> PathBuf {
    runtime
        .live_path("hibernate")
        .join(format!("batch-{}.json", uuid::Uuid::now_v7().simple()))
}

fn batch_helper_argv(request_file: &Path) -> Vec<std::ffi::OsString> {
    vec![
        std::ffi::OsString::from("agents"),
        std::ffi::OsString::from("hibernate"),
        std::ffi::OsString::from("--request-file"),
        request_file.as_os_str().to_os_string(),
    ]
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WakeHelperRequest {
    pub workspace_id: WorkspaceId,
    pub pane_id: PaneId,
    pub requested_at_ms: Option<u64>,
}

pub(crate) fn spawn_wake(runtime: &crate::RuntimePaths, pane: &PaneId, requested_at_ms: u64) {
    let request = WakeHelperRequest {
        workspace_id: runtime.workspace_id.clone(),
        pane_id: pane.clone(),
        requested_at_ms: Some(requested_at_ms),
    };
    let args = crate::child_process::agent_helper_argv("wake", &request);
    if let Err(error) = crate::child_process::spawn_detached_rimz(runtime, args, "agent-wake") {
        tracing::warn!(%error, %pane, "failed to spawn hibernation wake helper");
    }
}

pub(crate) fn wake_focused(
    runtime: &crate::RuntimePaths,
    event: &crate::wakeup::events::SidebarEvent,
) {
    if !matches!(
        event,
        crate::wakeup::events::SidebarEvent::FocusChanged { .. }
    ) {
        return;
    }
    let now = crate::utils::time::unix_now_ms();
    let Ok(paths) = crate::StatePaths::for_workspace(runtime.workspace_id.clone()) else {
        return;
    };
    let entries = crate::store::hibernate::read(&paths);
    wake_focused_with(runtime, event, &entries, now, |pane| {
        spawn_wake(runtime, pane, now)
    });
}

fn wake_focused_with(
    runtime: &crate::RuntimePaths,
    event: &crate::wakeup::events::SidebarEvent,
    entries: &[crate::store::hibernate::Entry],
    now: u64,
    mut spawn: impl FnMut(&PaneId),
) {
    let path = runtime.live_path("hibernate").join("wake.json");
    let mut pacing: std::collections::HashMap<PaneId, u64> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    for pane in focus_wake_targets(event, entries, &pacing, now) {
        pacing.insert(pane.clone(), now);
        if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &pacing) {
            tracing::debug!(%error, "failed to record wake pacing");
        }
        spawn(&pane);
    }
}

fn focus_wake_targets(
    event: &crate::wakeup::events::SidebarEvent,
    entries: &[crate::store::hibernate::Entry],
    pacing: &std::collections::HashMap<PaneId, u64>,
    now: u64,
) -> Vec<PaneId> {
    let crate::wakeup::events::SidebarEvent::FocusChanged { focused, .. } = event else {
        return Vec::new();
    };
    focused
        .iter()
        .filter(|pane| {
            entries.iter().any(|entry| &entry.pane_id == *pane)
                && pacing
                    .get(*pane)
                    .is_none_or(|last| now.saturating_sub(*last) >= 2_000)
        })
        .cloned()
        .collect()
}

#[derive(Clone, Debug)]
pub struct ScopeView {
    scope: Option<ScopePath>,
    provider_pid: u32,
    members: Vec<u32>,
    parents: std::collections::BTreeMap<u32, (String, u32)>,
    focused: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hold {
    Disabled,
    Ended,
    ProviderSubagent,
    AwaitingInput,
    BudgetPark,
    Compacting,
    Busy,
    Clock,
    WakeClock,
    Owed(super::owed::OwedWake),
    Message,
    OpenRun,
    KeepWarm,
    Focused,
    RemoteControl,
    NoScope,
    ScopeChanged,
    ForeignProcess { pid: u32, comm: String },
    AlreadyHibernating,
    NoWrapper,
    WrapperNudgeFailed,
    ProvisionalSession,
    NotResumable,
    NoCompletedTurn,
    LaunchedChild,
    SupervisedRun,
    SessionPersistenceDisabled { flag: String },
    ResumePreflight { reason: String },
}

impl Hold {
    /// Human-readable reason explaining why hibernation was refused.
    pub fn reason(&self) -> String {
        match self {
            Self::Disabled => "hibernation is disabled in configuration".into(),
            Self::Ended => "agent session has already ended".into(),
            Self::ProviderSubagent => "provider-managed subagents cannot be hibernated".into(),
            Self::AwaitingInput => "agent is waiting for input".into(),
            Self::BudgetPark => "agent is parked on its budget cap".into(),
            Self::Compacting => "agent is compacting its context".into(),
            Self::Busy => "agent is busy running a turn".into(),
            Self::Clock => "agent has not been idle long enough".into(),
            Self::WakeClock => "agent woke recently and is still within its wake grace".into(),
            Self::Owed(owed) => format!("agent has pending {} owed", owed.as_str()),
            Self::Message => "agent has queued or undelivered messages".into(),
            Self::OpenRun => "agent has an open supervised run".into(),
            Self::KeepWarm => "agent is held warm by cache-keepalive seat policy".into(),
            Self::Focused => "agent pane is currently focused".into(),
            Self::RemoteControl => "remote control is enabled for this agent".into(),
            Self::NoScope => {
                "agent is not running inside a delegated hibernation cgroup scope".into()
            }
            Self::ScopeChanged => {
                "agent cgroup scope or provider process changed before freeze".into()
            }
            Self::ForeignProcess { pid, comm } => {
                format!("unexpected process {comm} (pid {pid}) shares the agent cgroup scope")
            }
            Self::AlreadyHibernating => "agent is already hibernating".into(),
            Self::NoWrapper => "agent pane has no live rimz exec wrapper control socket".into(),
            Self::WrapperNudgeFailed => {
                "could not signal the rimz exec wrapper control socket".into()
            }
            Self::ProvisionalSession => "agent has not registered a provider session id yet".into(),
            Self::NotResumable => "agent provider does not support exact-id session resume".into(),
            Self::NoCompletedTurn => "agent has not completed a turn yet".into(),
            Self::LaunchedChild => "launched child subagents cannot be unloaded".into(),
            Self::SupervisedRun => "agent supervises a run and cannot be unloaded".into(),
            Self::SessionPersistenceDisabled { flag } => {
                format!("session persistence is disabled by launch flag `{flag}`")
            }
            Self::ResumePreflight { reason } => format!("resume preflight failed: {reason}"),
        }
    }
}

/// One swap-stage verdict composed from the holds the producer and the transaction apply, so
/// tests can pin their order through one call.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum Verdict {
    Hibernate { idle_secs: u64 },
    Deepen { step: u32, idle_secs: u64 },
    Hold(Hold),
}

#[cfg(test)]
fn decide(
    store: &Store,
    agent: &AgentState,
    config: &Policy,
    now: jiff::Timestamp,
    scope: &ScopeView,
) -> Result<Verdict, StoreErr> {
    let Some(schedule) = config.swap_schedule else {
        return Ok(Verdict::Hold(Hold::Disabled));
    };
    if let Some(entry) = crate::store::hibernate::read(store.paths())
        .iter()
        .find(|entry| entry.kind == agent.kind && entry.agent_id == agent.agent_id)
    {
        return Ok(next_step(entry, schedule, now).map_or(
            Verdict::Hold(Hold::AlreadyHibernating),
            |step| Verdict::Deepen {
                step,
                idle_secs: now.duration_since(rested_at(agent)).as_secs().max(0) as u64,
            },
        ));
    }
    let pane_id = agent.pane.as_ref().map(|pane| &pane.pane_id);
    if let Some(hold) = swap_holds(
        store,
        agent,
        pane_id,
        scope,
        config,
        now,
        Some(schedule.after),
    )? {
        return Ok(Verdict::Hold(hold));
    }
    Ok(Verdict::Hibernate {
        idle_secs: now.duration_since(rested_at(agent)).as_secs().max(0) as u64,
    })
}

pub(super) fn pane_focus_anchor_active(
    runtime: &crate::RuntimePaths,
    pane_session_name: Option<&str>,
    paths: Option<&crate::StatePaths>,
    pane: &PaneId,
) -> bool {
    RuntimeReads::new(runtime)
        .with_session(pane_session_name, paths)
        .pane_focus_anchor_active(pane)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn common_holds(
    reads: &RuntimeReads<'_>,
    agent: &AgentState,
    peers: &[AgentState],
    pane_id: Option<&PaneId>,
    focused: bool,
    policy: &Policy,
    now: jiff::Timestamp,
    clock: Option<std::time::Duration>,
) -> Option<Hold> {
    if let Err(hold) = super::idle_stop::resting(agent, now) {
        return Some(shared_hold(hold));
    }
    if let Some(pane) = pane_id
        && reads
            .active_unload_wake_pending(pane, Some(agent), now)
            .is_some()
    {
        return Some(Hold::WakeClock);
    }
    if let Some(after) = clock
        && now.duration_since(rested_at(agent)).as_nanos() < after.as_nanos() as i128
    {
        return Some(Hold::Clock);
    }
    if focused || pane_id.is_some_and(|pane| reads.pane_focus_anchor_active(pane)) {
        return Some(Hold::Focused);
    }
    if policy.remote_control.enabled_for(agent.kind.as_str()) {
        return Some(Hold::RemoteControl);
    }
    if policy
        .keep_warm
        .holding(agent, peers, &policy.harness, now)
        .is_some()
    {
        return Some(Hold::KeepWarm);
    }
    if let Some(after) = clock
        && wake_stamp_holds(reads, pane_id, after, now)
    {
        return Some(Hold::WakeClock);
    }
    None
}

pub(super) fn scope_holds(scope: &ScopeView) -> Option<Hold> {
    if scope.scope.is_none() || !scope.members.contains(&scope.provider_pid) {
        return Some(Hold::NoScope);
    }
    let mut ancestors = std::collections::BTreeSet::new();
    let mut pid = scope.provider_pid;
    while scope.members.contains(&pid) && ancestors.insert(pid) {
        let Some((_, parent)) = scope.parents.get(&pid) else {
            break;
        };
        pid = *parent;
    }
    for &member in &scope.members {
        if ancestors.contains(&member) {
            continue;
        }
        let mut pid = member;
        let mut visited = std::collections::BTreeSet::new();
        while pid != scope.provider_pid {
            if !visited.insert(pid) || !scope.parents.contains_key(&pid) {
                return Some(Hold::ForeignProcess {
                    pid: member,
                    comm: scope
                        .parents
                        .get(&member)
                        .map(|(comm, _)| comm.clone())
                        .unwrap_or_else(|| "unknown".into()),
                });
            }
            pid = scope.parents[&pid].1;
        }
    }
    None
}

pub(super) fn swap_holds(
    store: &Store,
    agent: &AgentState,
    pane_id: Option<&PaneId>,
    scope: &ScopeView,
    policy: &Policy,
    now: jiff::Timestamp,
    clock: Option<std::time::Duration>,
) -> Result<Option<Hold>, StoreErr> {
    let snapshot = store.snapshot_cached().ok();
    let reads = RuntimeReads::new(store.runtime_paths()).with_session(
        snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.pane_session_name.as_deref()),
        Some(store.paths()),
    );
    let peers = snapshot
        .as_ref()
        .map(|snapshot| snapshot.agents.as_slice())
        .unwrap_or(&[]);
    if let Some(hold) = common_holds(
        &reads,
        agent,
        peers,
        pane_id,
        scope.focused,
        policy,
        now,
        clock,
    ) {
        return Ok(Some(hold));
    }
    if let Some(hold) = scope_holds(scope) {
        return Ok(Some(hold));
    }
    let messages = store.list_messages()?;
    let runs = super::run::listing(store.paths())?;
    if let Some(hold) = super::idle_stop::debt(store, &messages, &runs, agent)? {
        return Ok(Some(shared_hold(hold)));
    }
    Ok(None)
}

fn next_step(
    entry: &crate::store::hibernate::Entry,
    schedule: crate::config::Schedule,
    now: jiff::Timestamp,
) -> Option<u32> {
    if entry.stage() != crate::store::hibernate::Stage::Swap {
        return None;
    }
    let step = entry.step.checked_add(1)?;
    (step <= schedule.final_step()
        && now.duration_since(entry.frozen_at).as_nanos() >= schedule.due(step).as_nanos() as i128)
        .then_some(step)
}

fn shared_hold(hold: super::idle_stop::Hold) -> Hold {
    use super::idle_stop::Hold as StopHold;
    match hold {
        StopHold::Ended => Hold::Ended,
        StopHold::ProviderSubagent => Hold::ProviderSubagent,
        StopHold::AwaitingInput => Hold::AwaitingInput,
        StopHold::BudgetPark => Hold::BudgetPark,
        StopHold::Compacting => Hold::Compacting,
        StopHold::Busy => Hold::Busy,
        StopHold::Clock => Hold::Clock,
        StopHold::Owed(owed) => Hold::Owed(owed),
        StopHold::Message => Hold::Message,
        StopHold::OpenRun => Hold::OpenRun,
        // Only resting/debt reach this conversion; neither evaluates stop-specific holds.
        StopHold::Board | StopHold::Tree => {
            unreachable!("stop-specific hold from shared rest/debt")
        }
    }
}

pub fn rested_at(agent: &AgentState) -> jiff::Timestamp {
    super::idle_stop::rested_since(agent, jiff::Timestamp::MIN)
}

fn scoped_provider(
    mut root_pid: u32,
    workspace: &WorkspaceId,
    provider: &dyn Fn(u32) -> Option<u32>,
    scope: &dyn Fn(u32) -> Option<ScopePath>,
    children: &dyn Fn(u32) -> Vec<u32>,
    cmdline: &dyn Fn(u32) -> Option<String>,
) -> Option<(u32, ScopePath)> {
    let prefix = scope_prefix(workspace);
    loop {
        let pid = provider(root_pid)?;
        if let Some(scope) = scope(pid).filter(|scope| {
            scope
                .as_path()
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        }) {
            return Some((pid, scope));
        }
        // Liveness also recognizes the exec wrapper, which stays outside this agent's
        // scope and may sit in another room's agent scope its mux server inherited.
        // Descend past it through proc::command::sole_agent_child, shared with the resume walk.
        let (child, _) = crate::proc::command::sole_agent_child(children(pid), cmdline)?;
        root_pid = child;
    }
}

impl ScopeView {
    pub fn probe(kind: &AgentKind, workspace: &WorkspaceId, root_pid: u32, focused: bool) -> Self {
        let (provider_pid, scope) = scoped_provider(
            root_pid,
            workspace,
            &|pid| {
                crate::proc::in_pane_agent_process_for_root(kind.as_str(), pid)
                    .map(|process| process.pid)
            },
            &crate::proc::cgroup::scope_of,
            &crate::proc::children,
            &crate::proc::cmdline,
        )
        .map_or((0, None), |(pid, scope)| (pid, Some(scope)));
        let members = scope
            .as_ref()
            .map(crate::proc::cgroup::procs)
            .unwrap_or_default();
        let mut parents = std::collections::BTreeMap::new();
        for &member in &members {
            let mut pid = member;
            while pid != 0 && !parents.contains_key(&pid) {
                let Some((comm, parent)) = crate::proc::comm_and_ppid(pid) else {
                    break;
                };
                parents.insert(pid, (comm, parent));
                if pid == provider_pid {
                    break;
                }
                pid = parent;
            }
        }
        Self {
            scope,
            provider_pid,
            members,
            parents,
            focused,
        }
    }
}

pub fn hibernate_idle_agents(
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    config: &MachineConfig,
    keep_warm: &SeatPolicy,
) {
    hibernate_idle_agents_with(
        snapshot,
        paths,
        runtime,
        config,
        keep_warm,
        crate::build_id::current(),
        |request_file| {
            let args = batch_helper_argv(request_file);
            match crate::child_process::spawn_detached_rimz(runtime, args, "agent-hibernate") {
                Ok(_) => true,
                Err(error) => {
                    tracing::debug!(%error, "failed to spawn hibernation helper");
                    false
                }
            }
        },
        |pane| spawn_wake(runtime, pane, crate::utils::time::unix_now_ms()),
    );
}

#[allow(clippy::too_many_arguments)]
fn hibernate_idle_agents_with(
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    config: &MachineConfig,
    keep_warm: &SeatPolicy,
    build_id: Option<&str>,
    mut spawn: impl FnMut(&Path) -> bool,
    wake: impl FnMut(&PaneId),
) {
    let focus_trail = update_focus_trail(runtime, snapshot.focused_pane.as_ref(), snapshot.now);
    let entries = crate::store::hibernate::read(paths);
    if let Some(pane) = &snapshot.focused_pane {
        let event = crate::wakeup::events::SidebarEvent::FocusChanged {
            focused: vec![pane.clone()],
            unfocused: vec![],
        };
        wake_focused_with(
            runtime,
            &event,
            &entries,
            snapshot.now.as_millisecond().max(0) as u64,
            wake,
        );
    }
    prune_stale_unload_wake_pending(
        runtime,
        &snapshot.agents,
        &snapshot.agent_panes,
        snapshot.now,
    );
    let admission = Admission::read(runtime);
    if !config.agents.hibernate.enabled() || !admission.any_available() {
        return;
    }
    let policy = Policy::lenient(config, keep_warm);
    if !policy.any_configured() {
        return;
    }
    let reads = RuntimeReads::with_focus_trail(runtime, focus_trail)
        .with_session(snapshot.pane_session_name.as_deref(), Some(paths));
    let mut entry_by_agent: std::collections::HashMap<
        (&AgentKind, &AgentSessionId),
        &crate::store::hibernate::Entry,
    > = std::collections::HashMap::with_capacity(entries.len());
    for entry in &entries {
        entry_by_agent
            .entry((&entry.kind, &entry.agent_id))
            .or_insert(entry);
    }
    let mut pane_by_agent: std::collections::HashMap<
        (&AgentKind, &AgentSessionId),
        &crate::store::snapshot::PaneAgent,
    > = std::collections::HashMap::with_capacity(snapshot.agent_panes.len());
    for pane in snapshot.agent_panes.iter() {
        if let Some(agent_id) = pane.agent_id.as_ref() {
            pane_by_agent.entry((&pane.kind, agent_id)).or_insert(pane);
        }
    }
    let mut due = Vec::new();
    for agent in snapshot.agents.iter() {
        let key = (&agent.kind, &agent.agent_id);
        let entry = entry_by_agent.get(&key).copied();
        let Some(pane) = pane_by_agent.get(&key).copied() else {
            continue;
        };
        let Some(root_pid) = pane.pane_pid else {
            continue;
        };
        let focused = snapshot.focused_pane.as_ref() == Some(&pane.pane_id);
        let identity = StructuralIdentity::from_agent(agent, &pane.pane_id, root_pid, build_id);
        let Some(action) = plan_agent_action(
            agent,
            &snapshot.agents,
            entry,
            &pane.pane_id,
            focused,
            &policy,
            &admission,
            &reads,
            &identity,
            snapshot.now,
        ) else {
            continue;
        };
        due.push((agent, pane, root_pid, BatchStage::from(action)));
    }
    if due.is_empty() {
        return;
    }
    match crate::disk::lock::WorkspaceLock::try_acquire(&paths.lock_path(BATCH_LOCK_NAME)) {
        Ok(Some(guard)) => drop(guard),
        Ok(None) => return,
        Err(error) => {
            tracing::debug!(%error, "failed to probe hibernation batch lock");
            return;
        }
    }
    let requests: Vec<HibernateHelperRequest> = due
        .into_iter()
        .map(|(agent, pane, root_pid, stage)| HibernateHelperRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.pane_id.clone(),
            root_pid,
            stage,
            planned_past: reads
                .verdict(&agent.kind, &agent.agent_id)
                .and_then(|record| record.slot(stage.slot()))
                .filter(|verdict| verdict.is_latch())
                .map(|verdict| verdict.recorded_at),
        })
        .collect();
    let batch = HibernateBatchRequest {
        workspace_id: runtime.workspace_id.clone(),
        build_id: build_id.map(str::to_owned),
        requests,
    };
    let request_path = batch_request_path(runtime);
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&request_path, &batch) {
        tracing::warn!(%error, "failed to publish hibernation batch request");
        return;
    }
    if !spawn(&request_path) {
        let _ = std::fs::remove_file(&request_path);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StageSlot {
    Swap,
    Unload,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct StructuralIdentity {
    pub(super) pane_id: PaneId,
    pub(super) pane_pid: u32,
    pub(super) epoch: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) owner_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) owner_process_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pane_process_start: Option<jiff::Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) build_id: Option<String>,
}

impl StructuralIdentity {
    pub(super) fn from_agent(
        agent: &AgentState,
        pane_id: &PaneId,
        pane_pid: u32,
        build_id: Option<&str>,
    ) -> Self {
        let owner = agent
            .runtime_owner
            .as_ref()
            .filter(|owner| owner.kind == crate::pane::RuntimeOwnerKind::Agent);
        Self {
            pane_id: pane_id.clone(),
            pane_pid,
            epoch: agent.epoch,
            owner_pid: owner.map(|owner| owner.pid),
            owner_process_start: owner.and_then(|owner| owner.process_start.clone()),
            pane_process_start: agent
                .pane
                .as_ref()
                .filter(|pane| &pane.pane_id == pane_id)
                .and_then(|pane| pane.pane_process_start),
            build_id: build_id.map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "class", rename_all = "snake_case")]
pub(super) enum VerdictClass {
    Structural {
        identity: StructuralIdentity,
    },
    RestScoped,
    Transient {
        attempts: u32,
        retry_at: jiff::Timestamp,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct StageVerdict {
    pub(super) reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) assisted_reason: Option<String>,
    pub(super) recorded_at: jiff::Timestamp,
    #[serde(flatten)]
    pub(super) class: VerdictClass,
}

impl StageVerdict {
    fn is_latch(&self) -> bool {
        !matches!(self.class, VerdictClass::Transient { .. })
    }

    pub(super) fn suppresses(
        &self,
        identity: &StructuralIdentity,
        agent_rested_at: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> bool {
        match &self.class {
            VerdictClass::Structural { identity: recorded } => recorded == identity,
            VerdictClass::RestScoped => self.recorded_at >= agent_rested_at,
            VerdictClass::Transient { retry_at, .. } => {
                self.recorded_at >= agent_rested_at && now < *retry_at
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct VerdictRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) swap: Option<StageVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) unload: Option<StageVerdict>,
}

impl VerdictRecord {
    pub(super) fn slot(&self, slot: StageSlot) -> Option<&StageVerdict> {
        match slot {
            StageSlot::Swap => self.swap.as_ref(),
            StageSlot::Unload => self.unload.as_ref(),
        }
    }

    pub(super) fn slot_mut(&mut self, slot: StageSlot) -> &mut Option<StageVerdict> {
        match slot {
            StageSlot::Swap => &mut self.swap,
            StageSlot::Unload => &mut self.unload,
        }
    }

    pub(super) fn suppresses(
        &self,
        slot: StageSlot,
        identity: &StructuralIdentity,
        agent_rested_at: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> bool {
        self.slot(slot)
            .is_some_and(|verdict| verdict.suppresses(identity, agent_rested_at, now))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.swap.is_none() && self.unload.is_none()
    }
}

pub(super) fn transient_backoff(attempts: u32) -> std::time::Duration {
    let shift = attempts.saturating_sub(1).min(30);
    let secs = TRANSIENT_BACKOFF_INITIAL
        .as_secs()
        .saturating_mul(1_u64 << shift)
        .min(TRANSIENT_BACKOFF_MAX.as_secs());
    std::time::Duration::from_secs(secs)
}

fn wake_stamp_path(runtime: &crate::RuntimePaths, pane: Option<&PaneId>) -> PathBuf {
    let name = pane.map_or_else(
        || "woke-workspace.json".to_owned(),
        |pane| {
            format!(
                "woke-{}.json",
                crate::store::sidecar::digest("pane", &pane.to_string())
            )
        },
    );
    runtime.live_path("hibernate").join(name)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum WakeStamp {
    Sync(jiff::Timestamp),
    Focus { focus: jiff::Timestamp },
}

fn read_wake_stamp(runtime: &crate::RuntimePaths, pane: Option<&PaneId>) -> Option<WakeStamp> {
    std::fs::read(wake_stamp_path(runtime, pane))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn wake_stamp_holds(
    reads: &RuntimeReads<'_>,
    pane: Option<&PaneId>,
    after: std::time::Duration,
    now: jiff::Timestamp,
) -> bool {
    if let Some(WakeStamp::Sync(at)) = reads.workspace_wake_stamp()
        && now.duration_since(*at).as_nanos() < after.as_nanos() as i128
    {
        return true;
    }
    let Some(pane) = pane else {
        return false;
    };
    let (at, grace) = match read_wake_stamp(reads.runtime(), Some(pane)) {
        Some(WakeStamp::Sync(at)) => (at, after),
        Some(WakeStamp::Focus { focus }) => (
            reads
                .focus_trail()
                .departed
                .get(pane)
                .copied()
                .unwrap_or(focus)
                .max(focus),
            FOCUS_GRACE,
        ),
        None => return false,
    };
    now.duration_since(at).as_nanos() < grace.as_nanos() as i128
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct FocusTrail {
    focused: Option<PaneId>,
    departed: std::collections::HashMap<PaneId, jiff::Timestamp>,
}

fn read_focus_trail(runtime: &crate::RuntimePaths) -> FocusTrail {
    std::fs::read(runtime.live_path("hibernate").join("focus.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn update_focus_trail(
    runtime: &crate::RuntimePaths,
    focused: Option<&PaneId>,
    now: jiff::Timestamp,
) -> FocusTrail {
    let mut trail = read_focus_trail(runtime);
    if trail.focused.as_ref() == focused {
        return trail;
    }
    trail
        .departed
        .retain(|_, at| now.duration_since(*at).as_nanos() < FOCUS_GRACE.as_nanos() as i128);
    if let Some(previous) = trail.focused.take() {
        trail.departed.insert(previous, now);
    }
    trail.focused = focused.cloned();
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.live_path("hibernate").join("focus.json"),
        &trail,
    ) {
        tracing::debug!(%error, "failed to record hibernation focus trail");
    }
    trail
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(super) struct Verdicts(pub(super) std::collections::BTreeMap<String, VerdictRecord>);

impl Verdicts {
    pub(super) fn get(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
    ) -> Option<&VerdictRecord> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(&verdict_key(kind, agent_id))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

pub(super) fn verdict_key(kind: &AgentKind, agent_id: &AgentSessionId) -> String {
    crate::store::sidecar::digest(kind.as_str(), agent_id.as_str())
}

pub(super) fn verdicts_path(runtime: &crate::RuntimePaths) -> PathBuf {
    runtime.live_path("hibernate").join("verdicts.json")
}

pub(super) fn read_verdicts(runtime: &crate::RuntimePaths) -> Verdicts {
    std::fs::read(verdicts_path(runtime))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(crate) fn hibernation_entry<'a>(
    agent: &AgentState,
    entries: &'a [crate::store::hibernate::Entry],
) -> Option<&'a crate::store::hibernate::Entry> {
    if agent.ended_at.is_some() {
        return None;
    }
    entries
        .iter()
        .find(|entry| entry.kind == agent.kind && entry.agent_id == agent.agent_id)
}

pub(crate) fn project_hibernation(
    snapshot: &mut crate::store::snapshot::SidebarSnapshot,
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
) {
    let entries = crate::store::hibernate::read_cached(paths);
    let check_wake = unload_wake_pending_dir(runtime).is_dir();
    let now = jiff::Timestamp::now();
    let agent_panes = &snapshot.agent_panes;
    let projected = |agent: &crate::agents::state::AgentState| {
        let entry = hibernation_entry(agent, &entries);
        let hibernation = entry.map(|entry| crate::agents::state::Hibernation {
            frozen_at: entry.frozen_at,
            step: entry.step,
            reclaimed_bytes: entry.reclaimed_bytes,
            wake_error: entry.wake_error.clone(),
            unloaded_at: (entry.stage() == crate::store::hibernate::Stage::Unloaded)
                .then_some(entry.unloaded_at)
                .flatten(),
        });
        let unloading =
            entry.is_some_and(|entry| entry.stage() == crate::store::hibernate::Stage::Unloading);
        let resuming = check_wake
            && agent.ended_at.is_none()
            && !unloading
            && !hibernation
                .as_ref()
                .is_some_and(crate::agents::state::Hibernation::is_unloaded)
            && agent_pane_id(agent, agent_panes).is_some_and(|pane| {
                active_unload_wake_pending(runtime, pane, Some(agent), now).is_some_and(|pending| {
                    pending.kind == agent.kind && pending.agent_id == agent.agent_id
                })
            });
        (hibernation, unloading || resuming)
    };
    if snapshot.agents.iter().all(|agent| {
        let (hibernation, unload_transition) = projected(agent);
        agent.hibernation == hibernation && agent.unload_transition == unload_transition
    }) {
        return;
    }
    let updates: Vec<_> = snapshot.agents.iter().map(projected).collect();
    for (agent, (hibernation, unload_transition)) in std::sync::Arc::make_mut(&mut snapshot.agents)
        .iter_mut()
        .zip(updates)
    {
        agent.hibernation = hibernation;
        agent.unload_transition = unload_transition;
    }
}

fn closing_marker_path(paths: &crate::StatePaths, pane: &PaneId) -> PathBuf {
    paths.cache_dir.join(format!(
        "hibernate-closing-{}.stamp",
        crate::store::sidecar::digest("pane", &pane.to_string())
    ))
}

pub(super) fn mark_pane_closing(paths: &crate::StatePaths, pane: &PaneId) {
    let path = closing_marker_path(paths, pane);
    if let Err(error) = crate::disk::atomic::write_cache_bytes_atomically(&path, b"1") {
        tracing::debug!(%error, %pane, "failed to record hibernation closing marker");
    }
}

/// Remove any closing marker recorded by `thaw_pane` for `pane`.
pub fn clear_pane_closing(paths: &crate::StatePaths, pane: &PaneId) {
    let _ = std::fs::remove_file(closing_marker_path(paths, pane));
}

/// Whether `thaw_pane` marked `pane` as closing so withdrawal must not resume a provider.
pub fn is_pane_marked_closing(paths: &crate::StatePaths, pane: &PaneId) -> bool {
    closing_marker_path(paths, pane).is_file()
}

/// Upper bound on an ephemeral unload-wake hold before a stale marker is discarded.
const UNLOAD_WAKE_HOLD_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Ephemeral wake-in-progress marker bridging withdrawal of `Stage::Unloaded` and provider
/// readiness.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct UnloadWakePending {
    pub(crate) kind: AgentKind,
    pub(crate) agent_id: AgentSessionId,
    pub(crate) pane_id: PaneId,
    pub(crate) requested_at: jiff::Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stamped_at: Option<jiff::Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wrapper_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wrapper_start: Option<String>,
}

fn unload_wake_pending_dir(runtime: &crate::RuntimePaths) -> PathBuf {
    runtime.live_path("hibernate-resuming")
}

fn unload_wake_pending_path(runtime: &crate::RuntimePaths, pane: &PaneId) -> PathBuf {
    unload_wake_pending_dir(runtime).join(format!(
        "{}.json",
        crate::store::sidecar::digest("pane", &pane.to_string())
    ))
}

/// Record that an unloaded pane has been woken and its provider is not ready yet.
pub fn record_unload_wake_pending(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    wrapper_pid: Option<u32>,
    wrapper_start: Option<String>,
) {
    let pending = UnloadWakePending {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane.clone(),
        requested_at: jiff::Timestamp::now(),
        stamped_at: None,
        wrapper_pid,
        wrapper_start,
    };
    let path = unload_wake_pending_path(runtime, pane);
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &pending) {
        tracing::warn!(%error, %pane, "failed to record unload wake pending marker");
    }
}

/// Stamp `stamped_at` onto `pane`'s wake-in-progress marker once `rimz.agent-resumed` commits.
pub fn stamp_unload_wake_resumed(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    stamped_at: jiff::Timestamp,
) {
    let existing = read_unload_wake_pending(runtime, pane);
    let pid = std::process::id();
    let pending = UnloadWakePending {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane.clone(),
        requested_at: existing
            .as_ref()
            .filter(|prev| prev.kind == *kind && prev.agent_id == *agent_id)
            .map_or(stamped_at, |prev| prev.requested_at),
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(pid),
        wrapper_start: crate::proc::process_start_token(pid),
    };
    let path = unload_wake_pending_path(runtime, pane);
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &pending) {
        tracing::warn!(%error, %pane, "failed to stamp unload wake resumed marker");
    }
}

/// Remove any wake-in-progress marker for `pane`.
pub fn clear_unload_wake_pending(runtime: &crate::RuntimePaths, pane: &PaneId) {
    let _ = std::fs::remove_file(unload_wake_pending_path(runtime, pane));
}

/// Remove every wake-in-progress marker belonging to `(kind, agent_id)`, regardless of pane id
/// or stamp (used on rebirth when the prior incarnation's pane is gone).
pub(super) fn clear_unload_wake_pending_for_session(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) {
    let dir = unload_wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<UnloadWakePending>(&bytes) else {
            continue;
        };
        if pending.kind == *kind && pending.agent_id == *agent_id {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Remove wake-in-progress markers whose wrapper process is no longer alive (used on rebirth
/// boundaries to sweep stale markers left by a crash mid-wake).
pub(super) fn clear_dead_unload_wake_pending(runtime: &crate::RuntimePaths) {
    let dir = unload_wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<UnloadWakePending>(&bytes) else {
            continue;
        };
        let live = pending.wrapper_pid.is_some_and(|pid| {
            crate::proc::process_liveness(pid, pending.wrapper_start.as_deref())
                != crate::proc::ProcessLiveness::Dead
        });
        if !live {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Clear any stamped wake-in-progress marker for `(kind, agent_id)` once a lifecycle event at `at`
/// reaches or follows its `stamped_at`.
pub fn clear_unload_wake_pending_for_agent(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    at: jiff::Timestamp,
) {
    let dir = unload_wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<UnloadWakePending>(&bytes) else {
            continue;
        };
        if pending.kind == *kind
            && pending.agent_id == *agent_id
            && pending.stamped_at.is_some_and(|stamped| at >= stamped)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Read the wake-in-progress marker for `pane`, if present.
pub(crate) fn read_unload_wake_pending(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
) -> Option<UnloadWakePending> {
    std::fs::read(unload_wake_pending_path(runtime, pane))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn unload_wake_pending_is_active(
    pending: &UnloadWakePending,
    agent: Option<&AgentState>,
    now: jiff::Timestamp,
) -> bool {
    if now.duration_since(pending.requested_at).as_nanos()
        >= UNLOAD_WAKE_HOLD_LIMIT.as_nanos() as i128
    {
        return false;
    }
    if let Some(pid) = pending.wrapper_pid
        && crate::proc::process_liveness(pid, pending.wrapper_start.as_deref())
            == crate::proc::ProcessLiveness::Dead
    {
        return false;
    }
    if let Some(stamped_at) = pending.stamped_at {
        let reports_start = crate::agents::spec_by_kind(pending.kind.as_str())
            .is_some_and(|spec| spec.capabilities.reports_start_on_resume);
        if let Some(agent) = agent {
            if agent.ended_at.is_some() {
                return false;
            }
            if agent.resumed_at.is_none() && agent.last_seen >= stamped_at {
                return false;
            }
        }
        if !reports_start
            && now >= stamped_at + crate::store::message::MessageBody::Prompt.delivery_window()
        {
            return false;
        }
    }
    true
}

fn agent_pane_id<'a>(
    agent: &'a AgentState,
    agent_panes: &'a [crate::store::snapshot::PaneAgent],
) -> Option<&'a PaneId> {
    agent.pane.as_ref().map(|pane| &pane.pane_id).or_else(|| {
        agent_panes
            .iter()
            .find(|pane| pane.kind == agent.kind && pane.agent_id.as_ref() == Some(&agent.agent_id))
            .map(|pane| &pane.pane_id)
    })
}

struct MarkerSnapshot {
    identity: Option<(u64, u64)>,
    bytes: Vec<u8>,
}

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

fn read_file_with_identity(path: &Path) -> Option<MarkerSnapshot> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let identity = file.metadata().ok().and_then(|meta| file_identity(&meta));
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(MarkerSnapshot { identity, bytes })
}

fn file_unchanged(path: &Path, expected: &MarkerSnapshot) -> bool {
    let Some(current) = read_file_with_identity(path) else {
        return false;
    };
    current.identity == expected.identity && current.bytes == expected.bytes
}

fn prune_stale_unload_wake_pending(
    runtime: &crate::RuntimePaths,
    agents: &[AgentState],
    agent_panes: &[crate::store::snapshot::PaneAgent],
    now: jiff::Timestamp,
) {
    prune_stale_unload_wake_pending_with(runtime, agents, agent_panes, now, |_| {});
}

fn prune_stale_unload_wake_pending_with(
    runtime: &crate::RuntimePaths,
    agents: &[AgentState],
    agent_panes: &[crate::store::snapshot::PaneAgent],
    now: jiff::Timestamp,
    mut before_unlink: impl FnMut(&Path),
) {
    let dir = unload_wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(snapshot) = read_file_with_identity(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<UnloadWakePending>(&snapshot.bytes) else {
            continue;
        };
        let agent = agents
            .iter()
            .filter(|agent| agent_pane_id(agent, agent_panes) == Some(&pending.pane_id))
            .max_by_key(|agent| (agent.ended_at.is_none(), agent.last_seen));
        if !unload_wake_pending_is_active(&pending, agent, now) {
            before_unlink(&path);
            if file_unchanged(&path, &snapshot) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

pub(crate) fn active_unload_wake_pending(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    agent: Option<&AgentState>,
    now: jiff::Timestamp,
) -> Option<UnloadWakePending> {
    let pending = read_unload_wake_pending(runtime, pane)?;
    unload_wake_pending_is_active(&pending, agent, now).then_some(pending)
}

/// Whether `pane` is currently in or waking from the unloaded hibernation stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneUnloadState {
    None,
    Unloading,
    Unloaded,
    Resuming,
}

/// Inspect `pane`'s current unload/resume state without acquiring locks or waking anything.
pub(crate) fn pane_unload_state(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    agent: Option<&AgentState>,
    now: jiff::Timestamp,
) -> PaneUnloadState {
    use crate::store::hibernate::Stage;

    for entry in crate::store::hibernate::read_cached(paths).iter() {
        if &entry.pane_id != pane {
            continue;
        }
        match entry.stage() {
            Stage::Unloading => return PaneUnloadState::Unloading,
            Stage::Unloaded => return PaneUnloadState::Unloaded,
            Stage::Swap => {}
        }
    }
    if active_unload_wake_pending(runtime, pane, agent, now).is_some() {
        return PaneUnloadState::Resuming;
    }
    PaneUnloadState::None
}

/// Bind the per-pane wrapper control datagram socket using RimZ's AF_UNIX path budget.
#[cfg(unix)]
pub fn bind_wrapper_control_socket(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
) -> std::io::Result<(std::os::unix::net::UnixDatagram, PathBuf)> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixDatagram;

    let path = runtime.wrapper_control_socket_path(pane);
    crate::sock::validate_socket_path(&path).map_err(std::io::Error::other)?;
    crate::disk::paths::ensure_private_runtime_dir(&runtime.sock_dir)
        .map_err(std::io::Error::other)?;
    let _ = std::fs::remove_file(&path);
    let sock = UnixDatagram::bind(&path)?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    sock.set_nonblocking(true)?;
    Ok((sock, path))
}

#[cfg(unix)]
pub(super) fn wrapper_control_socket_live(runtime: &crate::RuntimePaths, pane: &PaneId) -> bool {
    let path = runtime.wrapper_control_socket_path(pane);
    if !path.exists() {
        return false;
    }
    std::os::unix::net::UnixDatagram::unbound()
        .and_then(|sock| sock.connect(&path))
        .is_ok()
}

#[cfg(not(unix))]
pub(super) fn wrapper_control_socket_live(_runtime: &crate::RuntimePaths, _pane: &PaneId) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn nudge_wrapper_control_socket(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    byte: u8,
) -> std::io::Result<()> {
    let path = runtime.wrapper_control_socket_path(pane);
    let sock = std::os::unix::net::UnixDatagram::unbound()?;
    sock.set_nonblocking(true)?;
    sock.send_to(&[byte], &path)?;
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn nudge_wrapper_control_socket(
    _runtime: &crate::RuntimePaths,
    _pane: &PaneId,
    _byte: u8,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "wrapper control socket is unavailable on this platform",
    ))
}

/// The provider tree an unload stops, sampled before its SIGTERM: each process's
/// identity and resident bytes, so the reclaimed figure counts only the processes
/// that exited. The SIGKILL reaches the direct child alone.
#[derive(Debug, Default)]
pub struct ProviderTree(Vec<(u32, Option<String>, u64)>);

impl ProviderTree {
    pub fn sample(root_pid: u32) -> Self {
        let mut seen = std::collections::BTreeSet::new();
        let mut stack = vec![root_pid];
        let mut members = Vec::new();
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            stack.extend(crate::proc::children(pid));
            if let Some(metrics) = crate::proc::stat_metrics(pid) {
                members.push((
                    pid,
                    crate::proc::process_start_token(pid),
                    metrics.rss_kb.saturating_mul(1024),
                ));
            }
        }
        Self(members)
    }

    /// Resident bytes of the sampled processes that have exited since.
    pub fn exited_bytes(&self) -> u64 {
        self.0
            .iter()
            .filter(|(pid, start, _)| {
                crate::proc::process_liveness(*pid, start.as_deref())
                    == crate::proc::ProcessLiveness::Dead
            })
            .map(|&(.., bytes)| bytes)
            .sum()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HibernateErr {
    #[error(transparent)]
    Cache(#[from] crate::disk::atomic::AtomicErr),
    #[error(transparent)]
    Store(#[from] StoreErr),
    #[error(transparent)]
    Record(#[from] crate::store::hibernate::HibernateRecordErr),
    #[error(transparent)]
    Cgroup(#[from] crate::proc::cgroup::CgroupErr),
    #[error(transparent)]
    Schedule(#[from] crate::config::HibernateScheduleErr),
    #[error("wrapper did not finish unloading before the timeout; unload is still in progress")]
    UnloadTimeout,
    #[error("reading hibernation batch request {path}: {source}")]
    RequestRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing hibernation batch request {path}: {source}")]
    RequestParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

impl From<HibernateErr> for crate::blocker::Blocker {
    fn from(error: HibernateErr) -> Self {
        match error {
            HibernateErr::Schedule(error) => error.into(),
            other => Self::new(other.to_string()),
        }
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, serde::Serialize)]
pub struct Check {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip)]
    pub summary: Option<String>,
    #[serde(skip)]
    pub fix: Option<&'static str>,
}

#[derive(Debug, serde::Serialize)]
pub struct PreflightReport {
    pub enabled: bool,
    pub skipped: Option<String>,
    pub unload_after: String,
    pub unload_active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unload_skipped: Option<String>,
    pub checks: Vec<Check>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Admission {
    pub available: bool,
    pub reason: Option<String>,
    #[serde(default)]
    pub unload_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unload_reason: Option<String>,
}

impl Admission {
    fn any_available(&self) -> bool {
        self.available || self.unload_available
    }

    pub(crate) fn publish(&self, runtime: &crate::RuntimePaths) -> Result<(), HibernateErr> {
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.live_path("hibernate").join("admission.json"),
            self,
        )?;
        Ok(())
    }

    pub fn read(runtime: &crate::RuntimePaths) -> Self {
        std::fs::read(runtime.live_path("hibernate").join("admission.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| Self {
                available: false,
                reason: Some("admission unavailable; run rimz start".into()),
                unload_available: false,
                unload_reason: Some("admission unavailable; run rimz start".into()),
            })
    }
}

pub fn admit(config: &HibernateConfig) -> Result<Admission, HibernateErr> {
    admit_with(config, &SystemHost)
}

fn admit_with(config: &HibernateConfig, host: &impl Host) -> Result<Admission, HibernateErr> {
    let report = inspect_with(config, host);
    Ok(Admission {
        available: report.enabled && report.skipped.is_none(),
        reason: report.skipped,
        unload_available: report.unload_active,
        unload_reason: report.unload_skipped,
    })
}

trait Host {
    fn is_linux(&self) -> bool {
        cfg!(target_os = "linux")
    }
    fn systemd_run(&self) -> bool;
    fn manager(&self) -> bool;
    fn app_slice(&self) -> Result<PathBuf, String>;
    fn read(&self, path: &Path) -> std::io::Result<String>;
    fn writable(&self, path: &Path) -> bool;
    fn root(&self) -> &Path;
}

pub fn inspect(config: &HibernateConfig) -> PreflightReport {
    inspect_with(config, &SystemHost)
}

struct SystemHost;

impl Host for SystemHost {
    fn systemd_run(&self) -> bool {
        crate::utils::env::which("systemd-run").is_ok()
    }
    fn manager(&self) -> bool {
        let mut command = crate::child_process::command("systemctl");
        command.args(["--user", "show-environment"]);
        crate::proc::run_bounded_output(&mut command, std::time::Duration::from_secs(3))
            .is_ok_and(|output| !output.timed_out && output.status.success())
    }
    fn app_slice(&self) -> Result<PathBuf, String> {
        crate::proc::cgroup::user_app_slice().map_err(|error| error.to_string())
    }
    fn read(&self, path: &Path) -> std::io::Result<String> {
        std::fs::read_to_string(path)
    }
    fn writable(&self, path: &Path) -> bool {
        nix::unistd::access(path, nix::unistd::AccessFlags::W_OK).is_ok()
    }
    fn root(&self) -> &Path {
        Path::new("/sys/fs/cgroup")
    }
}

fn inspect_with(config: &HibernateConfig, host: &impl Host) -> PreflightReport {
    let mut report = PreflightReport {
        enabled: config.enabled(),
        skipped: None,
        unload_after: config.unload_after.clone(),
        unload_active: false,
        unload_skipped: None,
        checks: Vec::new(),
    };
    if let Err(error) = config.swap_schedule() {
        report.skipped = Some(error.to_string());
        report.checks.push(Check {
            name: "schedule",
            summary: None,
            fix: None,
            status: CheckStatus::Error,
            detail: error.to_string(),
        });
    }
    match config.unload_after() {
        Err(error) => {
            report.unload_skipped = Some(error.to_string());
            report.checks.push(Check {
                name: "unload_after",
                summary: None,
                fix: None,
                status: CheckStatus::Error,
                detail: error.to_string(),
            });
        }
        Ok(None) => {
            report.unload_skipped = Some(if config.enabled() { "off" } else { "disabled" }.into());
        }
        Ok(Some(_)) => {
            if config.enabled() {
                report.unload_active = true;
            } else {
                report.unload_skipped = Some("disabled".into());
            }
        }
    }
    if report.skipped.is_some() {
        return report;
    }
    if !host.is_linux() {
        report.skipped = Some("Linux cgroup freezing is unavailable".into());
        return report;
    }
    if !config.enabled() {
        report.skipped = Some("disabled".into());
        return report;
    }
    let mut check =
        |name, ok: bool, success: &str, failure: &str, remedy: Option<(&str, &'static str)>| {
            if !ok && report.skipped.is_none() {
                report.skipped = Some(failure.into());
            }
            report.checks.push(Check {
                name,
                summary: remedy
                    .filter(|_| !ok)
                    .map(|(summary, _)| summary.to_owned()),
                fix: remedy.filter(|_| !ok).map(|(_, fix)| fix),
                status: if ok {
                    CheckStatus::Ok
                } else {
                    CheckStatus::Warning
                },
                detail: if ok { success.into() } else { failure.into() },
            });
        };
    check(
        "systemd-run",
        host.systemd_run(),
        "found",
        "systemd-run is unavailable; install systemd or set agents.hibernate.enabled = false",
        None,
    );
    check(
        "user manager",
        host.manager(),
        "reachable",
        "systemd user manager is unreachable; run loginctl enable-linger <user> or log in through a systemd session, or, when XDG_RUNTIME_DIR is unset or overridden (an SSH login, a sandbox), export XDG_RUNTIME_DIR=/run/user/$(id -u)",
        None,
    );
    let slice = host.app_slice();
    let memory = slice.as_ref().is_ok_and(|slice| {
        host.writable(slice)
            && host
                .read(&slice.join("cgroup.controllers"))
                .is_ok_and(|controllers| {
                    controllers.split_whitespace().any(|name| name == "memory")
                })
    });
    check(
        "memory controller",
        memory,
        "delegated app.slice is writable",
        "user app.slice is unavailable, unwritable or lacks memory; enable delegation with systemctl edit user@.service and Delegate=memory pids cpu",
        None,
    );
    for (name, fix) in [
        (
            "cgroup.freeze",
            "enable writable cgroup-v2 freezer delegation or set agents.hibernate.enabled = false",
        ),
        (
            "memory.reclaim",
            "use Linux 5.19 or newer with writable memory controller delegation or set agents.hibernate.enabled = false",
        ),
    ] {
        check(
            name,
            slice
                .as_ref()
                .is_ok_and(|slice| host.writable(&slice.join(name))),
            "available and writable",
            &format!("{name} is absent or unwritable; {fix}"),
            Some((&format!("{name} is absent or unwritable"), fix)),
        );
    }
    let swap = host
        .read(Path::new("/proc/meminfo"))
        .ok()
        .and_then(|text| crate::proc::memory::parse_meminfo(&text).ok());
    check(
        "swap",
        swap.is_some_and(|memory| memory.swap_total_bytes > 0),
        "configured",
        "swap is absent or unreadable; add zram, zswap or a swapfile; in a container, allow swap",
        None,
    );
    // A namespace can hide tighter ancestors. Only a visible zero is proof of refusal.
    let limit = slice.as_ref().ok().map(|slice| {
        for path in slice
            .ancestors()
            .take_while(|path| path.starts_with(host.root()))
        {
            match host.read(&path.join("memory.swap.max")) {
                Ok(value) if value.trim() == "max" => {}
                Ok(value) if value.trim().parse::<u64>().is_ok_and(|limit| limit > 0) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return false,
            }
        }
        true
    });
    check(
        "swap limit",
        limit != Some(false),
        "no visible zero limit (not proof of swap availability)",
        "ancestor memory.swap.max is zero or unreadable; raise the ancestor memory.swap.max limit",
        None,
    );
    if swap.is_some_and(|memory| memory.swap_total_bytes > 0 && memory.swap_free_bytes == 0) {
        report.checks.push(Check {
            name: "free swap",
            summary: None,
            fix: None,
            status: CheckStatus::Warning,
            detail: "swap is configured but full; free swap space".into(),
        });
    }
    report
}

pub(crate) fn scope_argv(workspace: &WorkspaceId, kind: &str, argv: &[String]) -> Vec<String> {
    let unit = format!(
        "{}{}.scope",
        scope_prefix(workspace),
        uuid::Uuid::now_v7().simple()
    );
    let mut wrapped: Vec<String> = [
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "-p",
        "MemoryAccounting=yes",
        "--unit",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    wrapped.extend([
        unit,
        "--description".into(),
        format!("RimZ agent {kind}"),
        "--".into(),
    ]);
    wrapped.extend_from_slice(argv);
    wrapped
}

#[cfg(feature = "testkit")]
#[doc(hidden)]
pub mod testkit {
    use super::*;

    pub fn publish_admission(
        admission: &Admission,
        runtime: &crate::RuntimePaths,
    ) -> Result<(), HibernateErr> {
        admission.publish(runtime)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn hibernate_idle_agents(
        snapshot: &crate::store::snapshot::SidebarSnapshot,
        paths: &crate::StatePaths,
        runtime: &crate::RuntimePaths,
        config: &MachineConfig,
        keep_warm: &SeatPolicy,
        build_id: Option<&str>,
        spawn: impl FnMut(&Path) -> bool,
        wake: impl FnMut(&PaneId),
    ) {
        hibernate_idle_agents_with(
            snapshot, paths, runtime, config, keep_warm, build_id, spawn, wake,
        );
    }

    pub fn seed_structural_swap_verdicts<'a>(
        runtime: &crate::RuntimePaths,
        targets: impl IntoIterator<Item = (&'a AgentState, &'a PaneId, u32)>,
        build_id: Option<&str>,
        now: jiff::Timestamp,
    ) {
        execute::seed_structural_swap_verdicts(runtime, targets, build_id, now);
    }
}

#[cfg(test)]
mod tests;
