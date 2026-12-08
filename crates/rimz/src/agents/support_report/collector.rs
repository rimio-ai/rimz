//! Kind-neutral replay collector for the versioned adapter sample corpus.
//!
//! Drives each adapter's own hook, statusline, local-context, and local-session decoders over
//! isolated temporary provider homes and a temporary event log folded with [`RollupCursor::fold`],
//! then projects cards through [`SidebarSnapshot`] at sample time.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use jiff::Timestamp;
use serde::Serialize;
use tempfile::TempDir;

use crate::agents::context::record::AgentContextRecord;
use crate::agents::context::{AgentContext, TurnSettleOutcome};
use crate::agents::definition::{AgentDefinition, LocalSessionDiscovery};
use crate::agents::lifecycle::AskKind;
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{
    ChannelInput, Checkpoint, Provenance, Sample, Step, resolve_provider_home,
};
use crate::agents::state::AgentStatus;
use crate::agents::{
    AgentHookClass, AgentLifecycleObservation, ContextObservation, HookOutput,
    LocalContextRefreshCtx, LocalSessionObservation, PROVIDER_REST_EVENT, RefreshTrigger,
};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::store::event::EventEnvelope;
use crate::store::event_log;
use crate::store::snapshot::{AgentCard, RollupCursor, SidebarRow, SidebarSnapshot};

const SYNTHETIC_SESSION_NAME: &str = "support-report-sample";
const SYNTHETIC_PANE_RAW_ID: &str = "%1";

/// Expected checkpoint fields asserted by a sample.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct CheckpointExpected {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<AgentStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) context_fill_pct: Option<u8>,
}

impl From<&Checkpoint> for CheckpointExpected {
    fn from(checkpoint: &Checkpoint) -> Self {
        Self {
            status: checkpoint.status,
            context_fill_pct: checkpoint.context_fill_pct,
        }
    }
}

/// Projected card values observed at one checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct CheckpointProjected {
    pub(super) status: Option<AgentStatus>,
    pub(super) context_fill_pct: Option<u8>,
}

/// A sample checkpoint whose asserted fields did not match the projected card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct UnmetCheckpoint {
    pub(super) checkpoint: usize,
    pub(super) expected: CheckpointExpected,
    pub(super) projected: CheckpointProjected,
}

/// Result of replaying one versioned sample through the production decoders and projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReplayedSample {
    pub(super) scenario: String,
    pub(super) provenance: Provenance,
    pub(super) unmet: Vec<UnmetCheckpoint>,
}

/// Mirror of CLI hook ingress's native-ask gate: drop an `AwaitingUser` decode when the adapter
/// does not declare `capabilities.native_ask_ui`.
pub(super) fn admit_decoded_hook(native_ask_ui: bool, decoded: &HookOutput) -> bool {
    !(decoded.class() == AgentHookClass::AwaitingUser && !native_ask_ui)
}

