//! Kind-neutral replay collector for the versioned adapter sample corpus.
//!
//! Drives each adapter's own hook, statusline, local-context, and local-session decoders over
//! isolated temporary provider homes and a temporary event log folded with [`RollupCursor::fold`],
//! then projects cards through [`SidebarSnapshot`] at sample time.
//!
//! Reachable code: `cli/` is binary-only, so report values the CLI builds must come from a
//! library projection; and `cargo xtask invariants` rejects `crate::sidebar` here despite
//! `#[cfg(test)]` (only `tests.rs`, `*_tests.rs`, and `tests/` paths are exempt).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use jiff::Timestamp;
use serde::Serialize;
use tempfile::TempDir;

use crate::agent_activity::{self, ToolRun};
use crate::agents::context::record::AgentContextRecord;
use crate::agents::context::{AgentContext, AgentTurnError, TurnSettleOutcome};
use crate::agents::definition::{AgentDefinition, LocalSessionDiscovery};
use crate::agents::lifecycle::{AskKind, LifecycleSignal, TurnPhase};
use crate::agents::local_session_cache::normalized_workspace_inputs;
use crate::agents::pricing;
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{
    ChannelInput, Checkpoint, CheckpointAccountCapacity, CheckpointAccountEntitlement,
    CheckpointAccountExtraCredits, CheckpointAccountLogin, CheckpointAccountPlan,
    CheckpointAccountWindow, CheckpointCompactionScale, CheckpointHistoryEffort,
    CheckpointHistoryFastPricing, CheckpointHistoryMessage, CheckpointHistoryModel,
    CheckpointHistoryProvider, CheckpointHistorySpend, CheckpointHistorySpendDedup,
    CheckpointHistorySubagentSpend, CheckpointPostCompactionEstimate, CheckpointPromptCacheClock,
    CheckpointReportedContextWindow, CheckpointSessionElapsed, CheckpointSessionLinesChanged,
    CheckpointSessionUsage, CheckpointToolRepeat, Provenance, Sample, Step, replay_prices_path,
    resolve_provider_home, validate_relative_provider_path,
};
use crate::agents::spending;
use crate::agents::state::{AgentState, AgentStatus};
use crate::agents::{
    AgentHookClass, AgentLifecycleObservation, ContextObservation, HookOutput,
    LocalContextRefreshCtx, LocalSessionObservation, PROVIDER_PERMISSION_ASK_EVENT,
    PROVIDER_REST_EVENT, RefreshTrigger,
};
use crate::config::ContextMeterScale;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::store::event::EventEnvelope;
use crate::store::event_log;
use crate::store::runtime::RuntimeProjection;
use crate::store::snapshot::{AgentCard, RollupCursor, SidebarRow, SidebarSnapshot};

const SYNTHETIC_SESSION_NAME: &str = "support-report-sample";
const SYNTHETIC_PANE_RAW_ID: &str = "%1";

/// Adapters whose `spending_sources` ignores `login_env` and reads ambient host directories.
/// Replay refuses history walks for these adapters instead of reading the host machine's home.
const AMBIENT_SPEND_SOURCE_ADAPTERS: &[&str] = &["copilot", "kimi"];

/// Projected card values observed at one checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct CheckpointProjected {
    pub(super) status: Option<AgentStatus>,
    pub(super) context_fill_pct: Option<u8>,
    pub(super) card_present: bool,
    pub(super) agent_row_count: usize,
    pub(super) row_id: Option<String>,
    pub(super) pane_id: Option<String>,
    pub(super) first_prompt: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) activity_description: Option<String>,
    pub(super) turn_error_label: Option<String>,
    pub(super) phase: Option<TurnPhase>,
    pub(super) tool_calls: Option<BTreeMap<String, u32>>,
    pub(super) tool_repeat: Option<CheckpointToolRepeat>,
    pub(super) compacting: Option<bool>,
    pub(super) compaction_count: Option<u32>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) thinking_enabled: Option<bool>,
    pub(super) fast: Option<bool>,
    pub(super) last_activity_offset_ms: Option<i64>,
    pub(super) registered_at_offset_ms: Option<i64>,
    pub(super) reported_context_window: Option<CheckpointReportedContextWindow>,
    pub(super) compaction_scale: Option<CheckpointCompactionScale>,
    pub(super) post_compaction_estimate: Option<CheckpointPostCompactionEstimate>,
    pub(super) latest_fresh_input_tokens: Option<u64>,
    pub(super) latest_output_tokens: Option<u64>,
    pub(super) latest_cache_read_tokens: Option<u64>,
    pub(super) latest_cache_write_tokens: Option<u64>,
    pub(super) session_usage: Option<CheckpointSessionUsage>,
    pub(super) session_cache_hit_pct: Option<u8>,
    pub(super) session_elapsed: Option<CheckpointSessionElapsed>,
    pub(super) session_lines_changed: Option<CheckpointSessionLinesChanged>,
    pub(super) cost_usd_micros: Option<u64>,
    pub(super) default_context_window: Option<u64>,
    pub(super) prompt_cache_clock: Option<CheckpointPromptCacheClock>,
    pub(super) account_id: Option<String>,
    pub(super) account_plan: Option<CheckpointAccountPlan>,
    pub(super) account_metered: Option<bool>,
    pub(super) account_login: Option<CheckpointAccountLogin>,
    pub(super) account_windows: Option<Vec<CheckpointAccountWindow>>,
    pub(super) account_extra_credits: Option<CheckpointAccountExtraCredits>,
    pub(super) account_capacity: Option<CheckpointAccountCapacity>,
    pub(super) account_entitlement: Option<CheckpointAccountEntitlement>,
    pub(super) account_key_ordinal: Option<u32>,
    pub(super) history_effort: Option<CheckpointHistoryEffort>,
    pub(super) history_transcript_path: Option<String>,
    pub(super) history_messages: Option<Vec<CheckpointHistoryMessage>>,
    pub(super) history_outside_rimz: Option<bool>,
    pub(super) history_stats: Option<CheckpointHistorySpend>,
    pub(super) history_workspace_stats: Option<CheckpointHistorySpend>,
    pub(super) history_models: Option<BTreeMap<String, CheckpointHistoryModel>>,
    pub(super) history_providers: Option<BTreeMap<String, CheckpointHistoryProvider>>,
    pub(super) history_fast_pricing: Option<CheckpointHistoryFastPricing>,
    pub(super) history_spend_dedup: Option<CheckpointHistorySpendDedup>,
    pub(super) history_subagent_spend: Option<CheckpointHistorySubagentSpend>,
}

/// History fields projected through the production spending and transcript library seams.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ProjectedHistory {
    effort: Option<CheckpointHistoryEffort>,
    transcript_path: Option<String>,
    messages: Option<Vec<CheckpointHistoryMessage>>,
    outside_rimz: Option<bool>,
    stats: Option<CheckpointHistorySpend>,
    workspace_stats: Option<CheckpointHistorySpend>,
    models: Option<BTreeMap<String, CheckpointHistoryModel>>,
    providers: Option<BTreeMap<String, CheckpointHistoryProvider>>,
    fast_pricing: Option<CheckpointHistoryFastPricing>,
    spend_dedup: Option<CheckpointHistorySpendDedup>,
    subagent_spend: Option<CheckpointHistorySubagentSpend>,
}

