//! Private probes and host-owned publication of wiring and provider-local sessions.
//!
//! Configuration probes use an exact-stamp memo. The host compares against its last successful
//! publication in memory; retained and passive folds share the same input-intersection filter.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::session::PaneSessionDemand;
use crate::agents::{
    AgentStatus, LocalSessionDiscovery, LocalSessionObservation, LocalSessionProjection,
};
use crate::config::MachineConfig;
use crate::disk::parse_cache::ParseCache;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, AgentSessionId};
use crate::pane::PaneRef;
use crate::store::snapshot::SidebarSnapshot;

/// Wiring admission, known reporting gaps, and launch-model fallbacks. Admitted
/// kinds stay in adapter display order, independently of the reason map.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WiredAgentProjection {
    pub kinds: Vec<String>,
    pub default_models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub untracked: BTreeMap<String, crate::agents::NotTracked>,
}

/// Projections consumed together by one sidebar fold.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentProjection {
    pub wiring: WiredAgentProjection,
    pub local_sessions: Vec<LocalSessionObservation>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct LocalSessionInputs {
    by_kind: BTreeMap<AgentKind, Vec<PathBuf>>,
}

impl LocalSessionInputs {
    pub(super) fn from_panes(panes: &[PaneRef]) -> Self {
        let mut by_kind = BTreeMap::<AgentKind, BTreeSet<PathBuf>>::new();
        for pane in panes {
            let Some(kind) = candidate_pane_agent_kind(pane) else {
                continue;
            };
            let Some(adapter) = crate::agents::find_definition(kind) else {
                continue;
            };
            if adapter.spec().capabilities.local_session_discovery
                == LocalSessionDiscovery::Unsupported
            {
                continue;
            }
            let Some(workspace) = crate::store::snapshot::pane_worktree_path(pane) else {
                continue;
            };
            let workspace = crate::utils::path::normalize_path_lexical(Path::new(workspace));
            if workspace.is_absolute() {
                by_kind
                    .entry(AgentKind::new_unchecked(kind))
                    .or_default()
                    .insert(workspace);
            }
        }
        Self {
            by_kind: by_kind
                .into_iter()
                .map(|(kind, workspaces)| (kind, workspaces.into_iter().collect()))
                .collect(),
        }
    }

    pub(super) fn pane_demands(
        &self,
        snapshot: &SidebarSnapshot,
        panes: &[PaneRef],
    ) -> BTreeMap<AgentKind, Vec<PaneSessionDemand>> {
        self.by_kind
            .iter()
            .filter_map(|(kind, workspaces)| {
                let adapter = crate::agents::find_definition(kind.as_str())?;
                if adapter.spec().capabilities.local_session_discovery
                    != LocalSessionDiscovery::PerPane
                {
                    return None;
                }
                Some((
                    kind.clone(),
                    snapshot.pane_session_demands(panes, kind, workspaces),
                ))
            })
            .collect()
    }

    /// Sessions in the room's own account homes; a kind whose account cannot
    /// be resolved discovers nothing rather than another account's sessions.
    fn discover(
        &self,
        state: &StatePaths,
        pane_demands: &BTreeMap<AgentKind, Vec<PaneSessionDemand>>,
        machine: &MachineConfig,
    ) -> Vec<LocalSessionObservation> {
        let logins = crate::agents::RoomLoginSet::resolve(&state.workspace_record, None, machine);
        let ambient = crate::agents::ambient_env();
        self.discover_with(|kind, workspaces| {
            let Some(login) = logins.default_login(kind.as_str()) else {
                return Vec::new();
            };
            let Some(adapter) = crate::agents::find_definition(kind.as_str()) else {
                return Vec::new();
            };
            match adapter.spec().capabilities.local_session_discovery {
                LocalSessionDiscovery::Unsupported => Vec::new(),
                LocalSessionDiscovery::FullScan => {
                    login.local_sessions(adapter, workspaces, &ambient)
                }
                LocalSessionDiscovery::PerPane => pane_demands
                    .get(kind)
                    .map(|demand| login.pane_sessions(adapter, demand, &ambient))
                    .unwrap_or_default(),
            }
        })
    }

    fn discover_with(
        &self,
        mut discover: impl FnMut(&AgentKind, &[&Path]) -> Vec<LocalSessionObservation>,
    ) -> Vec<LocalSessionObservation> {
        let mut observations = self
            .by_kind
            .iter()
            .flat_map(|(kind, workspaces)| {
                let workspaces = workspaces.iter().map(PathBuf::as_path).collect::<Vec<_>>();
                discover(kind, &workspaces)
            })
            .collect::<Vec<_>>();
        normalize_observations(&mut observations);
        observations
    }

    fn normalized_keys(&self) -> BTreeSet<(AgentKind, PathBuf)> {
        self.by_kind
            .iter()
            .flat_map(|(kind, workspaces)| {
                workspaces.iter().map(|workspace| {
                    (
                        kind.clone(),
                        crate::utils::path::normalize_path_lexical(workspace),
                    )
                })
            })
            .collect()
    }
}