/// Replay one sample from a fresh provider home and temporary event log, evaluating every
/// checkpoint against the projected card at sample time.
pub(super) fn replay_sample(sample: &Sample) -> Result<ReplayedSample, String> {
    let agent = definition_by_kind(&sample.adapter)
        .map_err(|err| format!("resolving adapter `{}`: {err}", sample.adapter))?;
    let provider_home = TempDir::new().map_err(|err| format!("creating provider home: {err}"))?;
    let state_root = TempDir::new().map_err(|err| format!("creating state dir: {err}"))?;
    let workspace_id = WorkspaceId::from_project_root(Path::new(&sample.workspace));
    let paths = StatePaths::under(workspace_id.clone(), state_root.path())
        .map_err(|err| format!("building state paths: {err}"))?;
    paths
        .ensure_dirs()
        .map_err(|err| format!("creating state dirs: {err}"))?;
    let pricing_cache_path = state_root.path().join("pricing.json");

    let login_env = provider_login_env(agent, provider_home.path());
    let kind_id = agent.spec().kind_id();

    let mut cursor = RollupCursor::new();
    let mut context_records: BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord> =
        BTreeMap::new();
    let mut session_id: Option<AgentSessionId> = None;
    let mut last_input_time: Option<Timestamp> = None;
    let mut checkpoint_index = 0usize;
    let mut unmet = Vec::new();

    for step in &sample.steps {
        match step {
            Step::Input(input) => {
                let step_time = sample.step_timestamp(input.offset_ms);
                last_input_time = Some(step_time);
                match &input.channel {
                    ChannelInput::Transcript { path, rows }
                    | ChannelInput::SessionFile { path, rows } => {
                        append_jsonl_rows(provider_home.path(), path, rows)?;
                    }
                    ChannelInput::Hook { event, payload } => {
                        let resolved = resolve_provider_home(payload, provider_home.path());
                        let mut decoded = agent
                            .decode_hook(event, &resolved, &login_env)
                            .map_err(|err| format!("decoding hook `{event}`: {err}"))?;
                        if !admit_decoded_hook(agent.spec().capabilities.native_ask_ui, &decoded) {
                            continue;
                        }
                        if decoded.reports_provider_rest() {
                            apply_provider_rest(
                                agent,
                                &workspace_id,
                                &paths,
                                &mut cursor,
                                &decoded,
                                step_time,
                                &mut session_id,
                            )?;
                            continue;
                        }
                        if let Some(mut obs) = decoded.take_observed_context() {
                            normalize_context_observation(&mut obs, step_time);
                            record_context_observation(
                                agent,
                                obs,
                                step_time,
                                &mut session_id,
                                &mut context_records,
                            );
                        }
                        if let Some(obs) = decoded.take_lifecycle() {
                            append_lifecycle_observation(
                                agent,
                                &workspace_id,
                                &paths,
                                decoded.event_name(),
                                obs,
                                step_time,
                                &mut session_id,
                            )?;
                        }
                    }
                    ChannelInput::Statusline { payload } => {
                        let resolved = resolve_provider_home(payload, provider_home.path());
                        if let Some(mut obs) = agent.observe_context(agent.spec().kind, &resolved) {
                            let provider_at_rest = obs.provider_at_rest;
                            normalize_context_observation(&mut obs, step_time);
                            record_context_observation(
                                agent,
                                obs,
                                step_time,
                                &mut session_id,
                                &mut context_records,
                            );
                            if provider_at_rest {
                                let decoded = agent
                                    .decode_hook(PROVIDER_REST_EVENT, &resolved, &login_env)
                                    .map_err(|err| {
                                        format!("decoding hook `{PROVIDER_REST_EVENT}`: {err}")
                                    })?;
                                if decoded.reports_provider_rest() {
                                    apply_provider_rest(
                                        agent,
                                        &workspace_id,
                                        &paths,
                                        &mut cursor,
                                        &decoded,
                                        step_time,
                                        &mut session_id,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
            Step::Checkpoint(checkpoint) => {
                let checkpoint_time = last_input_time.unwrap_or(sample.clock_epoch);
                let (_, rollup, _) = cursor
                    .fold(&paths)
                    .map_err(|err| format!("folding event log: {err}"))?;
                let panes = vec![synthetic_live_pane(agent, &sample.workspace)];
                let mut snapshot = SidebarSnapshot::build_with_agents(
                    workspace_id.clone(),
                    rollup.to_vec(),
                    checkpoint_time,
                );

                let local_observations = discover_local_sessions_by_mode(
                    agent,
                    &snapshot,
                    &panes,
                    &kind_id,
                    &sample.workspace,
                    &login_env,
                    checkpoint_time,
                );
                if session_id.is_none()
                    && let [only] = local_observations.as_slice()
                    && only.kind == kind_id
                {
                    session_id = Some(only.session_id.clone());
                }
                snapshot = snapshot.with_local_sessions(&panes, local_observations);

                refresh_local_context_for_agents(
                    agent,
                    &snapshot,
                    &kind_id,
                    &login_env,
                    &pricing_cache_path,
                    checkpoint_time,
                    &mut context_records,
                );
                snapshot = snapshot
                    .with_agent_context(context_records.values().cloned().collect())
                    .with_live_panes(panes, None);

                let card = session_id.as_ref().and_then(|id| {
                    snapshot
                        .rows()
                        .find(|row| row.id == id.as_str())
                        .and_then(SidebarRow::as_agent)
                });
                let projected = CheckpointProjected {
                    status: card.map(|card| card.status),
                    context_fill_pct: card.and_then(AgentCard::context_gauge_percent),
                };
                if !checkpoint_met(checkpoint, &projected) {
                    unmet.push(UnmetCheckpoint {
                        checkpoint: checkpoint_index,
                        expected: CheckpointExpected::from(checkpoint),
                        projected,
                    });
                }
                checkpoint_index += 1;
            }
        }
    }

    Ok(ReplayedSample {
        scenario: sample.scenario.clone(),
        provenance: sample.provenance,
        unmet,
    })
}

fn append_lifecycle_observation(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    event_name: &str,
    mut obs: AgentLifecycleObservation,
    step_time: Timestamp,
    session_id: &mut Option<AgentSessionId>,
) -> Result<(), String> {
    obs.pane_id.get_or_insert_with(synthetic_pane_id);
    if obs.parent_agent_id.is_none()
        && let Some(id) = obs.agent_id.as_ref()
    {
        *session_id = Some(id.clone());
    }
    let mut envelope = EventEnvelope::agent_lifecycle(
        workspace_id.clone(),
        SYNTHETIC_SESSION_NAME,
        agent.spec().kind,
        event_name,
        &obs,
    );
    envelope.timestamp = step_time;
    event_log::append(&paths.events_log, &envelope)
        .map_err(|err| format!("appending lifecycle event: {err}"))
}

fn apply_provider_rest(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    decoded: &HookOutput,
    step_time: Timestamp,
    session_id: &mut Option<AgentSessionId>,
) -> Result<(), String> {
    let Some(agent_id) = decoded.event_agent_id() else {
        return Ok(());
    };
    let (_, rollup, _) = cursor
        .fold(paths)
        .map_err(|err| format!("folding event log: {err}"))?;
    let Some(row) = rollup.find(agent.spec().kind, agent_id) else {
        return Ok(());
    };
    let Some(obs) = row.provider_rest_observation(decoded, step_time) else {
        return Ok(());
    };
    append_lifecycle_observation(
        agent,
        workspace_id,
        paths,
        decoded.event_name(),
        obs,
        step_time,
        session_id,
    )
}

fn provider_login_env(agent: &AgentDefinition, provider_home: &Path) -> BTreeMap<String, String> {
    let home = provider_home.to_string_lossy().into_owned();
    agent
        .config_home_env_keys()
        .iter()
        .map(|&key| (key.to_owned(), home.clone()))
        .collect()
}

fn synthetic_pane_id() -> PaneId {
    PaneId::from_parts(MuxName::Tmux, SYNTHETIC_PANE_RAW_ID)
}

fn synthetic_live_pane(agent: &AgentDefinition, workspace: &str) -> PaneRef {
    let mut pane = PaneRef::from_id(synthetic_pane_id());
    pane.session_name = SYNTHETIC_SESSION_NAME.to_owned();
    pane.command = agent
        .spec()
        .launch
        .program
        .or_else(|| agent.spec().bin_names.first().copied())
        .map(str::to_owned);
    pane.cwd = Some(workspace.to_owned());
    pane.hosted_agent_kind = Some(agent.spec().kind_id());
    pane
}

fn append_jsonl_rows(
    provider_home: &Path,
    relative_path: &str,
    rows: &[serde_json::Value],
) -> Result<(), String> {
    let rel = Path::new(relative_path);
    if rel.is_absolute()
        || rel.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!(
            "staged file path `{relative_path}` must stay relative to provider home"
        ));
    }
    let full = provider_home.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("creating staged dir `{}`: {err}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&full)
        .map_err(|err| format!("opening staged file `{}`: {err}", full.display()))?;
    for row in rows {
        let encoded = serde_json::to_string(row)
            .map_err(|err| format!("encoding staged JSONL row for `{relative_path}`: {err}"))?;
        writeln!(file, "{encoded}")
            .map_err(|err| format!("writing staged JSONL row for `{relative_path}`: {err}"))?;
    }
    Ok(())
}

/// Neutralize wall-clock instants stamped by `observe_context` while leaving transcript-origin
/// instants untouched.
fn normalize_context_observation(obs: &mut ContextObservation, step_time: Timestamp) {
    let raw_observed_at = obs.context.observed_at;
    obs.context.observed_at = step_time;
    if let Some(settle) = &mut obs.context.settle
        && settle.outcome == TurnSettleOutcome::NativeWait
    {
        settle.at = step_time;
    }
    if let Some(limits) = &mut obs.context.rate_limits {
        for window in &mut limits.windows {
            if window.observed_at == Some(raw_observed_at) {
                window.observed_at = Some(step_time);
            }
        }
    }
    if let Some(error) = &mut obs.context.turn_error
        && error.at == raw_observed_at
    {
        error.at = step_time;
    }
}

fn record_context_observation(
    agent: &AgentDefinition,
    obs: ContextObservation,
    step_time: Timestamp,
    session_id: &mut Option<AgentSessionId>,
    context_records: &mut BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
) {
    session_id.get_or_insert_with(|| obs.agent_id.clone());
    let key = (agent.spec().kind_id(), obs.agent_id.clone());
    let record = context_records.entry(key).or_insert_with(|| {
        AgentContextRecord::new(
            agent.spec().kind,
            obs.agent_id.as_str(),
            AgentContext::new(agent.spec().kind, step_time),
        )
    });
    record.apply_context_refresh(
        agent.spec().kind,
        obs.agent_id.as_str(),
        obs.context,
        None,
        obs.turn_error_observed,
    );
}

fn discover_local_sessions_by_mode(
    agent: &AgentDefinition,
    snapshot: &SidebarSnapshot,
    panes: &[PaneRef],
    kind_id: &AgentKind,
    workspace: &str,
    login_env: &BTreeMap<String, String>,
    checkpoint_time: Timestamp,
) -> Vec<LocalSessionObservation> {
    match agent.spec().capabilities.local_session_discovery {
        LocalSessionDiscovery::Unsupported => Vec::new(),
        LocalSessionDiscovery::FullScan => {
            agent.discover_local_sessions(&[Path::new(workspace)], login_env)
        }
        LocalSessionDiscovery::PerPane => {
            let workspaces = [PathBuf::from(workspace)];
            let demands = snapshot.pane_session_demands(panes, kind_id, &workspaces);
            agent
                .discover_pane_sessions(&demands, login_env, checkpoint_time)
                .unwrap_or_default()
        }
    }
}

fn refresh_local_context_for_agents(
    agent: &AgentDefinition,
    snapshot: &SidebarSnapshot,
    kind_id: &AgentKind,
    login_env: &BTreeMap<String, String>,
    pricing_cache_path: &Path,
    checkpoint_time: Timestamp,
    context_records: &mut BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
) {
    for state in snapshot.root_agents() {
        if state.kind != *kind_id {
            continue;
        }
        let key = (state.kind.clone(), state.agent_id.clone());
        let prior = context_records.get(&key);
        let open_permission_since = (state.status == AgentStatus::Waiting
            && state
                .open_ask
                .as_ref()
                .is_some_and(|ask| ask.kind == AskKind::Permission))
        .then_some(state.waiting_since)
        .flatten();
        let model_hint = state
            .model
            .as_deref()
            .or_else(|| prior.and_then(|record| record.context.model_id.as_deref()));
        let refresh = agent.local_context_refresh(
            RefreshTrigger::Tick,
            &LocalContextRefreshCtx {
                open_permission_since,
                prior_permission_settle: prior.and_then(|record| record.context.permission_settle),
                login_env,
                agent_id: state.agent_id.as_str(),
                model_hint,
                prior_session_name: prior.and_then(|record| record.context.session_name.as_deref()),
                prior_model_display_name: prior
                    .and_then(|record| record.context.model_display_name.as_deref()),
                current_transcript_path: state.transcript_path.as_deref(),
                prior_transcript_path: prior.and_then(|record| record.transcript_path.as_deref()),
                prior_transcript_stat: prior.and_then(|record| record.transcript_stat.as_ref()),
                prior_spend_fold: prior.and_then(|record| record.spend_fold.as_ref()),
                prior_model_context_limits_key: prior
                    .and_then(|record| record.model_context_limits_key.as_ref()),
                shared_pricing_cache_path: pricing_cache_path,
            },
        );
        if let Some(refresh) = refresh {
            let record = context_records.entry(key).or_insert_with(|| {
                AgentContextRecord::new(
                    agent.spec().kind,
                    state.agent_id.as_str(),
                    AgentContext::new(agent.spec().kind, checkpoint_time),
                )
            });
            record.apply_local_refresh(agent.spec(), refresh, checkpoint_time);
        }
    }
}

fn checkpoint_met(checkpoint: &Checkpoint, projected: &CheckpointProjected) -> bool {
    checkpoint
        .status
        .is_none_or(|expected| projected.status == Some(expected))
        && checkpoint
            .context_fill_pct
            .is_none_or(|expected| projected.context_fill_pct == Some(expected))
}