/// A sample checkpoint whose asserted fields did not match the projected card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct UnmetCheckpoint {
    pub(super) checkpoint: usize,
    pub(super) expected: Checkpoint,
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

/// Seed a fresh temporary SQLite price cache from LiteLLM-shaped JSON and verify it opens as a
/// live table rather than falling back to the build-embedded snapshot.
fn seed_replay_pricing_cache_from_json(
    cache_path: &Path,
    raw: &str,
    label: &str,
) -> Result<(), String> {
    let parsed: serde_json::Value =
        serde_json::from_str(raw).map_err(|err| format!("parsing {label}: {err}"))?;
    if !parsed.as_object().is_some_and(|map| !map.is_empty()) {
        return Err(format!("{label} must be a non-empty JSON object"));
    }
    pricing::testkit::seed_cache_at(cache_path, raw);
    let (_, fingerprint) = pricing::cached_book_with_fingerprint(cache_path);
    if fingerprint.is_none() {
        return Err(format!(
            "seeded replay price cache `{}` fell back to embedded snapshot",
            cache_path.display()
        ));
    }
    Ok(())
}

/// Seed a fresh temporary SQLite price cache from the pinned replay price book and verify it
/// opens as a live table rather than falling back to the build-embedded snapshot.
pub(super) fn seed_replay_pricing_cache(cache_path: &Path) -> Result<(), String> {
    let prices_path = replay_prices_path();
    let raw = fs::read_to_string(&prices_path).map_err(|err| {
        format!(
            "reading replay price book `{}`: {err}",
            prices_path.display()
        )
    })?;
    seed_replay_pricing_cache_from_json(
        cache_path,
        &raw,
        &format!("replay price book `{}`", prices_path.display()),
    )
}

/// Replay one sample from a fresh provider home and temporary event log, evaluating every
/// checkpoint against the projected card at sample time.
pub(super) fn replay_sample(sample: &Sample) -> Result<ReplayedSample, String> {
    replay_sample_with_prices_json(sample, None)
}

