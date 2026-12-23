use crate::config::HibernateConfig;
use crate::ids::WorkspaceId;
use std::path::{Path, PathBuf};

use super::cache_keepalive::SeatPolicy;
use crate::agents::AgentState;
use crate::config::{MachineConfig, RemoteControlConfig};
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::{Store, store::StoreErr};

const FOCUS_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
const TRANSIENT_BACKOFF_INITIAL: std::time::Duration = std::time::Duration::from_secs(60);
const TRANSIENT_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const WAKE_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(8 * 60);
pub(super) const BATCH_LOCK_NAME: &str = "hibernate-batch.lock";

mod execute;
mod release_frozen;
pub use execute::{
    HibernateOutcome, HibernateTarget, claim_hibernate_assist, hibernate_agent,
    publish_hibernating_if_stopping, run_batch,
};
pub(crate) use execute::{order_restart, stop_wait_timeout};
pub use release_frozen::{
    ReleaseFrozenErr, ReleaseReport, release_frozen, release_frozen_if_legacy,
};
mod wake;
pub use wake::{
    ClosingWithdrawal, PaneWithdrawal, ReconcileReport, WakeCause, Woken, reconcile_at,
    record_hold_wake, wake_pane, wake_pane_at, wake_request, withdraw_pane_for_close,
    withdraw_pane_for_close_at,
};
pub(crate) use wake::{ensure_loaded_pane, withdraw_pane_for_close_in};
pub(super) use wake::{reconcile_keeping_hibernating_at, withdraw_dead_hibernating_at};