/// Candidate identity feeds only provider-local discovery. Its observations
/// still require an exact durable or resume binding before they can affect a
/// card, so admitting an ambiguous basename here preserves hook-bound
/// enrichment without turning that basename into pane presence or routing.
fn candidate_pane_agent_kind(pane: &PaneRef) -> Option<&'static str> {
    pane.command
        .as_deref()
        .and_then(crate::agents::registry::command_agent_kind_candidate)
        .or_else(|| {
            pane.hosted_agent_kind
                .as_ref()
                .and_then(|kind| crate::agents::spec_by_kind(kind.as_str()))
                .map(|definition| definition.kind)
        })
        .or_else(|| {
            pane.spawn_command
                .as_deref()
                .filter(|_| {
                    crate::proc::command::spawn_command_names_live_root(
                        pane.command.as_deref(),
                        pane.spawn_command.as_deref(),
                    )
                })
                .and_then(crate::agents::registry::command_agent_kind_candidate)
        })
}

fn compare_observations(
    left: &LocalSessionObservation,
    right: &LocalSessionObservation,
) -> std::cmp::Ordering {
    left.kind
        .cmp(&right.kind)
        .then_with(|| left.workspace.cmp(&right.workspace))
        .then_with(|| left.session_id.cmp(&right.session_id))
        .then_with(|| left.login.cmp(&right.login))
        .then_with(|| left.transcript_path.cmp(&right.transcript_path))
        .then_with(|| left.created_at.cmp(&right.created_at))
        .then_with(|| left.last_activity.cmp(&right.last_activity))
        .then_with(|| left.first_event_at.cmp(&right.first_event_at))
        .then_with(|| left.fresh_binding_at.cmp(&right.fresh_binding_at))
}