/// Replay one sample using an explicit LiteLLM JSON price book when `prices_json` is `Some`, or
/// the checked-in pinned replay book otherwise.
pub(super) fn replay_sample_with_prices_json(
    sample: &Sample,
    prices_json: Option<&str>,
) -> Result<ReplayedSample, String> {
    let _managed_pricing = pricing::managed_pricing_isolation::ignore_host();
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
    let runtime_paths = RuntimePaths::under(workspace_id.clone(), state_root.path())
        .map_err(|err| format!("building runtime paths: {err}"))?;
    runtime_paths
        .ensure_dirs()
        .map_err(|err| format!("creating runtime dirs: {err}"))?;
    let pricing_cache_path = runtime_paths.shared_pricing_table_path();
    match prices_json {
        Some(raw) => seed_replay_pricing_cache_from_json(
            &pricing_cache_path,
            raw,
            "inline replay price book",
        )?,
        None => seed_replay_pricing_cache(&pricing_cache_path)?,
    }

    let login_env = provider_login_env(agent, provider_home.path());
    let kind_id = agent.spec().kind_id();

    let mut cursor = RollupCursor::new();
    let mut context_records: BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord> =
        BTreeMap::new();
    let mut probe_captures = super::account_tests::ReplayProbeCapture::default();
    let mut seen_account_keys: Vec<String> = Vec::new();
    let mut saw_rimz_ingress = false;
    let mut last_step_time: Option<Timestamp> = None;
    let mut checkpoint_index = 0usize;
    let mut unmet = Vec::new();

    for step in &sample.steps {
        match step {
            Step::Input(input) => {
                let step_time = sample.step_timestamp(input.offset_ms);
                last_step_time = Some(step_time);
                match &input.channel {
                    ChannelInput::Transcript { path, rows }
                    | ChannelInput::SessionFile { path, rows } => {
                        append_jsonl_rows(provider_home.path(), path, rows, step_time)?;
                    }
                    ChannelInput::File { path, content } => {
                        write_staged_file(provider_home.path(), path, content, step_time)?;
                    }
                    ChannelInput::ProbeResponse { response } => {
                        probe_captures.record(response);
                    }
                    ChannelInput::Hook { event, payload } => {
                        saw_rimz_ingress = true;
                        let resolved = resolve_provider_home(payload, provider_home.path());
                        let wall_before = Timestamp::now();
                        let mut decoded = agent
                            .decode_hook(event, &resolved, &login_env)
                            .map_err(|err| format!("decoding hook `{event}`: {err}"))?;
                        let wall_after = Timestamp::now();
                        if !admit_decoded_hook(agent.spec().capabilities.native_ask_ui, &decoded) {
                            continue;
                        }
                        if decoded.reports_provider_rest() {
                            apply_provider_rest(
                                agent,
                                &workspace_id,
                                &paths,
                                &mut cursor,
                                &context_records,
                                &pricing_cache_path,
                                &decoded,
                                step_time,
                            )?;
                            continue;
                        }
                        // The rest of this arm follows hook lifecycle handling step for step
                        // (`handle_lifecycle_frame` and `manage_agent_context` under
                        // `hook_drain/lifecycle/`). Replay appends envelopes without the store's
                        // hook receipt, so the receipt-gated paths are not mirrored: cache-ping
                        // edges, the side-conversation host touch, and stale or superseded reports.
                        let event_name = decoded.event_name().to_owned();
                        let ends_session = decoded.ends_session();
                        let records_progress = decoded.records_progress();
                        let hook_turn_error = decoded.turn_error().cloned();
                        let (
                            observed_agent_id,
                            parent_agent_id,
                            root_tool_used,
                            tool_call,
                            is_state_snapshot,
                            subagent_stopped_parent,
                        ) = match decoded.lifecycle() {
                            Some(obs) => {
                                let parent = obs.parent_agent_id.clone();
                                let root_tool = parent.is_none()
                                    && matches!(obs.signal, LifecycleSignal::ToolUsed { .. });
                                let tool_call = agent.tool_call_signature(
                                    &event_name,
                                    &resolved,
                                    Some(&obs.signal),
                                );
                                let subagent_stopped_parent = match obs.signal {
                                    LifecycleSignal::SubagentStopped { .. } => parent.clone(),
                                    _ => None,
                                };
                                (
                                    obs.agent_id.clone(),
                                    parent,
                                    root_tool,
                                    tool_call,
                                    obs.is_state_snapshot(),
                                    subagent_stopped_parent,
                                )
                            }
                            None => (
                                None,
                                None,
                                false,
                                agent.tool_call_signature(&event_name, &resolved, None),
                                false,
                                None,
                            ),
                        };
                        let decoded_context_agent_id = decoded.context_agent_id().cloned();
                        let context_agent_id = observed_agent_id
                            .or_else(|| decoded_context_agent_id.clone())
                            .or_else(|| decoded.event_agent_id().cloned());
                        if is_state_snapshot {
                            if let Some(mut obs) = decoded.take_observed_context() {
                                normalize_context_observation(&mut obs, step_time);
                                record_context_observation(
                                    agent,
                                    &obs,
                                    step_time,
                                    &mut context_records,
                                );
                            }
                            if let Some(obs) = decoded.take_lifecycle() {
                                append_lifecycle_observation(
                                    agent,
                                    &workspace_id,
                                    &paths,
                                    &mut cursor,
                                    &context_records,
                                    &pricing_cache_path,
                                    &event_name,
                                    obs,
                                    step_time,
                                )?;
                            }
                            continue;
                        }
                        if let Some(agent_id) = context_agent_id.as_ref() {
                            if ends_session {
                                context_records.remove(&(kind_id.clone(), agent_id.clone()));
                            }
                            let tool_run =
                                tool_call.as_ref().map_or(ToolRun::Reset, |(tool, digest)| {
                                    ToolRun::Call { tool, digest }
                                });
                            if records_progress || parent_agent_id.is_some() {
                                agent_activity::touch(
                                    &runtime_paths,
                                    agent.spec().kind,
                                    agent_id.as_str(),
                                    tool_run,
                                    root_tool_used,
                                    step_time,
                                )
                                .map_err(|err| format!("updating agent activity: {err}"))?;
                            } else if root_tool_used {
                                agent_activity::touch_tool_clock(
                                    &runtime_paths,
                                    agent.spec().kind,
                                    agent_id.as_str(),
                                    step_time,
                                )
                                .map_err(|err| format!("updating agent tool clock: {err}"))?;
                            }
                            if let Some(parent_id) = subagent_stopped_parent.as_ref() {
                                agent_activity::touch(
                                    &runtime_paths,
                                    agent.spec().kind,
                                    parent_id.as_str(),
                                    ToolRun::Reset,
                                    false,
                                    step_time,
                                )
                                .map_err(|err| format!("updating parent agent activity: {err}"))?;
                            }
                        }
                        if parent_agent_id.is_none() {
                            if let Some(mut marker) = hook_turn_error
                                && let Some(agent_id) = decoded_context_agent_id.as_ref()
                            {
                                normalize_hook_turn_error(
                                    &mut marker,
                                    wall_before,
                                    wall_after,
                                    step_time,
                                );
                                record_hook_turn_error(
                                    agent,
                                    agent_id,
                                    marker,
                                    step_time,
                                    &mut context_records,
                                );
                            }
                            if let Some(mut obs) = decoded.take_observed_context() {
                                normalize_context_observation(&mut obs, step_time);
                                record_context_observation(
                                    agent,
                                    &obs,
                                    step_time,
                                    &mut context_records,
                                );
                            }
                        }
                        if let Some(obs) = decoded.take_lifecycle() {
                            append_lifecycle_observation(
                                agent,
                                &workspace_id,
                                &paths,
                                &mut cursor,
                                &context_records,
                                &pricing_cache_path,
                                &event_name,
                                obs,
                                step_time,
                            )?;
                        }
                    }
                    ChannelInput::Statusline { payload } => {
                        saw_rimz_ingress = true;
                        let resolved = resolve_provider_home(payload, provider_home.path());
                        let _clock = crate::utils::time::pin_clock(step_time);
                        if let Some(mut obs) = agent.observe_context(agent.spec().kind, &resolved) {
                            agent.attach_context_cost(
                                &resolved,
                                &|| pricing::cached_book(&pricing_cache_path),
                                &mut obs.context,
                            );
                            normalize_context_observation(&mut obs, step_time);
                            for event in record_context_observation(
                                agent,
                                &obs,
                                step_time,
                                &mut context_records,
                            ) {
                                match event {
                                    PROVIDER_PERMISSION_ASK_EVENT => {
                                        let mut decoded = agent
                                            .decode_hook(
                                                PROVIDER_PERMISSION_ASK_EVENT,
                                                &resolved,
                                                &login_env,
                                            )
                                            .map_err(|err| {
                                                format!(
                                                    "decoding hook `{PROVIDER_PERMISSION_ASK_EVENT}`: {err}"
                                                )
                                            })?;
                                        if admit_decoded_hook(
                                            agent.spec().capabilities.native_ask_ui,
                                            &decoded,
                                        ) && let Some(obs) = decoded.take_lifecycle()
                                        {
                                            let admitted = !matches!(
                                                obs.signal,
                                                LifecycleSignal::AwaitingInput { .. }
                                            ) || {
                                                let (_, rollup, _) =
                                                    cursor.fold(&paths).map_err(|err| {
                                                        format!("folding event log: {err}")
                                                    })?;
                                                obs.agent_id
                                                    .as_ref()
                                                    .and_then(|id| {
                                                        rollup.find(agent.spec().kind, id)
                                                    })
                                                    .is_some_and(|row| {
                                                        row.admits_provider_permission_ask(
                                                            step_time,
                                                        )
                                                    })
                                            };
                                            if admitted {
                                                append_lifecycle_observation(
                                                    agent,
                                                    &workspace_id,
                                                    &paths,
                                                    &mut cursor,
                                                    &context_records,
                                                    &pricing_cache_path,
                                                    PROVIDER_PERMISSION_ASK_EVENT,
                                                    obs,
                                                    step_time,
                                                )?;
                                            }
                                        }
                                    }
                                    PROVIDER_REST_EVENT => {
                                        let decoded = agent
                                            .decode_hook(PROVIDER_REST_EVENT, &resolved, &login_env)
                                            .map_err(|err| {
                                                format!(
                                                    "decoding hook `{PROVIDER_REST_EVENT}`: {err}"
                                                )
                                            })?;
                                        if decoded.reports_provider_rest() {
                                            apply_provider_rest(
                                                agent,
                                                &workspace_id,
                                                &paths,
                                                &mut cursor,
                                                &context_records,
                                                &pricing_cache_path,
                                                &decoded,
                                                step_time,
                                            )?;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            Step::Checkpoint(checkpoint) => {
                let checkpoint_time = checkpoint
                    .offset_ms
                    .map(|offset_ms| sample.step_timestamp(offset_ms))
                    .unwrap_or_else(|| last_step_time.unwrap_or(sample.clock_epoch));
                last_step_time = Some(checkpoint_time);
                let (_, rollup, _) = cursor
                    .fold(&paths)
                    .map_err(|err| format!("folding event log: {err}"))?;
                let panes = vec![synthetic_live_pane(agent, &sample.workspace)];
                let mut snapshot = runtime_snapshot(&workspace_id, rollup.iter(), checkpoint_time);

                let local_observations = discover_local_sessions_by_mode(
                    agent,
                    &snapshot,
                    &panes,
                    &kind_id,
                    &sample.workspace,
                    &login_env,
                    checkpoint_time,
                );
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
                let activities: Vec<_> = snapshot
                    .agents
                    .iter()
                    .filter_map(|state| {
                        agent_activity::read_direct(
                            &runtime_paths,
                            state.kind.as_str(),
                            state.agent_id.as_str(),
                        )
                    })
                    .collect();
                snapshot = snapshot
                    .with_agent_context(context_records.values().cloned().collect())
                    .with_agent_activity(&activities)
                    .with_live_panes(panes, None);

                if checkpoint.has_cache_clock_assertion() {
                    super::account_tests::project_cache_clocks_for_replay(
                        &mut snapshot,
                        &runtime_paths,
                    );
                }

                let projected_account = if checkpoint.has_account_assertion() {
                    Some(super::account_tests::fold_account_for_replay(
                        agent,
                        &snapshot,
                        &runtime_paths,
                        &login_env,
                        &probe_captures,
                        sample.clock_epoch,
                        checkpoint_time,
                        &mut seen_account_keys,
                    )?)
                } else {
                    None
                };

                let projected_history = if checkpoint.has_history_assertion() {
                    Some(project_history_for_replay(
                        agent,
                        sample,
                        provider_home.path(),
                        state_root.path(),
                        &runtime_paths,
                        &login_env,
                        &pricing_cache_path,
                        &snapshot,
                        &synthetic_pane_id(),
                        rollup.iter().next().is_none(),
                        saw_rimz_ingress,
                        checkpoint,
                        checkpoint_index,
                        checkpoint_time,
                    )?)
                } else {
                    None
                };

                let projected = project_checkpoint(
                    &snapshot,
                    &synthetic_pane_id(),
                    sample.clock_epoch,
                    projected_account,
                    projected_history,
                );
                if !checkpoint_met(checkpoint, &projected) {
                    unmet.push(UnmetCheckpoint {
                        checkpoint: checkpoint_index,
                        expected: checkpoint.as_ref().clone(),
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

fn project_checkpoint(
    snapshot: &SidebarSnapshot,
    pane_id: &PaneId,
    clock_epoch: Timestamp,
    account: Option<super::account_tests::ProjectedAccount>,
    history: Option<ProjectedHistory>,
) -> CheckpointProjected {
    let agent_row_count = snapshot.rows().filter(|row| row.is_agent()).count();
    let row = snapshot.rows().find(|row| {
        row.is_agent()
            && row
                .pane
                .as_ref()
                .is_some_and(|pane| pane.pane_id == *pane_id)
    });
    let card = row.and_then(SidebarRow::as_agent);
    let compaction_meter = row.map(|row| row.context_meter(ContextMeterScale::Compaction));
    let window_meter = row.map(|row| row.context_meter(ContextMeterScale::Window));
    let call_split = card.and_then(AgentCard::call_split);
    let tokens = card.and_then(|card| card.context.as_ref()?.tokens.as_ref());
    let cost = card.and_then(|card| card.context.as_ref()?.cost.as_ref());
    let agent_state = row.and_then(|row| {
        snapshot
            .agents
            .iter()
            .find(|state| state.kind.as_str() == row.name && state.agent_id.as_str() == row.id)
    });
    let agent_reported_window = tokens
        .and_then(|tokens| tokens.context_window_size)
        .is_some()
        || agent_state.is_some_and(|state| state.usage.context_window.is_some());
    CheckpointProjected {
        status: card.map(|card| card.status),
        context_fill_pct: card.and_then(AgentCard::context_gauge_percent),
        card_present: card.is_some(),
        agent_row_count,
        row_id: row.map(|row| row.id.clone()),
        pane_id: row
            .and_then(|row| row.pane.as_ref())
            .map(|pane| pane.pane_id.to_string()),
        first_prompt: card.and_then(|card| card.first_prompt.clone()),
        prompt: card.and_then(|card| card.prompt.clone()),
        activity_description: card.and_then(|card| card.activity_description().map(str::to_owned)),
        turn_error_label: card.and_then(|card| card.turn_error_label.clone()),
        phase: card.map(|card| card.phase),
        tool_calls: card.map(|card| card.tool_calls.clone()),
        tool_repeat: card
            .and_then(|card| card.tool_repeat.as_ref())
            .map(|repeat| CheckpointToolRepeat {
                tool: repeat.tool.clone(),
                count: repeat.count,
            }),
        compacting: card.map(|card| card.compacting),
        compaction_count: card.map(|card| card.compaction_count),
        model: card.and_then(|card| {
            card.context
                .as_ref()
                .and_then(|context| context.model_id.as_deref())
                .filter(|value| !value.is_empty())
                .or(card.model.as_deref())
                .map(str::to_owned)
        }),
        effort: card.and_then(|card| {
            card.context
                .as_ref()
                .and_then(|context| context.effort.as_deref())
                .filter(|value| !value.is_empty())
                .or(card.effort.as_deref())
                .map(str::to_owned)
        }),
        thinking_enabled: card
            .and_then(|card| card.context.as_ref().and_then(|ctx| ctx.thinking_enabled)),
        fast: card.map(|card| card.fast),
        last_activity_offset_ms: row
            .map(|row| row.last_activity.as_millisecond() - clock_epoch.as_millisecond()),
        registered_at_offset_ms: card
            .and_then(|card| card.registered_at)
            .map(|ts| ts.as_millisecond() - clock_epoch.as_millisecond()),
        reported_context_window: tokens
            .and_then(|tokens| tokens.context_window_size)
            .zip(compaction_meter.as_ref().and_then(|meter| meter.capacity))
            .map(|(size, capacity)| CheckpointReportedContextWindow { size, capacity }),
        compaction_scale: compaction_meter
            .as_ref()
            .zip(window_meter.as_ref())
            .and_then(|(compaction, window)| {
                Some(CheckpointCompactionScale {
                    compact_at: compaction.compact_at?,
                    percent: compaction.percent?,
                    precise_percent_bps: compaction.precise_percent.and_then(percent_to_bps),
                    window_percent: window.percent?,
                    window_precise_percent_bps: window.precise_percent.and_then(percent_to_bps),
                })
            }),
        post_compaction_estimate: card.and_then(|card| {
            let total_tokens = card.usage.total_tokens?;
            let estimated_percent_bps = compaction_meter
                .as_ref()
                .and_then(|meter| meter.estimated_percent)
                .and_then(percent_to_bps)?;
            Some(CheckpointPostCompactionEstimate {
                compacted_unmeasured: card.compacted_unmeasured,
                total_tokens,
                estimated_percent_bps,
            })
        }),
        latest_fresh_input_tokens: call_split.map(|split| split.fresh_input),
        latest_output_tokens: call_split.map(|split| split.output),
        latest_cache_read_tokens: call_split.map(|split| split.cache_read),
        latest_cache_write_tokens: call_split.map(|split| split.cache_write),
        session_usage: tokens
            .and_then(|tokens| tokens.session_usage.as_ref())
            .map(CheckpointSessionUsage::from),
        session_cache_hit_pct: tokens
            .and_then(|tokens| tokens.session_usage.as_ref())
            .and_then(|usage| usage.cache_hit_percent()),
        session_elapsed: cost.and_then(|cost| {
            Some(CheckpointSessionElapsed {
                total_duration_ms: cost.total_duration_ms?,
                total_api_duration_ms: cost.total_api_duration_ms?,
            })
        }),
        session_lines_changed: cost.and_then(|cost| {
            Some(CheckpointSessionLinesChanged {
                total_lines_added: cost.total_lines_added?,
                total_lines_removed: cost.total_lines_removed?,
            })
        }),
        cost_usd_micros: card.and_then(AgentCard::cost_usd).and_then(usd_to_micros),
        default_context_window: (!agent_reported_window)
            .then(|| card.and_then(|card| card.usage.context_window))
            .flatten(),
        prompt_cache_clock: card
            .and_then(|card| card.cache)
            .filter(|clock| !clock.assumed)
            .map(|clock| CheckpointPromptCacheClock {
                ceiling_secs: clock.ceiling_secs,
                last_request_offset_ms: clock
                    .last_request_at
                    .map(|ts| ts.as_millisecond() - clock_epoch.as_millisecond()),
            }),
        account_id: account.as_ref().and_then(|acct| acct.account_id.clone()),
        account_plan: account.as_ref().and_then(|acct| acct.account_plan.clone()),
        account_metered: account.as_ref().and_then(|acct| acct.account_metered),
        account_login: account.as_ref().and_then(|acct| acct.account_login),
        account_windows: account
            .as_ref()
            .and_then(|acct| acct.account_windows.clone()),
        account_extra_credits: account.as_ref().and_then(|acct| acct.account_extra_credits),
        account_capacity: account
            .as_ref()
            .and_then(|acct| acct.account_capacity.clone()),
        account_entitlement: account.as_ref().and_then(|acct| acct.account_entitlement),
        account_key_ordinal: account.as_ref().and_then(|acct| acct.account_key_ordinal),
        history_effort: history.as_ref().and_then(|hist| hist.effort),
        history_transcript_path: history
            .as_ref()
            .and_then(|hist| hist.transcript_path.clone()),
        history_messages: history.as_ref().and_then(|hist| hist.messages.clone()),
        history_outside_rimz: history.as_ref().and_then(|hist| hist.outside_rimz),
        history_stats: history.as_ref().and_then(|hist| hist.stats.clone()),
        history_workspace_stats: history
            .as_ref()
            .and_then(|hist| hist.workspace_stats.clone()),
        history_models: history.as_ref().and_then(|hist| hist.models.clone()),
        history_providers: history.as_ref().and_then(|hist| hist.providers.clone()),
        history_fast_pricing: history.as_ref().and_then(|hist| hist.fast_pricing),
        history_spend_dedup: history.as_ref().and_then(|hist| hist.spend_dedup),
        history_subagent_spend: history.as_ref().and_then(|hist| hist.subagent_spend),
    }
}

pub(super) fn usd_to_micros(usd: f64) -> Option<u64> {
    (usd.is_finite() && usd >= 0.0).then(|| (usd * 1_000_000.0).round() as u64)
}

fn percent_to_bps(percent: f64) -> Option<u16> {
    (percent.is_finite() && (0.0..=100.0).contains(&percent))
        .then(|| (percent * 100.0).round().clamp(0.0, 10_000.0) as u16)
}

#[allow(clippy::too_many_arguments)]
fn append_lifecycle_observation(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    context_records: &BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
    pricing_cache_path: &Path,
    event_name: &str,
    mut obs: AgentLifecycleObservation,
    step_time: Timestamp,
) -> Result<(), String> {
    obs.pane_id.get_or_insert_with(synthetic_pane_id);
    let (_, rollup, _) = cursor
        .fold(paths)
        .map_err(|err| format!("folding event log: {err}"))?;
    let kind_id = agent.spec().kind_id();
    agent.attach_model_context_window(
        &mut obs,
        || Some(runtime_snapshot(workspace_id, rollup.iter(), step_time).agents),
        || pricing::cached_book(pricing_cache_path),
    );
    let row = obs
        .agent_id
        .as_ref()
        .and_then(|agent_id| rollup.find(agent.spec().kind, agent_id));
    let (transition, append_primary) =
        crate::store::writer::primary_lifecycle_decision(&rollup, &kind_id, &obs);
    if !append_primary {
        return Ok(());
    }
    if let Some(retired) = crate::store::writer::retired_context_tokens_for_compaction(
        &kind_id,
        row,
        &obs,
        transition,
        |agent_id| {
            context_records
                .get(&(kind_id.clone(), agent_id.clone()))
                .and_then(|record| record.context.tokens.as_ref())
                .and_then(|tokens| tokens.used_tokens())
        },
    ) {
        obs.retired_context_tokens = Some(retired);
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

/// The runtime projection of `store/snapshot/assemble.rs::finalize_snapshot`, evaluated at sample
/// time `now` instead of the wall clock.
fn runtime_snapshot<'a>(
    workspace_id: &WorkspaceId,
    agents: impl IntoIterator<Item = &'a AgentState>,
    now: Timestamp,
) -> SidebarSnapshot {
    let projection = RuntimeProjection::runtime_from_refs(agents, Vec::new());
    let RuntimeProjection {
        ended,
        expelled,
        agents,
        ..
    } = projection;
    let mut snapshot = SidebarSnapshot::build_with_agents(workspace_id.clone(), agents, now);
    snapshot.fenced_sessions = Arc::new(ended);
    Arc::make_mut(&mut snapshot.fenced_sessions).extend(expelled);
    snapshot.reap_stale_sessions();
    snapshot
}

#[allow(clippy::too_many_arguments)]
fn apply_provider_rest(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    context_records: &BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
    pricing_cache_path: &Path,
    decoded: &HookOutput,
    step_time: Timestamp,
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
        cursor,
        context_records,
        pricing_cache_path,
        decoded.event_name(),
        obs,
        step_time,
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
    step_time: Timestamp,
) -> Result<(), String> {
    let rel = validate_relative_provider_path(relative_path)?;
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
    set_staged_mtime(&file, &full, step_time)
}

fn write_staged_file(
    provider_home: &Path,
    relative_path: &str,
    content: &str,
    step_time: Timestamp,
) -> Result<(), String> {
    let rel = validate_relative_provider_path(relative_path)?;
    let full = provider_home.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("creating staged dir `{}`: {err}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&full)
        .map_err(|err| format!("opening staged file `{}`: {err}", full.display()))?;
    file.write_all(content.as_bytes())
        .map_err(|err| format!("writing staged file `{}`: {err}", full.display()))?;
    set_staged_mtime(&file, &full, step_time)
}

fn set_staged_mtime(file: &File, full: &Path, step_time: Timestamp) -> Result<(), String> {
    let modified = UNIX_EPOCH + Duration::from_millis(step_time.as_millisecond().max(0) as u64);
    file.set_modified(modified)
        .map_err(|err| format!("stamping mtime on staged file `{}`: {err}", full.display()))
}

#[allow(clippy::too_many_arguments)]
fn project_history_for_replay(
    agent: &'static AgentDefinition,
    sample: &Sample,
    provider_home: &Path,
    state_root: &Path,
    runtime_paths: &RuntimePaths,
    login_env: &BTreeMap<String, String>,
    pricing_cache_path: &Path,
    snapshot: &SidebarSnapshot,
    pane_id: &PaneId,
    rollup_empty: bool,
    saw_rimz_ingress: bool,
    checkpoint: &Checkpoint,
    checkpoint_index: usize,
    checkpoint_time: Timestamp,
) -> Result<ProjectedHistory, String> {
    let _clock = crate::utils::time::pin_clock(checkpoint_time);
    let prices = pricing::cached_book(pricing_cache_path);
    let row = snapshot.rows().find(|row| {
        row.is_agent()
            && row
                .pane
                .as_ref()
                .is_some_and(|pane| pane.pane_id == *pane_id)
    });
    let agent_state = row.and_then(|row| {
        snapshot
            .agents
            .iter()
            .find(|state| state.kind.as_str() == row.name && state.agent_id.as_str() == row.id)
    });

    let mut projected = ProjectedHistory::default();

    if checkpoint.history_transcript_path.is_some() {
        projected.transcript_path = agent_state
            .and_then(|state| agent.session_transcript(state.agent_id.as_str(), None, login_env))
            .filter(|path| path.is_file())
            .as_deref()
            .map(|path| relative_provider_path(provider_home, path))
            .transpose()?;
    }

    if checkpoint.history_messages.is_some()
        && let Some(state) = agent_state
        && let Some(transcript) = state
            .transcript_path
            .as_deref()
            .filter(|path| !path.is_empty())
    {
        let path = Path::new(transcript);
        let messages = agent
            .read_transcript_messages(path, Some(&state.agent_id))
            .map_err(|err| {
                format!(
                    "reading transcript messages from `{}`: {err}",
                    path.display()
                )
            })?;
        projected.messages = Some(
            messages
                .into_iter()
                .map(|message| CheckpointHistoryMessage {
                    role: message.role,
                    text: message.text,
                })
                .collect(),
        );
    }

    let breakdown =
        if checkpoint.history_effort.is_some() || checkpoint.history_subagent_spend.is_some() {
            agent_state.map(|state| {
                spending::slot_effort_breakdown_with_env(
                    &[spending::EffortSessionRef::from_state(state)],
                    login_env,
                    &prices,
                )
            })
        } else {
            None
        };

    if let Some(breakdown) = breakdown.as_ref()
        && breakdown.total.tokens.display_total() > 0
    {
        let cache_write_usd_micros = if breakdown.total.tokens.cache_write > 0
            && let Some(total_usd) = breakdown.total.cost_usd.filter(|&usd| usd > 0.0)
            && let Some(state) = agent_state
        {
            let _without_cw = pricing::managed_pricing_isolation::exclude_cache_write_cost();
            let without = spending::slot_effort_breakdown_with_env(
                &[spending::EffortSessionRef::from_state(state)],
                login_env,
                &prices,
            );
            let without_usd = without.total.cost_usd.unwrap_or(0.0);
            usd_to_micros((total_usd - without_usd).max(0.0)).unwrap_or(0)
        } else {
            0
        };
        projected.effort = Some(CheckpointHistoryEffort {
            input: breakdown.total.tokens.input,
            output: breakdown.total.tokens.output,
            cache_write: breakdown.total.tokens.cache_write,
            cache_read: breakdown.total.tokens.cache_read,
            display_total: breakdown.total.tokens.display_total(),
            cost_usd_micros: breakdown.total.cost_usd.and_then(usd_to_micros),
            cache_write_usd_micros,
        });
    }

    if !checkpoint.has_history_walk_assertion() {
        return Ok(projected);
    }

    if AMBIENT_SPEND_SOURCE_ADAPTERS.contains(&agent.spec().kind) {
        return Err(format!(
            "adapter `{}` spending_sources ignores login_env and reads ambient host paths; cannot run isolated history walk in replay",
            agent.spec().kind
        ));
    }

    let now_secs = u64::try_from(checkpoint_time.as_second().max(0)).unwrap_or(0);
    let year_start = spending::WindowStarts::new(now_secs, "UTC").year;
    let mut walker = spending::SpendingWalker::new();
    let files = walker.discover_login_spending_files(agent, login_env, now_secs);
    let origin_overrides = HashMap::new();
    let scope = spending::SpendScope::from_roots(Some(Path::new(&sample.workspace)), &[]);
    let spec = spending::HeadlineSpec {
        mode: spending::SpendWindowMode::Trailing24h,
        timezone: Some("UTC".to_owned()),
    };
    let walked = walker.walk_local(
        &state_root.join(format!("spending-{checkpoint_index}.json")),
        &spending::WalkRequest {
            history: &runtime_paths.spending_history,
            files: &files,
            prices: &prices,
            now_secs,
            origin_overrides: &origin_overrides,
            user_inputs: &[],
            scope: Some(&scope),
            spec: &spec,
        },
        &mut spending::SilentWalk,
    );

    let (stats_cache_write_usd_micros, workspace_cache_write_usd_micros) =
        if walked.spending.total.year.cache_write > 0 && walked.spending.total.year.usd > 0.0 {
            let _without_cw = pricing::managed_pricing_isolation::exclude_cache_write_cost();
            let mut without_walker = spending::SpendingWalker::new();
            let without = without_walker.walk_local(
                &state_root.join(format!("spending-{checkpoint_index}-no-cache-write.json")),
                &spending::WalkRequest {
                    history: &runtime_paths.spending_history,
                    files: &files,
                    prices: &prices,
                    now_secs,
                    origin_overrides: &origin_overrides,
                    user_inputs: &[],
                    scope: Some(&scope),
                    spec: &spec,
                },
                &mut spending::SilentWalk,
            );
            (
                usd_to_micros(
                    (walked.spending.total.year.usd - without.spending.total.year.usd).max(0.0),
                )
                .unwrap_or(0),
                usd_to_micros(
                    (walked.workspace.tally.year.usd - without.workspace.tally.year.usd).max(0.0),
                )
                .unwrap_or(0),
            )
        } else {
            (0, 0)
        };

    projected.outside_rimz =
        Some(rollup_empty && !saw_rimz_ingress && !snapshot.rows().any(SidebarRow::is_agent));
    projected.stats = Some(project_history_spend(
        &walked.spending.total.year,
        stats_cache_write_usd_micros,
    ));
    projected.workspace_stats = Some(project_history_spend(
        &walked.workspace.tally.year,
        workspace_cache_write_usd_micros,
    ));
    projected.models = Some(
        walked
            .models
            .iter()
            .filter(|(_, model)| model.tally.year.usd > 0.0 || model.tally.year.tokens > 0)
            .map(|(id, model)| {
                (
                    id.clone(),
                    CheckpointHistoryModel {
                        tokens: model.tally.year.display_tokens(),
                        usd_micros: usd_to_micros(model.tally.year.usd).unwrap_or(0),
                        tokens_per_sec: model.tally.year.tokens_per_sec(),
                        tool_calls: model.tally.year.tool_calls,
                        tools: model.tally.year.tools.clone(),
                    },
                )
            })
            .collect(),
    );
    projected.providers = Some(
        walked
            .spending
            .by_provider
            .iter()
            .filter(|(_, tally)| tally.year.usd > 0.0 || tally.year.tokens > 0)
            .map(|(kind, tally)| {
                (
                    kind.clone(),
                    CheckpointHistoryProvider {
                        sessions: tally.year.sessions,
                        tokens: tally.year.display_tokens(),
                        usd_micros: usd_to_micros(tally.year.usd).unwrap_or(0),
                        tokens_per_sec: tally.year.tokens_per_sec(),
                        tool_calls: tally.year.tool_calls,
                        tools: tally.year.tools.clone(),
                    },
                )
            })
            .collect(),
    );

    let need_counted = checkpoint.history_fast_pricing.is_some()
        || checkpoint.history_spend_dedup.is_some()
        || checkpoint.history_subagent_spend.is_some();
    let counted: Vec<(&Path, &spending::CachedEntry)> = if need_counted {
        walker
            .counted_entries_with_paths(&files)
            .into_iter()
            .filter(|(_, entry)| entry.ts_secs >= year_start)
            .collect()
    } else {
        Vec::new()
    };

    if checkpoint.history_fast_pricing.is_some() {
        let mut fast_entries = 0usize;
        let mut standard_entries = 0usize;
        let mut fast_usd = 0.0f64;
        let mut standard_usd = 0.0f64;
        for (_, entry) in &counted {
            if entry.fast {
                fast_entries += 1;
                fast_usd += entry.cost_usd;
            } else {
                standard_entries += 1;
                standard_usd += entry.cost_usd;
            }
        }
        let fast_as_standard_usd = if fast_entries > 0 {
            let _standard_speed = pricing::managed_pricing_isolation::force_standard_speed();
            let mut standard_walker = spending::SpendingWalker::new();
            let _ = standard_walker.walk_local(
                &state_root.join(format!("spending-{checkpoint_index}-standard.json")),
                &spending::WalkRequest {
                    history: &runtime_paths.spending_history,
                    files: &files,
                    prices: &prices,
                    now_secs,
                    origin_overrides: &origin_overrides,
                    user_inputs: &[],
                    scope: Some(&scope),
                    spec: &spec,
                },
                &mut spending::SilentWalk,
            );
            standard_walker
                .counted_entries_with_paths(&files)
                .into_iter()
                .filter(|(_, entry)| entry.ts_secs >= year_start && entry.fast)
                .map(|(_, entry)| entry.cost_usd)
                .sum()
        } else {
            0.0
        };
        projected.fast_pricing = Some(CheckpointHistoryFastPricing {
            fast_entries,
            standard_entries,
            fast_usd_micros: usd_to_micros(fast_usd).unwrap_or(0),
            fast_as_standard_usd_micros: usd_to_micros(fast_as_standard_usd).unwrap_or(0),
            standard_usd_micros: usd_to_micros(standard_usd).unwrap_or(0),
        });
    }

    if checkpoint.history_spend_dedup.is_some() {
        let mut raw_entries = 0usize;
        let mut raw_tokens = 0u64;
        for file in &files {
            let parsed = file.adapter.parse_spend(&file.path, None, &prices);
            for entry in parsed
                .entries
                .iter()
                .filter(|entry| entry.ts_secs >= year_start)
            {
                raw_entries += 1;
                raw_tokens = raw_tokens.saturating_add(entry_display_tokens(entry));
            }
        }
        let counted_tokens = counted.iter().fold(0u64, |acc, (_, entry)| {
            acc.saturating_add(entry_display_tokens(entry))
        });
        projected.spend_dedup = Some(CheckpointHistorySpendDedup {
            raw_entries,
            counted_entries: counted.len(),
            raw_tokens,
            counted_tokens,
        });
    }

    if checkpoint.history_subagent_spend.is_some() {
        let companion_paths: BTreeSet<PathBuf> = agent_state
            .map(|state| {
                let prior = state.transcript_path.as_deref().map(Path::new);
                let main_path = agent.session_transcript(state.agent_id.as_str(), prior, login_env);
                agent
                    .session_spend_transcripts(state.agent_id.as_str(), prior, login_env)
                    .into_iter()
                    .filter(|path| main_path.as_ref() != Some(path))
                    .collect()
            })
            .unwrap_or_default();
        let subagent_child_ids: BTreeSet<&str> = breakdown
            .as_ref()
            .map(|b| b.subagents.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let mut stats_entries = 0usize;
        let mut stats_tokens = 0u64;
        let mut stats_usd = 0.0f64;
        for (path, entry) in &counted {
            let is_subagent = spending::subagent_child_id(path).is_some()
                || companion_paths.contains(*path)
                || entry
                    .thread_id
                    .as_deref()
                    .is_some_and(|tid| subagent_child_ids.contains(tid));
            if is_subagent {
                stats_entries += 1;
                stats_tokens = stats_tokens.saturating_add(entry_display_tokens(entry));
                stats_usd += entry.cost_usd;
            }
        }
        let effort_subagents = breakdown.as_ref().map_or(0, |b| b.subagents.len());
        let effort_tokens = breakdown.as_ref().map_or(0, |b| {
            b.subagents
                .values()
                .map(|slot| slot.tokens.display_total())
                .sum()
        });
        projected.subagent_spend = Some(CheckpointHistorySubagentSpend {
            stats_entries,
            stats_tokens,
            stats_usd_micros: usd_to_micros(stats_usd).unwrap_or(0),
            effort_subagents,
            effort_tokens,
        });
    }

    Ok(projected)
}

fn project_history_spend(
    window: &spending::SpendWindow,
    cache_write_usd_micros: u64,
) -> CheckpointHistorySpend {
    CheckpointHistorySpend {
        sessions: window.sessions,
        input: window.input,
        output: window.output,
        cache_write: window.cache_write,
        cache_read: window.cache_read,
        cache_hit_pct: window.cache_hit_percent(),
        usd_micros: usd_to_micros(window.usd).unwrap_or(0),
        cache_write_usd_micros,
        tool_calls: window.tool_calls,
        tools: window.tools.clone(),
    }
}

fn entry_display_tokens(entry: &spending::CachedEntry) -> u64 {
    entry
        .input
        .saturating_add(entry.cache_write)
        .saturating_add(entry.output)
        .saturating_add(entry.cache_read)
}

fn relative_provider_path(provider_home: &Path, path: &Path) -> Result<String, String> {
    let rel = path
        .strip_prefix(provider_home)
        .map(Path::to_path_buf)
        .or_else(|_| {
            let canon_home = fs::canonicalize(provider_home).map_err(|_| ())?;
            let canon_path = fs::canonicalize(path).map_err(|_| ())?;
            canon_path
                .strip_prefix(&canon_home)
                .map(Path::to_path_buf)
                .map_err(|_| ())
        })
        .map_err(|()| {
            format!(
                "session_transcript returned path `{}` outside isolated provider home `{}`",
                path.display(),
                provider_home.display()
            )
        })?;
    let parts: Vec<&str> = rel
        .components()
        .map(|component| match component {
            std::path::Component::Normal(part) => part
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path component in `{}`", rel.display())),
            _ => Err(format!(
                "unexpected path component in relative transcript path `{}`",
                rel.display()
            )),
        })
        .collect::<Result<_, _>>()?;
    Ok(parts.join("/"))
}

/// Move a decoder-stamped hook turn-error marker from the wall clock onto the replay clock while
/// preserving `refill_at`'s offset from `at` and leaving payload-sourced timestamps untouched.
pub(super) fn normalize_hook_turn_error(
    marker: &mut AgentTurnError,
    wall_before: Timestamp,
    wall_after: Timestamp,
    step_time: Timestamp,
) {
    if marker.at >= wall_before && marker.at <= wall_after {
        shift_turn_error_clock(marker, step_time);
    }
}

fn shift_turn_error_clock(marker: &mut AgentTurnError, step_time: Timestamp) {
    let prior_at = marker.at;
    marker.at = step_time;
    if let Some(refill_at) = marker.refill_at {
        let offset = refill_at.duration_since(prior_at);
        marker.refill_at = step_time.checked_add(offset).ok();
    }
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
        shift_turn_error_clock(error, step_time);
    }
}

fn record_hook_turn_error(
    agent: &AgentDefinition,
    agent_id: &AgentSessionId,
    marker: AgentTurnError,
    step_time: Timestamp,
    context_records: &mut BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
) {
    let key = (agent.spec().kind_id(), agent_id.clone());
    let record = context_records.entry(key).or_insert_with(|| {
        AgentContextRecord::new(
            agent.spec().kind,
            agent_id.as_str(),
            AgentContext::new(agent.spec().kind, step_time),
        )
    });
    record.merge_turn_error(agent.spec().kind, marker, step_time);
}

fn record_context_observation(
    agent: &AgentDefinition,
    obs: &ContextObservation,
    step_time: Timestamp,
    context_records: &mut BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
) -> Vec<&'static str> {
    let key = (agent.spec().kind_id(), obs.agent_id.clone());
    let existed = context_records.contains_key(&key);
    let record = context_records.entry(key).or_insert_with(|| {
        AgentContextRecord::new(
            agent.spec().kind,
            obs.agent_id.as_str(),
            AgentContext::new(agent.spec().kind, step_time),
        )
    });
    let mut emitted = Vec::new();
    record.apply_observation(existed, agent.spec().kind, obs, None, |event| {
        emitted.push(event);
        true
    });
    emitted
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
            let workspaces = normalized_workspace_inputs(&[Path::new(workspace)]);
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
        && checkpoint
            .card_present
            .is_none_or(|expected| projected.card_present == expected)
        && checkpoint
            .agent_row_count
            .is_none_or(|expected| projected.agent_row_count == expected)
        && checkpoint
            .row_id
            .as_ref()
            .is_none_or(|expected| projected.row_id.as_ref() == Some(expected))
        && checkpoint
            .pane_id
            .as_ref()
            .is_none_or(|expected| projected.pane_id.as_ref() == Some(expected))
        && checkpoint
            .first_prompt
            .as_ref()
            .is_none_or(|expected| projected.first_prompt.as_ref() == Some(expected))
        && checkpoint
            .prompt
            .as_ref()
            .is_none_or(|expected| projected.prompt.as_ref() == Some(expected))
        && checkpoint
            .activity_description
            .as_ref()
            .is_none_or(|expected| projected.activity_description.as_ref() == Some(expected))
        && checkpoint
            .turn_error_label
            .as_ref()
            .is_none_or(|expected| projected.turn_error_label.as_ref() == Some(expected))
        && checkpoint
            .phase
            .is_none_or(|expected| projected.phase == Some(expected))
        && checkpoint
            .tool_calls
            .as_ref()
            .is_none_or(|expected| projected.tool_calls.as_ref() == Some(expected))
        && checkpoint
            .tool_repeat
            .as_ref()
            .is_none_or(|expected| projected.tool_repeat.as_ref() == Some(expected))
        && checkpoint
            .compacting
            .is_none_or(|expected| projected.compacting == Some(expected))
        && checkpoint
            .compaction_count
            .is_none_or(|expected| projected.compaction_count == Some(expected))
        && checkpoint
            .model
            .as_ref()
            .is_none_or(|expected| projected.model.as_ref() == Some(expected))
        && checkpoint
            .effort
            .as_ref()
            .is_none_or(|expected| projected.effort.as_ref() == Some(expected))
        && checkpoint
            .thinking_enabled
            .is_none_or(|expected| projected.thinking_enabled == Some(expected))
        && checkpoint
            .fast
            .is_none_or(|expected| projected.fast == Some(expected))
        && checkpoint
            .last_activity_offset_ms
            .is_none_or(|expected| projected.last_activity_offset_ms == Some(expected))
        && checkpoint
            .registered_at_offset_ms
            .is_none_or(|expected| projected.registered_at_offset_ms == Some(expected))
        && checkpoint
            .reported_context_window
            .is_none_or(|expected| projected.reported_context_window == Some(expected))
        && checkpoint
            .compaction_scale
            .is_none_or(|expected| projected.compaction_scale == Some(expected))
        && checkpoint
            .post_compaction_estimate
            .is_none_or(|expected| projected.post_compaction_estimate == Some(expected))
        && checkpoint
            .latest_fresh_input_tokens
            .is_none_or(|expected| projected.latest_fresh_input_tokens == Some(expected))
        && checkpoint
            .latest_output_tokens
            .is_none_or(|expected| projected.latest_output_tokens == Some(expected))
        && checkpoint
            .latest_cache_read_tokens
            .is_none_or(|expected| projected.latest_cache_read_tokens == Some(expected))
        && checkpoint
            .latest_cache_write_tokens
            .is_none_or(|expected| projected.latest_cache_write_tokens == Some(expected))
        && checkpoint
            .session_usage
            .is_none_or(|expected| projected.session_usage == Some(expected))
        && checkpoint
            .session_cache_hit_pct
            .is_none_or(|expected| projected.session_cache_hit_pct == Some(expected))
        && checkpoint
            .session_elapsed
            .is_none_or(|expected| projected.session_elapsed == Some(expected))
        && checkpoint
            .session_lines_changed
            .is_none_or(|expected| projected.session_lines_changed == Some(expected))
        && checkpoint
            .cost_usd_micros
            .is_none_or(|expected| projected.cost_usd_micros == Some(expected))
        && checkpoint
            .default_context_window
            .is_none_or(|expected| projected.default_context_window == Some(expected))
        && checkpoint
            .prompt_cache_clock
            .is_none_or(|expected| projected.prompt_cache_clock == Some(expected))
        && checkpoint
            .account_id
            .as_ref()
            .is_none_or(|expected| projected.account_id.as_ref() == Some(expected))
        && checkpoint
            .account_plan
            .as_ref()
            .is_none_or(|expected| projected.account_plan.as_ref() == Some(expected))
        && checkpoint
            .account_metered
            .is_none_or(|expected| projected.account_metered == Some(expected))
        && checkpoint
            .account_login
            .is_none_or(|expected| projected.account_login == Some(expected))
        && checkpoint
            .account_windows
            .as_ref()
            .is_none_or(|expected| projected.account_windows.as_ref() == Some(expected))
        && checkpoint
            .account_extra_credits
            .is_none_or(|expected| projected.account_extra_credits == Some(expected))
        && checkpoint
            .account_capacity
            .as_ref()
            .is_none_or(|expected| projected.account_capacity.as_ref() == Some(expected))
        && checkpoint
            .account_entitlement
            .is_none_or(|expected| projected.account_entitlement == Some(expected))
        && checkpoint
            .account_key_ordinal
            .is_none_or(|expected| projected.account_key_ordinal == Some(expected))
        && checkpoint
            .history_effort
            .is_none_or(|expected| projected.history_effort == Some(expected))
        && checkpoint
            .history_transcript_path
            .as_ref()
            .is_none_or(|expected| projected.history_transcript_path.as_ref() == Some(expected))
        && checkpoint
            .history_messages
            .as_ref()
            .is_none_or(|expected| projected.history_messages.as_ref() == Some(expected))
        && checkpoint
            .history_outside_rimz
            .is_none_or(|expected| projected.history_outside_rimz == Some(expected))
        && checkpoint
            .history_stats
            .as_ref()
            .is_none_or(|expected| projected.history_stats.as_ref() == Some(expected))
        && checkpoint
            .history_workspace_stats
            .as_ref()
            .is_none_or(|expected| projected.history_workspace_stats.as_ref() == Some(expected))
        && checkpoint
            .history_models
            .as_ref()
            .is_none_or(|expected| projected.history_models.as_ref() == Some(expected))
        && checkpoint
            .history_providers
            .as_ref()
            .is_none_or(|expected| projected.history_providers.as_ref() == Some(expected))
        && checkpoint
            .history_fast_pricing
            .is_none_or(|expected| projected.history_fast_pricing == Some(expected))
        && checkpoint
            .history_spend_dedup
            .is_none_or(|expected| projected.history_spend_dedup == Some(expected))
        && checkpoint
            .history_subagent_spend
            .is_none_or(|expected| projected.history_subagent_spend == Some(expected))
}