#[cfg(all(test, target_os = "linux"))]
pub(in crate::harness) use execute::session_persistence_hold_from_argv;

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
    wake_pending_dir_exists: std::cell::OnceCell<bool>,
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
            wake_pending_dir_exists: std::cell::OnceCell::new(),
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
    ) -> Option<&StageVerdict> {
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

    fn active_wake_pending(
        &self,
        pane: &PaneId,
        agent: Option<&AgentState>,
        now: jiff::Timestamp,
    ) -> Option<WakePending> {
        if !*self
            .wake_pending_dir_exists
            .get_or_init(|| wake_pending_dir(self.runtime).is_dir())
        {
            return None;
        }
        active_wake_pending(self.runtime, pane, agent, now)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn should_hibernate_agent(
    agent: &AgentState,
    peers: &[AgentState],
    entry: Option<&crate::store::hibernate::Entry>,
    pane_id: &PaneId,
    focused: bool,
    policy: &Policy,
    reads: &RuntimeReads<'_>,
    identity: &StructuralIdentity,
    now: jiff::Timestamp,
) -> bool {
    if entry.is_some() {
        return false;
    }
    if reads
        .active_wake_pending(pane_id, Some(agent), now)
        .is_some()
    {
        return false;
    }
    let Some(after) = policy.after else {
        return false;
    };
    if !hibernate_cheap_eligible(agent) {
        return false;
    }
    let agent_rested_at = rested_at(agent);
    if reads
        .verdict(&agent.kind, &agent.agent_id)
        .is_some_and(|verdict| verdict.suppresses(identity, agent_rested_at, now))
    {
        return false;
    }
    common_holds(
        reads,
        agent,
        peers,
        Some(pane_id),
        focused,
        policy,
        now,
        Some(after),
    )
    .is_none()
}

fn hibernate_cheap_eligible(agent: &AgentState) -> bool {
    !agent.agent_id.is_provisional()
        && !agent.is_child_session()
        && crate::agents::registry::session_resumable(agent.kind.as_str(), &agent.agent_id)
}

pub struct Policy {
    after: Option<std::time::Duration>,
    remote_control: RemoteControlConfig,
    harness: crate::config::HarnessConfig,
    keep_warm: SeatPolicy,
}

impl Policy {
    fn lenient(config: &MachineConfig, keep_warm: &SeatPolicy) -> Self {
        Self {
            after: config.agents.hibernate.after().ok().flatten(),
            remote_control: config.remote_control.clone(),
            harness: config.harness.clone(),
            keep_warm: keep_warm.clone(),
        }
    }

    fn configured(&self) -> bool {
        self.after.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct HibernateHelperRequest {
    pub(super) kind: AgentKind,
    pub(super) agent_id: AgentSessionId,
    pub(super) pane_id: PaneId,
    pub(super) root_pid: u32,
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

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireBatchStage {
    Deepen,
    Freeze,
    Unload,
}

#[derive(serde::Deserialize)]
struct WireHelperRequest {
    kind: AgentKind,
    agent_id: AgentSessionId,
    pane_id: PaneId,
    root_pid: u32,
    #[serde(default)]
    stage: Option<WireBatchStage>,
    #[serde(default)]
    planned_past: Option<jiff::Timestamp>,
}

#[derive(serde::Deserialize)]
struct WireBatchRequest {
    workspace_id: WorkspaceId,
    #[serde(default)]
    build_id: Option<String>,
    requests: Vec<WireHelperRequest>,
}

impl HibernateBatchRequest {
    pub fn take_file(path: &Path) -> Result<Self, HibernateErr> {
        let bytes = std::fs::read(path);
        let _ = std::fs::remove_file(path);
        let bytes = bytes.map_err(|source| HibernateErr::RequestRead {
            path: path.to_path_buf(),
            source,
        })?;
        let wire: WireBatchRequest =
            serde_json::from_slice(&bytes).map_err(|source| HibernateErr::RequestParse {
                path: path.to_path_buf(),
                source,
            })?;
        let requests = wire
            .requests
            .into_iter()
            .filter(|request| matches!(request.stage, None | Some(WireBatchStage::Unload)))
            .map(|request| HibernateHelperRequest {
                kind: request.kind,
                agent_id: request.agent_id,
                pane_id: request.pane_id,
                root_pid: request.root_pid,
                planned_past: request.planned_past,
            })
            .collect();
        Ok(Self {
            workspace_id: wire.workspace_id,
            build_id: wire.build_id,
            requests,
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
    let at = crate::utils::time::timestamp_from_unix_ms(now);
    focused
        .iter()
        .filter(|pane| {
            entries
                .iter()
                .any(|entry| &entry.pane_id == *pane && wake_is_due(entry, WakeCause::Focus, at))
                && pacing
                    .get(*pane)
                    .is_none_or(|last| now.saturating_sub(*last) >= 2_000)
        })
        .cloned()
        .collect()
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
    AlreadyHibernating,
    NoWrapper,
    WrapperNudgeFailed,
    ProvisionalSession,
    NotResumable,
    LaunchedChild,
    SupervisedRun,
    SessionPersistenceDisabled { flag: String },
    ResumePreflight { reason: String },
}

impl Hold {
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
            Self::AlreadyHibernating => "agent is already hibernating".into(),
            Self::NoWrapper => "agent pane has no live rimz exec wrapper control socket".into(),
            Self::WrapperNudgeFailed => {
                "could not signal the rimz exec wrapper control socket".into()
            }
            Self::ProvisionalSession => "agent has not registered a provider session id yet".into(),
            Self::NotResumable => "agent provider does not support exact-id session resume".into(),
            Self::LaunchedChild => "launched child subagents cannot be hibernated".into(),
            Self::SupervisedRun => "agent supervises a run and cannot be hibernated".into(),
            Self::SessionPersistenceDisabled { flag } => {
                format!("session persistence is disabled by launch flag `{flag}`")
            }
            Self::ResumePreflight { reason } => format!("resume preflight failed: {reason}"),
        }
    }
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
        && reads.active_wake_pending(pane, Some(agent), now).is_some()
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
        StopHold::Board | StopHold::Tree => {
            unreachable!("stop-specific hold from shared rest/debt")
        }
    }
}

pub fn rested_at(agent: &AgentState) -> jiff::Timestamp {
    super::idle_stop::rested_since(agent, jiff::Timestamp::MIN)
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
    prune_stale_wake_pending(
        runtime,
        &snapshot.agents,
        &snapshot.agent_panes,
        snapshot.now,
    );
    if !config.agents.hibernate.enabled() {
        return;
    }
    let policy = Policy::lenient(config, keep_warm);
    if !policy.configured() {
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
        if should_hibernate_agent(
            agent,
            &snapshot.agents,
            entry,
            &pane.pane_id,
            focused,
            &policy,
            &reads,
            &identity,
            snapshot.now,
        ) {
            due.push((agent, pane, root_pid));
        }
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
        .map(|(agent, pane, root_pid)| HibernateHelperRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.pane_id.clone(),
            root_pid,
            planned_past: reads
                .verdict(&agent.kind, &agent.agent_id)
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
    pub(super) fn is_latch(&self) -> bool {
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

pub(super) fn transient_backoff(attempts: u32) -> std::time::Duration {
    doubling_backoff(attempts, TRANSIENT_BACKOFF_MAX)
}

fn doubling_backoff(attempts: u32, max: std::time::Duration) -> std::time::Duration {
    let shift = attempts.saturating_sub(1).min(30);
    TRANSIENT_BACKOFF_INITIAL
        .saturating_mul(1_u32 << shift)
        .min(max)
}

fn wake_retry_gap(refusals: u32) -> std::time::Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = crate::utils::env::var("RIMZ_TEST_WAKE_RETRY_GAP_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    doubling_backoff(refusals, WAKE_RETRY_MAX)
}

pub(crate) fn hold_request(
    workspace_id: WorkspaceId,
    session_name: &str,
    project_root: &Path,
    agent: &AgentState,
    cwd: PathBuf,
) -> super::launch::HibernateHoldRequest {
    super::launch::HibernateHoldRequest {
        workspace_id,
        session_name: session_name.to_owned(),
        project_root: project_root.to_path_buf(),
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        launch_id: Some(agent.launch_key().clone()),
        name: agent.name.clone(),
        handle: crate::agents::pane_title::card_handle(
            agent.role.as_deref(),
            agent.name.as_deref(),
            agent.name_explicit,
            agent.profile.as_deref(),
        ),
        epoch: (agent.epoch > 0).then_some(agent.epoch),
        cwd: Some(cwd),
        entered_worktree: None,
        close_pane_on_exit: true,
        attach_on_start: true,
        wake_error: None,
        wake_retry: None,
        restart: None,
        since: None,
        reclaimed_bytes: 0,
    }
}

pub fn refuse_wake(
    request: &mut super::launch::HibernateHoldRequest,
    error: String,
    now: jiff::Timestamp,
) {
    let refusals = request
        .wake_retry
        .map_or(0, |retry| retry.refusals)
        .saturating_add(1);
    request.wake_error = Some(error);
    request.wake_retry = Some(crate::agents::state::WakeRetry {
        refusals,
        next_at: now + wake_retry_gap(refusals),
    });
}

fn wake_is_due(
    entry: &crate::store::hibernate::Entry,
    cause: WakeCause,
    now: jiff::Timestamp,
) -> bool {
    !cause.is_automatic() || entry.wake_retry.is_none_or(|retry| now >= retry.next_at)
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
pub(super) struct Verdicts(pub(super) std::collections::BTreeMap<String, StageVerdict>);

impl Verdicts {
    pub(super) fn get(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Option<&StageVerdict> {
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
    let check_wake = wake_pending_dir(runtime).is_dir();
    let now = jiff::Timestamp::now();
    let agent_panes = &snapshot.agent_panes;
    let projected = |agent: &crate::agents::state::AgentState| {
        let entry = hibernation_entry(agent, &entries);
        let hibernation = entry.map(|entry| crate::agents::state::Hibernation {
            since: entry.since,
            reclaimed_bytes: entry.reclaimed_bytes,
            wake_error: entry.wake_error.clone(),
            next_wake_at: entry.wake_retry.map(|retry| retry.next_at),
        });
        let stopping =
            entry.is_some_and(|entry| entry.stage() == crate::store::hibernate::Stage::Stopping);
        let resuming = check_wake
            && agent.ended_at.is_none()
            && entry.is_none()
            && agent_pane_id(agent, agent_panes).is_some_and(|pane| {
                active_wake_pending(runtime, pane, Some(agent), now).is_some_and(|pending| {
                    pending.kind == agent.kind && pending.agent_id == agent.agent_id
                })
            });
        (hibernation, stopping || resuming)
    };
    if snapshot.agents.iter().all(|agent| {
        let (hibernation, hibernation_transition) = projected(agent);
        agent.hibernation == hibernation && agent.hibernation_transition == hibernation_transition
    }) {
        return;
    }
    let updates: Vec<_> = snapshot.agents.iter().map(projected).collect();
    for (agent, (hibernation, hibernation_transition)) in
        std::sync::Arc::make_mut(&mut snapshot.agents)
            .iter_mut()
            .zip(updates)
    {
        agent.hibernation = hibernation;
        agent.hibernation_transition = hibernation_transition;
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

pub fn clear_pane_closing(paths: &crate::StatePaths, pane: &PaneId) {
    let _ = std::fs::remove_file(closing_marker_path(paths, pane));
}

pub fn is_pane_marked_closing(paths: &crate::StatePaths, pane: &PaneId) -> bool {
    closing_marker_path(paths, pane).is_file()
}

const WAKE_PENDING_HOLD_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct WakePending {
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) automatic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) restart: Option<crate::agents::state::RestartOrder>,
}

fn wake_pending_dir(runtime: &crate::RuntimePaths) -> PathBuf {
    runtime.live_path("hibernate-resuming")
}

fn wake_pending_path(runtime: &crate::RuntimePaths, pane: &PaneId) -> PathBuf {
    wake_pending_dir(runtime).join(format!(
        "{}.json",
        crate::store::sidecar::digest("pane", &pane.to_string())
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn record_wake_pending(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    wrapper_pid: Option<u32>,
    wrapper_start: Option<String>,
    automatic: bool,
    restart: Option<crate::agents::state::RestartOrder>,
) {
    let pending = WakePending {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane.clone(),
        requested_at: jiff::Timestamp::now(),
        stamped_at: None,
        wrapper_pid,
        wrapper_start,
        automatic,
        restart,
    };
    let path = wake_pending_path(runtime, pane);
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &pending) {
        tracing::warn!(%error, %pane, "failed to record wake pending marker");
    }
}

pub fn stamp_wake_resumed(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    stamped_at: jiff::Timestamp,
) {
    let existing = read_wake_pending(runtime, pane);
    let pid = std::process::id();
    let pending = WakePending {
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
        automatic: false,
        restart: None,
    };
    let path = wake_pending_path(runtime, pane);
    if let Err(error) = crate::disk::atomic::write_temp_then_rename_cache(&path, &pending) {
        tracing::warn!(%error, %pane, "failed to stamp wake resumed marker");
    }
}

pub fn clear_wake_pending(runtime: &crate::RuntimePaths, pane: &PaneId) {
    let _ = std::fs::remove_file(wake_pending_path(runtime, pane));
}

pub(super) fn clear_wake_pending_for_session(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) {
    let dir = wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<WakePending>(&bytes) else {
            continue;
        };
        if pending.kind == *kind && pending.agent_id == *agent_id {
            let _ = std::fs::remove_file(&path);
        }
    }
}

pub(super) fn clear_dead_wake_pending(runtime: &crate::RuntimePaths) {
    let dir = wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<WakePending>(&bytes) else {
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

pub fn clear_wake_pending_for_agent(
    runtime: &crate::RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    at: jiff::Timestamp,
) {
    let dir = wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<WakePending>(&bytes) else {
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

pub fn requested_wake(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
) -> (bool, Option<crate::agents::state::RestartOrder>) {
    read_wake_pending(runtime, pane).map_or((false, None), |pending| {
        (pending.automatic, pending.restart)
    })
}

pub fn wake_proved(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    kind: &AgentKind,
    running: std::time::Duration,
) -> bool {
    let reports_start = crate::agents::spec_by_kind(kind.as_str())
        .is_some_and(|spec| spec.capabilities.reports_start_on_resume);
    if reports_start {
        running < WAKE_PENDING_HOLD_LIMIT && read_wake_pending(runtime, pane).is_none()
    } else {
        running > super::run::CARD_EVIDENCE_WINDOW
    }
}

pub(crate) fn read_wake_pending(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
) -> Option<WakePending> {
    std::fs::read(wake_pending_path(runtime, pane))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn wake_pending_is_active(
    pending: &WakePending,
    agent: Option<&AgentState>,
    now: jiff::Timestamp,
) -> bool {
    if now.duration_since(pending.requested_at).as_nanos()
        >= WAKE_PENDING_HOLD_LIMIT.as_nanos() as i128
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

fn prune_stale_wake_pending(
    runtime: &crate::RuntimePaths,
    agents: &[AgentState],
    agent_panes: &[crate::store::snapshot::PaneAgent],
    now: jiff::Timestamp,
) {
    prune_stale_wake_pending_with(runtime, agents, agent_panes, now, |_| {});
}

fn prune_stale_wake_pending_with(
    runtime: &crate::RuntimePaths,
    agents: &[AgentState],
    agent_panes: &[crate::store::snapshot::PaneAgent],
    now: jiff::Timestamp,
    mut before_unlink: impl FnMut(&Path),
) {
    let dir = wake_pending_dir(runtime);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(snapshot) = read_file_with_identity(&path) else {
            continue;
        };
        let Ok(pending) = serde_json::from_slice::<WakePending>(&snapshot.bytes) else {
            continue;
        };
        let agent = agents
            .iter()
            .filter(|agent| agent_pane_id(agent, agent_panes) == Some(&pending.pane_id))
            .max_by_key(|agent| (agent.ended_at.is_none(), agent.last_seen));
        if !wake_pending_is_active(&pending, agent, now) {
            before_unlink(&path);
            if file_unchanged(&path, &snapshot) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

pub(crate) fn active_wake_pending(
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    agent: Option<&AgentState>,
    now: jiff::Timestamp,
) -> Option<WakePending> {
    let pending = read_wake_pending(runtime, pane)?;
    wake_pending_is_active(&pending, agent, now).then_some(pending)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneHibernateState {
    None,
    Stopping,
    Hibernating,
    Resuming,
}

pub(crate) fn pane_hibernate_state(
    paths: &crate::StatePaths,
    runtime: &crate::RuntimePaths,
    pane: &PaneId,
    agent: Option<&AgentState>,
    now: jiff::Timestamp,
) -> PaneHibernateState {
    use crate::store::hibernate::Stage;

    for entry in crate::store::hibernate::read_cached(paths).iter() {
        if &entry.pane_id != pane {
            continue;
        }
        match entry.stage() {
            Stage::Stopping => return PaneHibernateState::Stopping,
            Stage::Hibernating => return PaneHibernateState::Hibernating,
        }
    }
    if active_wake_pending(runtime, pane, agent, now).is_some() {
        return PaneHibernateState::Resuming;
    }
    PaneHibernateState::None
}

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
pub(crate) fn wrapper_control_socket_live(runtime: &crate::RuntimePaths, pane: &PaneId) -> bool {
    let path = runtime.wrapper_control_socket_path(pane);
    if !path.exists() {
        return false;
    }
    std::os::unix::net::UnixDatagram::unbound()
        .and_then(|sock| sock.connect(&path))
        .is_ok()
}

#[cfg(not(unix))]
pub(crate) fn wrapper_control_socket_live(_runtime: &crate::RuntimePaths, _pane: &PaneId) -> bool {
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
    ReleaseFrozen(#[from] release_frozen::ReleaseFrozenErr),
    #[error(transparent)]
    Schedule(#[from] crate::config::HibernateScheduleErr),
    #[error("wrapper did not finish stopping before the timeout; hibernation is still in progress")]
    StopTimeout,
    #[error(
        "the agent already has a restart starting; wait until it registers or fails, then retry"
    )]
    RestartPending,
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
pub struct PreflightReport {
    pub enabled: bool,
    pub after: String,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

pub fn inspect(config: &HibernateConfig) -> PreflightReport {
    let mut report = PreflightReport {
        enabled: config.enabled(),
        after: config.after.clone(),
        active: false,
        skipped: None,
    };
    match config.after() {
        Err(error) => {
            report.skipped = Some(error.to_string());
        }
        Ok(None) => {
            report.skipped = Some(if config.enabled() { "off" } else { "disabled" }.into());
        }
        Ok(Some(_)) => {
            if config.enabled() {
                report.active = true;
            } else {
                report.skipped = Some("disabled".into());
            }
        }
    }
    report
}

#[cfg(feature = "testkit")]
#[doc(hidden)]
pub mod testkit {
    use super::*;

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

    pub fn seed_structural_verdicts<'a>(
        runtime: &crate::RuntimePaths,
        targets: impl IntoIterator<Item = (&'a AgentState, &'a PaneId, u32)>,
        build_id: Option<&str>,
        now: jiff::Timestamp,
    ) {
        execute::seed_structural_verdicts(runtime, targets, build_id, now);
    }
}

#[cfg(test)]
mod tests;