fn normalize_observations(observations: &mut Vec<LocalSessionObservation>) {
    for observation in observations.iter_mut() {
        observation.workspace = crate::utils::path::normalize_path_lexical(&observation.workspace);
        observation.transcript_path =
            crate::utils::path::normalize_path_lexical(&observation.transcript_path);
    }
    observations.sort_by(compare_observations);
    observations.dedup();
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct InputStamp {
    path: PathBuf,
    present: bool,
    modified_secs: u64,
    modified_nanos: u32,
    len: u64,
}

#[derive(Clone, Debug)]
struct MemoizedProjection {
    inputs: Vec<InputStamp>,
    projection: WiredAgentProjection,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct WiringMemoKey {
    kinds: Vec<&'static str>,
    login_env: BTreeMap<String, String>,
}

static WIRING_MEMO: LazyLock<Mutex<HashMap<WiringMemoKey, MemoizedProjection>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Probe the current wiring projection. Unchanged provider inputs pay only
/// metadata checks; a raced edit keeps the last stable projection and retries
/// on the next call.
pub(super) fn probe_current() -> WiredAgentProjection {
    let login_env = crate::agents::ambient_env();
    let mut kinds = Vec::new();
    let mut paths = Vec::new();
    for adapter in crate::agents::all_definitions() {
        kinds.push(adapter.spec().kind);
        paths.extend(adapter.wiring_input_paths(&login_env));
    }
    paths.sort();
    paths.dedup();
    let key = WiringMemoKey {
        kinds,
        login_env: login_env.clone(),
    };
    probe_with(&WIRING_MEMO, key, &paths, || probe_adapters(&login_env))
}

fn probe_adapters(login_env: &BTreeMap<String, String>) -> WiredAgentProjection {
    let mut projection = WiredAgentProjection::default();
    for agent in crate::agents::all_definitions() {
        let definition = agent.spec();
        if let Some(reason) = crate::agents::not_tracked_hooks(agent, login_env) {
            projection
                .untracked
                .insert(definition.kind.to_owned(), reason);
        }
        let wired = definition.capabilities.local_session_discovery
            != LocalSessionDiscovery::Unsupported
            || (definition.has_wired_hook_install() && agent.hooks_installed(login_env));
        if !wired {
            continue;
        }
        projection.kinds.push(definition.kind.to_owned());
        if let Some(model) = agent.default_launch_model(login_env) {
            projection
                .default_models
                .insert(definition.kind.to_owned(), model);
        }
    }
    projection
}

fn probe_with<K: Eq + Hash>(
    memo: &Mutex<HashMap<K, MemoizedProjection>>,
    key: K,
    paths: &[PathBuf],
    probe: impl FnOnce() -> WiredAgentProjection,
) -> WiredAgentProjection {
    let mut memo = memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let before = stamp_inputs(paths);
    if let Some(cached) = memo.get(&key).filter(|cached| cached.inputs == before) {
        return cached.projection.clone();
    }
    let projection = probe();
    let after = stamp_inputs(paths);
    if before == after {
        memo.insert(
            key,
            MemoizedProjection {
                inputs: after,
                projection: projection.clone(),
            },
        );
        return projection;
    }
    memo.get(&key)
        .map(|cached| cached.projection.clone())
        .unwrap_or_default()
}

fn stamp_inputs(paths: &[PathBuf]) -> Vec<InputStamp> {
    paths
        .iter()
        .map(|path| {
            let Ok(metadata) = std::fs::metadata(path) else {
                return InputStamp {
                    path: path.clone(),
                    present: false,
                    modified_secs: 0,
                    modified_nanos: 0,
                    len: 0,
                };
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
            InputStamp {
                path: path.clone(),
                present: true,
                modified_secs: modified.as_ref().map_or(0, |time| time.as_secs()),
                modified_nanos: modified.map_or(0, |time| time.subsec_nanos()),
                len: metadata.len(),
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AgentProjectionPublication {
    pub(super) session_name: String,
    pub(super) wiring: WiredAgentProjection,
    pub(super) inputs: LocalSessionInputs,
    pub(super) observations: Vec<LocalSessionObservation>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct WatchedWait {
    kind: AgentKind,
    session_id: AgentSessionId,
    workspace: PathBuf,
}

/// Producer-side state persisted between local-session projection passes:
/// the publish cache (which may be seeded from disk so restarts skip an
/// identical rewrite) and this producer's own memory of watched `Waiting`
/// observations (always empty at startup and replaced on every pass
/// regardless of publish outcome).
#[derive(Clone, Debug, Default)]
pub(crate) struct AgentProjectionState {
    last_published: Option<AgentProjectionPublication>,
    watched_waits: BTreeSet<WatchedWait>,
}

impl AgentProjectionState {
    /// Seed the publish cache from a prior on-disk publication while keeping
    /// the watched-wait memory empty for this producer's first pass.
    pub(crate) fn seeded(last_published: Option<AgentProjectionPublication>) -> Self {
        Self {
            last_published,
            watched_waits: BTreeSet::new(),
        }
    }

    pub(super) fn last_published(&self) -> Option<&AgentProjectionPublication> {
        self.last_published.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn last_published_for_test(&self) -> Option<&AgentProjectionPublication> {
        self.last_published.as_ref()
    }
}

thread_local! {
    static AGENT_PROJECTION_PARSE_CACHE: ParseCache<AgentProjectionPublication> = const { ParseCache::new() };
}

/// Probe wiring and account-scoped local sessions without publishing.
pub(super) fn probe(
    state: &StatePaths,
    session_name: &str,
    inputs: LocalSessionInputs,
    pane_demands: &BTreeMap<AgentKind, Vec<PaneSessionDemand>>,
    machine: &MachineConfig,
) -> AgentProjectionPublication {
    let observations = inputs.discover(state, pane_demands, machine);
    AgentProjectionPublication {
        session_name: session_name.to_owned(),
        wiring: probe_current(),
        inputs,
        observations,
    }
}

/// Reconcile per-session context sidecars against this producer pass's
/// local-session `Waiting` observations before `publish_if_changed` and the
/// fold:
///
/// 1. For each `Waiting` lifecycle observation whose `(kind, session_id)` has a live row
///    (`ended_at.is_none()`), converge `wait_observed_at` to the observation's `last_activity`
///    (no-op when already equal, or when the stored `wait_released_at` is at or after the pre-probe
///    pass clock `now`).
/// 2. For each wait watched on this producer's previous pass whose probed `(kind, workspace)` no
///    longer reports it `Waiting`, stamp `wait_released_at` at `now` and clear `wait_observed_at`
///    in one write, then replace `state.watched_waits` with this pass's `Waiting` observations
///    (regardless of publish outcome).
/// 3. For each live `Running` row whose `(kind, normalized worktree_path)` was probed on this pass,
///    has no `Waiting` observation now, and was not handled by step 2, clear any stored
///    `wait_observed_at` without touching `wait_released_at` (level-triggered convergence across
///    host restarts and fresh producers).
///
/// Matches observations by `(kind, session_id)` rather than bound rows so
/// unbound observations (such as launched children) update their
/// sidecar. Posts one `StoreDelta` wake when at least one sidecar write lands.
pub(super) fn reconcile_observed_waits(
    runtime: &RuntimePaths,
    agents: &[crate::agents::AgentState],
    state: &mut AgentProjectionState,
    current: &AgentProjectionPublication,
    now: Timestamp,
) {
    let open_waits = waiting_observations(current);
    let previous = std::mem::replace(&mut state.watched_waits, watched_waits(current));
    let probed = current.inputs.normalized_keys();
    let live_rows: BTreeSet<(&AgentKind, &AgentSessionId)> = agents
        .iter()
        .filter(|agent| agent.ended_at.is_none())
        .map(|agent| (&agent.kind, &agent.agent_id))
        .collect();

    let mut wrote_any = false;
    for (&(kind, session_id), &wait_at) in &open_waits {
        if !live_rows.contains(&(kind, session_id)) {
            continue;
        }
        match crate::store::agent_context::record_wait_observed(
            runtime,
            kind.as_str(),
            session_id.as_str(),
            Some(wait_at),
            now,
        ) {
            Ok(wrote) => wrote_any |= wrote,
            Err(err) => {
                tracing::debug!(
                    kind = kind.as_str(),
                    session = %session_id,
                    tags.operation = "session.wait_observed",
                    error = &err as &dyn std::error::Error,
                    "sidebar: failed to record observed wait",
                );
            }
        }
    }

    let ended = ended_wait_sessions(&previous, &state.watched_waits, &probed);
    for &(kind, session_id) in &ended {
        match crate::store::agent_context::record_wait_release(
            runtime,
            kind.as_str(),
            session_id.as_str(),
            now,
        ) {
            Ok(wrote) => wrote_any |= wrote,
            Err(err) => {
                tracing::warn!(
                    kind = kind.as_str(),
                    session = %session_id,
                    tags.operation = "session.wait_release",
                    error = &err as &dyn std::error::Error,
                    "sidebar: failed to record wait release",
                );
            }
        }
    }

    if !probed.is_empty() {
        let mut cleared = BTreeSet::new();
        for agent in agents {
            if agent.ended_at.is_some() || agent.status != AgentStatus::Running {
                continue;
            }
            let key = (&agent.kind, &agent.agent_id);
            if open_waits.contains_key(&key) || ended.contains(&key) || !cleared.insert(key) {
                continue;
            }
            let Some(worktree) = agent.worktree_path.as_deref() else {
                continue;
            };
            let workspace = crate::utils::path::normalize_path_lexical(Path::new(worktree));
            if !probed.contains(&(agent.kind.clone(), workspace)) {
                continue;
            }
            match crate::store::agent_context::record_wait_observed(
                runtime,
                agent.kind.as_str(),
                agent.agent_id.as_str(),
                None,
                now,
            ) {
                Ok(wrote) => wrote_any |= wrote,
                Err(err) => {
                    tracing::debug!(
                        kind = agent.kind.as_str(),
                        session = %agent.agent_id,
                        tags.operation = "session.wait_observed_clear",
                        error = &err as &dyn std::error::Error,
                        "sidebar: failed to clear observed wait",
                    );
                }
            }
        }
    }

    if wrote_any {
        let _ = crate::wakeup::wake_store_delta(runtime, None, None);
    }
}

fn waiting_observations(
    publication: &AgentProjectionPublication,
) -> BTreeMap<(&AgentKind, &AgentSessionId), Timestamp> {
    let mut waits = BTreeMap::new();
    for observation in &publication.observations {
        if matches!(
            &observation.projection,
            LocalSessionProjection::Lifecycle(state) if state.status == AgentStatus::Waiting
        ) {
            waits
                .entry((&observation.kind, &observation.session_id))
                .and_modify(|existing: &mut Timestamp| {
                    *existing = (*existing).max(observation.last_activity);
                })
                .or_insert(observation.last_activity);
        }
    }
    waits
}

fn ended_wait_sessions<'a>(
    previous: &'a BTreeSet<WatchedWait>,
    current: &BTreeSet<WatchedWait>,
    probed: &BTreeSet<(AgentKind, PathBuf)>,
) -> BTreeSet<(&'a AgentKind, &'a AgentSessionId)> {
    if previous.is_empty() || probed.is_empty() {
        return BTreeSet::new();
    }
    let still_waiting: BTreeSet<_> = current
        .iter()
        .map(|wait| (&wait.kind, &wait.session_id))
        .collect();
    previous
        .iter()
        .filter(|wait| {
            probed.contains(&(wait.kind.clone(), wait.workspace.clone()))
                && !still_waiting.contains(&(&wait.kind, &wait.session_id))
        })
        .map(|wait| (&wait.kind, &wait.session_id))
        .collect()
}

fn watched_waits(publication: &AgentProjectionPublication) -> BTreeSet<WatchedWait> {
    publication
        .observations
        .iter()
        .filter(|observation| {
            matches!(
                &observation.projection,
                LocalSessionProjection::Lifecycle(state) if state.status == AgentStatus::Waiting
            )
        })
        .map(|observation| WatchedWait {
            kind: observation.kind.clone(),
            session_id: observation.session_id.clone(),
            workspace: crate::utils::path::normalize_path_lexical(&observation.workspace),
        })
        .collect()
}

pub(super) fn publish_if_changed(
    runtime: &RuntimePaths,
    fresh: &AgentProjectionPublication,
    state: &mut AgentProjectionState,
) {
    if let Err(err) = publish_with(
        &runtime.agent_projection_path(),
        fresh,
        &mut state.last_published,
    ) {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            error = %err,
            "agent-projection publication failed"
        );
    }
}

/// Read a same-session publication passively, without invoking an adapter.
pub(crate) fn read_publication(
    runtime: &RuntimePaths,
    session_name: &str,
) -> Option<AgentProjectionPublication> {
    AGENT_PROJECTION_PARSE_CACHE
        .with(|cache| cache.read_stamped_json(&runtime.agent_projection_path()))
        .filter(|published| published.session_name == session_name)
        .map(|published| published.as_ref().clone())
}

/// Read one same-session publication and filter observations through current
/// normalized inputs. Every miss fails closed without invoking an adapter.
pub(super) fn read_published(
    runtime: &RuntimePaths,
    session_name: &str,
    panes: &[PaneRef],
) -> AgentProjection {
    let inputs = LocalSessionInputs::from_panes(panes);
    let Some(published) = read_publication(runtime, session_name) else {
        return AgentProjection::default();
    };
    project_published(&published, &inputs)
}

pub(super) fn project_published_for_frame(
    published: &AgentProjectionPublication,
    base: &SidebarSnapshot,
    frame: Option<&super::frame::PaneFrame>,
) -> AgentProjection {
    if published.observations.is_empty() {
        return AgentProjection {
            wiring: published.wiring.clone(),
            local_sessions: Vec::new(),
        };
    }
    let panes = frame
        .map(|frame| base.card_admitted_live_panes(frame.to_pane_refs(), None))
        .unwrap_or_default();
    project_published(published, &LocalSessionInputs::from_panes(&panes))
}

pub(super) fn project_published(
    published: &AgentProjectionPublication,
    inputs: &LocalSessionInputs,
) -> AgentProjection {
    let admitted = published
        .inputs
        .normalized_keys()
        .intersection(&inputs.normalized_keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let local_sessions = published
        .observations
        .iter()
        .filter(|observation| {
            admitted.contains(&(
                observation.kind.clone(),
                crate::utils::path::normalize_path_lexical(&observation.workspace),
            ))
        })
        .cloned()
        .collect();
    AgentProjection {
        wiring: published.wiring.clone(),
        local_sessions,
    }
}

fn publish_with(
    path: &Path,
    published: &AgentProjectionPublication,
    last_published: &mut Option<AgentProjectionPublication>,
) -> crate::disk::atomic::Result<bool> {
    if last_published.as_ref() == Some(published) {
        return Ok(false);
    }
    crate::disk::atomic::write_temp_then_rename_cache(path, published)?;
    *last_published = Some(published.clone());
    Ok(true)
}

#[cfg(feature = "testkit")]
pub(crate) fn run_host_projection_pass(
    snapshot: &SidebarSnapshot,
    panes: &[PaneRef],
    state: &StatePaths,
    runtime: &RuntimePaths,
    session_name: &str,
    machine: &MachineConfig,
    last_published: &mut Option<AgentProjectionPublication>,
) -> crate::disk::atomic::Result<crate::testkit::HostProjectionPass> {
    let admitted = snapshot.card_admitted_live_panes(panes.to_vec(), None);
    let inputs = LocalSessionInputs::from_panes(&admitted);
    let pane_demands = inputs.pane_demands(snapshot, &admitted);
    let observations = inputs.discover(state, &pane_demands, machine);
    let observation_count = observations.len();
    let publication = AgentProjectionPublication {
        session_name: session_name.to_owned(),
        wiring: WiredAgentProjection::default(),
        inputs,
        observations,
    };
    let published = publish_with(
        &runtime.agent_projection_path(),
        &publication,
        last_published,
    )?;
    Ok(crate::testkit::HostProjectionPass {
        observations: observation_count,
        published,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use jiff::Timestamp;

    use super::*;
    use crate::agents::LocalSessionProjection;
    use crate::ids::{AgentSessionId, WorkspaceId};

    fn projection(kind: &str) -> WiredAgentProjection {
        WiredAgentProjection {
            kinds: vec![kind.to_owned()],
            default_models: BTreeMap::new(),
            untracked: BTreeMap::new(),
        }
    }

    #[test]
    fn publication_preserves_optional_untracked_reasons() {
        let old = serde_json::json!({
            "session_name": "room",
            "wiring": {"kinds": ["unregistered"], "default_models": {}},
            "inputs": {"by_kind": {}},
            "observations": [],
        });
        let parsed: AgentProjectionPublication = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(parsed.wiring.kinds, ["unregistered"]);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), old);
        let mut with_reason = old;
        with_reason["wiring"]["untracked"] = serde_json::json!({
            "unregistered": {"reason": "hooks_blocked", "fix": "enable hooks, then restart"}
        });
        let parsed: AgentProjectionPublication =
            serde_json::from_value(with_reason.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), with_reason);
    }

    fn observation(workspace: &Path, session: &str) -> LocalSessionObservation {
        let now = Timestamp::from_second(1_750_000_000).expect("fixed timestamp");
        LocalSessionObservation {
            login: None,
            kind: AgentKind::new_unchecked("kiro"),
            session_id: AgentSessionId::from(session),
            workspace: workspace.to_path_buf(),
            transcript_path: workspace.join(format!("{session}.json")),
            created_at: now,
            fresh_binding_at: Some(now),
            first_event_at: Some(now),
            last_activity: now,
            projection: LocalSessionProjection::IdentityOnly,
        }
    }

    fn local_inputs(root: &Path) -> LocalSessionInputs {
        LocalSessionInputs {
            by_kind: BTreeMap::from([(
                AgentKind::new_unchecked("kiro"),
                vec![root.join("a"), root.join("b")],
            )]),
        }
    }

    #[test]
    fn unchanged_and_missing_to_present_inputs_control_probes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        let memo = Mutex::new(HashMap::new());
        let calls = Cell::new(0);
        let run = || {
            probe_with(&memo, (), std::slice::from_ref(&path), || {
                calls.set(calls.get() + 1);
                projection("codex")
            })
        };
        assert_eq!(run(), projection("codex"));
        assert_eq!(run(), projection("codex"));
        assert_eq!(calls.get(), 1);
        std::fs::write(&path, "wired").unwrap();
        assert_eq!(run(), projection("codex"));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn raced_probe_keeps_prior_projection_and_retries() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        std::fs::write(&path, "old").unwrap();
        let memo = Mutex::new(HashMap::new());
        assert_eq!(
            probe_with(&memo, (), std::slice::from_ref(&path), || projection("old")),
            projection("old")
        );
        std::fs::write(&path, "changed-before").unwrap();
        let raced = probe_with(&memo, (), std::slice::from_ref(&path), || {
            std::fs::write(&path, "changed-during-probe-and-longer").unwrap();
            projection("mixed")
        });
        assert_eq!(raced, projection("old"));
        assert_eq!(
            probe_with(&memo, (), std::slice::from_ref(&path), || projection("new")),
            projection("new")
        );
    }

    #[test]
    fn local_session_discovery_batches_each_kind_once() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = local_inputs(dir.path());
        let calls = Cell::new(0);
        let observed = inputs.discover_with(|kind, workspaces| {
            calls.set(calls.get() + 1);
            assert_eq!(kind.as_str(), "kiro");
            assert_eq!(workspaces.len(), 2);
            vec![
                observation(workspaces[1], "b"),
                observation(workspaces[0], "a"),
            ]
        });

        assert_eq!(calls.get(), 1);
        assert_eq!(observed[0].session_id.as_str(), "a");
        assert_eq!(observed[1].session_id.as_str(), "b");
    }

    #[test]
    fn local_session_inputs_ignore_agent_birth_argv_after_a_shell_takes_over() {
        let mut pane = crate::sidebar::test_support::pane("1", "zsh", "/repo");
        pane.spawn_command = Some("/bin/rimz agents exec claude --worktree-path /repo".to_owned());

        assert_eq!(candidate_pane_agent_kind(&pane), None);
        pane.command = Some("rimz".to_owned());
        assert_eq!(candidate_pane_agent_kind(&pane), Some("claude"));
    }

    #[test]
    fn semantic_publication_writes_once_per_change() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = RuntimePaths::under(
            crate::WorkspaceId::from_project_root(temp.path()),
            temp.path(),
        )
        .unwrap();
        runtime.ensure_dirs().unwrap();
        let path = runtime.agent_projection_path();
        let published = AgentProjectionPublication {
            session_name: "room".to_owned(),
            wiring: projection("codex"),
            inputs: LocalSessionInputs::default(),
            observations: Vec::new(),
        };
        let mut last_published = None;
        assert!(publish_with(&path, &published, &mut last_published).unwrap());
        assert_eq!(read_publication(&runtime, "room"), Some(published.clone()));
        assert!(!publish_with(&path, &published, &mut last_published).unwrap());

        let published = AgentProjectionPublication {
            wiring: projection("claude"),
            ..published
        };
        assert!(publish_with(&path, &published, &mut last_published).unwrap());
        assert_eq!(read_publication(&runtime, "room"), Some(published.clone()));
        assert!(publish_with(&path, &published, &mut None).unwrap());

        let mut restarted = read_publication(&runtime, "room");
        assert!(
            !publish_with(&path, &published, &mut restarted).unwrap(),
            "a restart seeded from disk does not rewrite an unchanged publication"
        );
    }

    #[test]
    fn local_session_projection_uses_published_current_intersection() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = local_inputs(dir.path());
        let kind = AgentKind::new_unchecked("kiro");
        let publication = AgentProjectionPublication {
            session_name: "room".to_owned(),
            wiring: projection("kiro"),
            inputs: inputs.clone(),
            observations: vec![
                observation(&inputs.by_kind[&kind][0], "a"),
                observation(&inputs.by_kind[&kind][1], "b"),
            ],
        };
        let mut current = inputs.clone();
        current.by_kind.get_mut(&kind).unwrap().remove(0);
        current
            .by_kind
            .get_mut(&kind)
            .unwrap()
            .push(dir.path().join("c"));

        assert_eq!(
            project_published(&publication, &current).local_sessions,
            vec![observation(&inputs.by_kind[&kind][1], "b")],
            "removed inputs disappear and new inputs wait for publication",
        );
    }

    #[test]
    fn observation_account_is_optional_on_the_wire() {
        let mut observation = observation(Path::new("/repo"), "a");
        let unstamped = serde_json::to_value(&observation).unwrap();
        assert!(unstamped.get("login").is_none());
        assert_eq!(
            serde_json::from_value::<LocalSessionObservation>(unstamped).unwrap(),
            observation
        );

        observation.login = Some("work".parse().unwrap());
        let stamped = serde_json::to_value(&observation).unwrap();
        assert_eq!(stamped["login"], "work");
        assert_eq!(
            serde_json::from_value::<LocalSessionObservation>(stamped).unwrap(),
            observation
        );
    }

    #[test]
    fn unchanged_projection_file_reuses_one_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-projection.json");
        let publication = AgentProjectionPublication {
            session_name: "room".to_owned(),
            wiring: projection("kiro"),
            inputs: local_inputs(dir.path()),
            observations: Vec::new(),
        };
        crate::disk::atomic::write_temp_then_rename_cache(&path, &publication).unwrap();

        let first = AGENT_PROJECTION_PARSE_CACHE
            .with(|cache| cache.read_stamped_json(&path))
            .unwrap();
        let second = AGENT_PROJECTION_PARSE_CACHE
            .with(|cache| cache.read_stamped_json(&path))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn consumer_reads_fail_closed_for_missing_malformed_and_wrong_session_files() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = WorkspaceId::from_project_root(temp.path());
        let runtime = RuntimePaths::under(workspace, temp.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        assert_eq!(
            read_published(&runtime, "room", &[]),
            AgentProjection::default()
        );
        std::fs::write(runtime.agent_projection_path(), "not json").unwrap();
        assert!(
            read_published(&runtime, "room", &[])
                .wiring
                .kinds
                .is_empty()
        );
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.agent_projection_path(),
            &AgentProjectionPublication {
                session_name: "other".to_owned(),
                wiring: projection("codex"),
                inputs: LocalSessionInputs::default(),
                observations: Vec::new(),
            },
        )
        .unwrap();
        assert!(
            read_published(&runtime, "room", &[])
                .wiring
                .kinds
                .is_empty()
        );
        assert_eq!(
            read_published(&runtime, "other", &[]).wiring,
            projection("codex")
        );
    }

    #[test]
    fn probe_adapters_pins_every_builtin_and_plugins() {
        let builtins: Vec<_> = crate::agents::all_definitions().collect();
        assert_eq!(builtins.len(), 18);

        let home = tempfile::tempdir().unwrap();
        let login_env = BTreeMap::from(
            [
                ("HOME", home.path().to_path_buf()),
                ("XDG_CONFIG_HOME", home.path().join("config")),
                ("XDG_DATA_HOME", home.path().join("data")),
            ]
            .map(|(key, path)| (key.to_owned(), path.display().to_string())),
        );
        let _plugins = crate::agents::registry::overlay_standard_test_plugins();
        let probed = probe_adapters(&login_env);
        let wired = |kind: &str| probed.kinds.iter().any(|wired| wired == kind);

        for kind in ["antigravity", "claude", "codex", "deepseek", "grok", "kiro"] {
            assert!(wired(kind), "{kind} is wired through local discovery");
        }
        // Copilot and Droid resolve their hook files from the process environment, so hooks
        // another test installs in the shared sandbox home move them between the wired kinds
        // and the untracked ones. The pin holds what the install fact decides: a kind whose
        // hooks RimZ manages lands in one of the two, a self-managed plugin in neither.
        let mut actual: Vec<_> = builtins
            .iter()
            .map(|definition| definition.spec().kind)
            .chain(["testbot", "minimalbot"])
            .map(|kind| (kind, wired(kind) || probed.untracked.contains_key(kind)))
            .collect();
        actual.sort_unstable_by_key(|(kind, _)| *kind);
        assert_eq!(
            actual,
            [
                ("amp", true),
                ("antigravity", true),
                ("claude", true),
                ("codex", true),
                ("copilot", true),
                ("deepseek", true),
                ("droid", true),
                ("grok", true),
                ("hermes", true),
                ("kimi", true),
                ("kiro", true),
                ("minimalbot", false),
                ("minimax", true),
                ("muse", true),
                ("omp", true),
                ("opencode", true),
                ("pi", true),
                ("qoder", true),
                ("qwen", true),
                ("testbot", false),
            ]
        );

        // Pin the installed-hooks branch of `probe_adapters`: Pi has no local
        // session discovery and resolves its extension path solely from
        // `login_env`, so installing its hooks into the scratch home must move
        // it from `untracked` into `kinds` without touching anything outside
        // the scratch home.
        assert!(
            !wired("pi") && probed.untracked.contains_key("pi"),
            "pi must be untracked and not wired on an empty home: {probed:?}"
        );
        let pi = crate::agents::find_definition("pi").expect("pi adapter");
        let report = pi
            .install_hooks(&login_env, crate::agents::HookInstallOptions::default())
            .expect("install pi hooks into scratch home");
        assert!(
            !report.files.is_empty()
                && report
                    .files
                    .iter()
                    .all(|file| file.path.starts_with(home.path())),
            "pi hook install must stay inside scratch home {}: {:?}",
            home.path().display(),
            report.files
        );
        let after_install = probe_adapters(&login_env);
        assert!(
            after_install.kinds.iter().any(|kind| kind == "pi"),
            "pi must be wired after installing its hooks: {after_install:?}"
        );
        assert!(
            !after_install.untracked.contains_key("pi"),
            "pi must leave untracked after installing its hooks: {after_install:?}"
        );
    }

    #[test]
    fn normalize_observations_orders_by_comparator_dedups_and_skips_unchanged_publish() {
        let t1 = Timestamp::from_second(1_750_000_001).expect("fixed timestamp");
        let t2 = Timestamp::from_second(1_750_000_002).expect("fixed timestamp");
        let base = |kind: &str, ws: &str, sid: &str| {
            let mut obs = observation(Path::new(ws), sid);
            obs.kind = AgentKind::new_unchecked(kind);
            obs.transcript_path = PathBuf::from("/t/a");
            obs.created_at = t1;
            obs.last_activity = t1;
            obs.first_event_at = Some(t1);
            obs.fresh_binding_at = Some(t1);
            obs
        };
        let alpha = |last: Timestamp, first: Option<Timestamp>, fresh: Option<Timestamp>| {
            let mut obs = base("antigravity", "/ws/a", "a");
            obs.login = Some("alpha".parse().unwrap());
            obs.last_activity = last;
            obs.first_event_at = first;
            obs.fresh_binding_at = fresh;
            obs
        };
        let mut no_login = base("antigravity", "/ws/a", "a");
        no_login.transcript_path = PathBuf::from("/t/z");
        no_login.fresh_binding_at = None;
        let expected = vec![
            no_login,
            alpha(t1, Some(t2), Some(t2)),
            alpha(t2, Some(t1), None),
            alpha(t2, Some(t1), Some(t1)),
            alpha(t2, Some(t2), None),
            base("antigravity", "/ws/a", "z"),
            base("antigravity", "/ws/b", "a"),
            base("kiro", "/ws/a", "a"),
        ];

        let mut dup = expected[0].clone();
        dup.workspace = PathBuf::from("/ws/a/./sub/..");
        dup.transcript_path = PathBuf::from("/t/./z");
        let mut forward = expected.clone();
        forward.push(dup.clone());
        let mut reversed: Vec<_> = expected.iter().rev().cloned().collect();
        reversed.insert(3, dup);
        normalize_observations(&mut forward);
        normalize_observations(&mut reversed);
        assert_eq!(forward, expected);
        assert_eq!(reversed, expected);

        let temp = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(temp.path()), temp.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let path = runtime.agent_projection_path();
        let first_pub = AgentProjectionPublication {
            session_name: "room".to_owned(),
            wiring: projection("antigravity"),
            inputs: local_inputs(temp.path()),
            observations: forward,
        };
        let second_pub = AgentProjectionPublication {
            observations: reversed,
            ..first_pub.clone()
        };
        let mut last_published = None;
        assert!(publish_with(&path, &first_pub, &mut last_published).unwrap());
        assert!(
            !publish_with(&path, &second_pub, &mut last_published).unwrap(),
            "permuted equivalent observations must normalize identically and skip publish"
        );
    }

    #[test]
    fn wiring_memo_isolates_frames_with_differing_provider_env() {
        let home = tempfile::tempdir().unwrap();
        let base_env = BTreeMap::from([("HOME".to_owned(), home.path().display().to_string())]);
        let mut relocated_env = base_env.clone();
        relocated_env.insert("OMP_PROFILE".to_owned(), "work".to_owned());

        let first =
            crate::utils::env::with_frame(base_env, home.path().to_path_buf(), probe_current);
        let second =
            crate::utils::env::with_frame(relocated_env, home.path().to_path_buf(), probe_current);

        assert_eq!(
            first.untracked.get("omp").map(|entry| entry.reason),
            Some(crate::agents::NotTrackedReason::HooksMissing)
        );
        assert_eq!(
            second.untracked.get("omp").map(|entry| entry.reason),
            Some(crate::agents::NotTrackedReason::HooksBlocked)
        );
    }

    #[test]
    fn raced_probe_does_not_leak_another_keys_projection() {
        let temp = tempfile::tempdir().unwrap();
        let path_a = temp.path().join("a.json");
        let path_b = temp.path().join("b.json");
        std::fs::write(&path_a, "a").unwrap();
        std::fs::write(&path_b, "b").unwrap();
        let memo = Mutex::new(HashMap::new());
        assert_eq!(
            probe_with(&memo, "frame-a", std::slice::from_ref(&path_a), || {
                projection("codex")
            }),
            projection("codex")
        );
        let raced = probe_with(&memo, "frame-b", std::slice::from_ref(&path_b), || {
            std::fs::write(&path_b, "changed-during-probe").unwrap();
            projection("mixed")
        });
        assert_eq!(raced, WiredAgentProjection::default());
    }
}
