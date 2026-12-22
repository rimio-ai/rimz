//! Kind-neutral replay collector for the versioned adapter sample corpus.
//!
//! Reachable code: `cli/` is binary-only, so report values the CLI builds must come from a
//! library projection; and `cargo xtask invariants` rejects `crate::sidebar` here despite
//! `#[cfg(test)]` (only `tests.rs`, `*_tests.rs`, and `tests/` paths are exempt).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::agent_activity::{self, ToolRun};
use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::context::reading::{ContextFill, ReadingShapeMarker};
use crate::agents::context::record::AgentContextRecord;
use crate::agents::context::{
    AgentAccount, AgentContext, AgentTurnError, SubagentContext, TurnSettleOutcome,
};
use crate::agents::definition::{AgentDefinition, LocalSessionDiscovery, PermissionMode};
use crate::agents::folder_trust::FolderTrust;
use crate::agents::hook_types::{HookRouting, ProviderRest};
use crate::agents::lifecycle::{AskKind, LifecycleSignal, TurnPhase};
use crate::agents::local_session_cache::normalized_workspace_inputs;
use crate::agents::login::{BirthLoginErr, ProviderLogin};
use crate::agents::open_ask::read_open_ask_at;
use crate::agents::pricing;
use crate::agents::registry::definition_by_kind;
use crate::agents::samples::{
    ChannelInput, Checkpoint, CheckpointAccountCapacity, CheckpointAccountEntitlement,
    CheckpointAccountExtraCredits, CheckpointAccountLogin, CheckpointAccountPlan,
    CheckpointAccountWindow, CheckpointAskAnswer, CheckpointAskDelivery, CheckpointAskOption,
    CheckpointAskOwner, CheckpointAskQuestion, CheckpointBackgroundShell,
    CheckpointCompactionScale, CheckpointDelegatedWait, CheckpointFolderTrust,
    CheckpointHistoryEffort, CheckpointHistoryFastPricing, CheckpointHistoryMessage,
    CheckpointHistoryModel, CheckpointHistoryProvider, CheckpointHistorySpend,
    CheckpointHistorySpendDedup, CheckpointHistorySubagentSpend, CheckpointHookTrust,
    CheckpointListedAsk, CheckpointOpenAsk, CheckpointOpenAskEvent, CheckpointPlanBody,
    CheckpointPostCompactionEstimate, CheckpointPromptCacheClock, CheckpointQueuedAsk,
    CheckpointRecordedAnswer, CheckpointReportedContextWindow, CheckpointSessionElapsed,
    CheckpointSessionLinesChanged, CheckpointSessionUsage, CheckpointShownScript,
    CheckpointSubAgent, CheckpointSubAgentHeading, CheckpointSubAgentTokens,
    CheckpointSubagentTurnDedup, CheckpointTool, CheckpointToolRepeat, FileRoot, Provenance,
    Sample, SqliteTable, Step, populate_sqlite_connection, replay_prices_path,
    resolve_sample_tokens, resolve_sample_tokens_str, restore_sample_tokens,
    validate_relative_provider_path,
};
use crate::agents::spending;
use crate::agents::state::{AgentState, AgentStatus, AskDelivery, settled_outcome};
use crate::agents::support_catalog::OBSERVATION_ELEMENTS;
use crate::agents::{
    AgentHookClass, AgentLifecycleObservation, BACKGROUND_SCRIPT_SHOWN_AFTER,
    BackgroundScriptReport, BackgroundShell, BackgroundShellReport, ContextObservation, HookOutput,
    LaunchParams, LocalContextRefreshCtx, LocalSessionObservation, NativeAnswerContext,
    PROVIDER_PERMISSION_ASK_EVENT, PROVIDER_REST_EVENT, RefreshTrigger, SessionOrigin,
    SpawnedSubagent, single_line_description, usable_description,
};
use crate::config::ContextMeterScale;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, AgentSessionId, AskId, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::proc::command::program_label;
use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
use crate::store::event_log;
use crate::store::runtime::RuntimeProjection;
use crate::store::snapshot::{
    AgentCard, CardDescription, RollupCursor, SidebarRow, SidebarSnapshot, SidebarSubAgent,
    SubAgentTokens,
};
use crate::store::subagent_context;
use crate::store::writer::{
    AgentLifecycleIntent, PlannedLifecycleEvent, PlannedLifecycleEvents, plan_lifecycle_events,
};
use crate::transcript::{self, TranscriptEntry, TranscriptKind};

const SYNTHETIC_SESSION_NAME: &str = "support-report-sample";
const SYNTHETIC_PANE_RAW_ID: &str = "%1";
const SYNTHETIC_LAUNCH_AGENT_ID: &str = "launch_support_report_sample";
const SYNTHETIC_LAUNCH_AGENT_NAME: &str = "sample-agent";

#[derive(Default)]
struct AgentAskProgress {
    open_ask: Option<(AskId, Option<String>)>,
    open_ask_event: CheckpointOpenAskEvent,
    retired_ask_ordinal: Option<u32>,
    is_parked: bool,
    left_parked: bool,
    active_background_shells: BTreeSet<String>,
    background_shell_removed_by_report: bool,
    turn_active: bool,
    current_turn_interrupted: bool,
    running_native_children: BTreeSet<AgentSessionId>,
    interrupted_native_children: BTreeSet<AgentSessionId>,
}

#[derive(Default)]
struct AskTracker {
    ordinals: HashMap<AskId, u32>,
    per_agent: BTreeMap<(AgentKind, AgentSessionId), AgentAskProgress>,
    input_touched_agents: BTreeSet<(AgentKind, AgentSessionId)>,
}

impl AskTracker {
    fn begin_lifecycle_input(&mut self) {
        self.input_touched_agents.clear();
    }

    fn ordinal_of(&mut self, id: &AskId) -> u32 {
        let next = self.ordinals.len() as u32 + 1;
        *self.ordinals.entry(id.clone()).or_insert(next)
    }

    fn existing_ordinal(&self, id: &AskId) -> Option<u32> {
        self.ordinals.get(id).copied()
    }

    fn sync_planned_event(
        &mut self,
        agent: &AgentDefinition,
        agent_state: Option<&AgentState>,
        key: &(AgentKind, AgentSessionId),
        event: &PlannedLifecycleEvent,
        hook_payload: Option<&serde_json::Value>,
        raw_was_subagent_stopped: bool,
    ) {
        let event_name = event.event_name.as_deref();
        let signal = &event.signal;
        let is_state_snapshot = event.is_state_snapshot;
        let background_shells = event.background_shells.as_ref();
        let current_open = agent_state.and_then(|state| {
            for queued in &state.queued_asks {
                self.ordinal_of(&queued.id);
            }
            state.open_ask.as_ref().map(|ask| {
                self.ordinal_of(&ask.id);
                (ask.id.clone(), ask.native_key.clone())
            })
        });
        let child_parent_key = agent_state.and_then(|state| {
            if state.is_provider_subagent()
                && let Some(parent_id) = state.parent_agent_id.clone()
            {
                let parent_kind = state
                    .parent_agent_kind
                    .clone()
                    .unwrap_or_else(|| state.kind.clone());
                Some((parent_kind, parent_id))
            } else {
                None
            }
        });
        let progress = self.per_agent.entry(key.clone()).or_default();
        if let Some(state) = agent_state
            && !is_state_snapshot
        {
            let curr_shells: BTreeSet<String> = state
                .background_shells
                .iter()
                .map(|shell| shell.id.clone())
                .collect();
            let was_parked = progress.is_parked;
            let now_parked =
                state.status == AgentStatus::Running && state.phase == TurnPhase::Parked;
            let parked_work_empty =
                progress.running_native_children.is_empty() && !state.runs_background_work();
            let task_notification_resume = matches!(signal, LifecycleSignal::TurnStarted { .. })
                && hook_payload.is_some_and(crate::agents::payload::is_task_notification_turn);
            let leaving_edge = task_notification_resume
                || !matches!(
                    signal,
                    LifecycleSignal::Registered
                        | LifecycleSignal::Ended
                        | LifecycleSignal::TurnStarted { .. }
                        | LifecycleSignal::TurnInterrupted { .. }
                        | LifecycleSignal::Compacting
                        | LifecycleSignal::CompactionEnded { .. }
                        | LifecycleSignal::AwaitingInput { .. }
                );
            progress.left_parked = was_parked && !now_parked && parked_work_empty && leaving_edge;
            progress.is_parked = now_parked;
            let removed_any = progress
                .active_background_shells
                .iter()
                .any(|id| !curr_shells.contains(id));
            let removed_by_report = removed_any
                && matches!(
                    background_shells,
                    Some(
                        BackgroundShellReport::Finished { .. }
                            | BackgroundShellReport::Snapshot { .. }
                    )
                );
            if removed_by_report {
                progress.background_shell_removed_by_report = true;
            } else if removed_any
                || !curr_shells.is_empty()
                || matches!(signal, LifecycleSignal::Registered | LifecycleSignal::Ended)
            {
                progress.background_shell_removed_by_report = false;
            }
            progress.active_background_shells = curr_shells;

            if !state.is_provider_subagent() {
                let was_active = progress.turn_active;
                progress.current_turn_interrupted = matches!(
                    signal,
                    LifecycleSignal::TurnInterrupted { .. }
                        if was_active && state.status == AgentStatus::Idle
                ) && (agent.spec().kind != "grok"
                    || is_grok_user_interrupt(agent, event_name, hook_payload));
                progress.turn_active =
                    matches!(state.status, AgentStatus::Running | AgentStatus::Waiting);
            }
        }
        if !is_state_snapshot {
            let (candidate_event, candidate_retired_ordinal) =
                match (&progress.open_ask, &current_open) {
                    (Some((prev_id, prev_key)), Some((curr_id, _))) if prev_id == curr_id => {
                        let event = if let (
                            Some(prev_key),
                            LifecycleSignal::ToolUsed {
                                native_key: Some(incoming_key),
                                ..
                            },
                        ) = (prev_key.as_deref(), signal)
                            && prev_key != incoming_key
                            && !is_placeholder_tool_key(agent, prev_key)
                            && !is_placeholder_tool_key(agent, incoming_key)
                            && is_tool_completion_event(event_name)
                        {
                            CheckpointOpenAskEvent::KeptUnrelatedTool
                        } else if prev_key.is_some()
                            && matches!(
                                signal,
                                LifecycleSignal::TurnEnded {
                                    errored: false,
                                    parked_on_background: true,
                                    ..
                                }
                            )
                        {
                            CheckpointOpenAskEvent::KeptParkedTurnEnd
                        } else {
                            CheckpointOpenAskEvent::KeptOther
                        };
                        (event, None)
                    }
                    (Some((prev_id, _)), None) => {
                        let event = if event_name == Some("SubagentAskAnswered") {
                            CheckpointOpenAskEvent::RetiredSubagentAskAnswered
                        } else if matches!(signal, LifecycleSignal::TurnEnded { errored: true, .. })
                        {
                            CheckpointOpenAskEvent::RetiredErrorTurnEnd
                        } else if matches!(signal, LifecycleSignal::Registered)
                            && is_resume_registered(agent, event.origin, event_name, hook_payload)
                        {
                            CheckpointOpenAskEvent::RetiredResume
                        } else {
                            CheckpointOpenAskEvent::RetiredOther
                        };
                        (event, self.ordinals.get(prev_id).copied())
                    }
                    _ => (CheckpointOpenAskEvent::None, None),
                };
            let already_touched = !self.input_touched_agents.insert(key.clone());
            if !already_touched
                || open_ask_event_rank(candidate_event)
                    > open_ask_event_rank(progress.open_ask_event)
            {
                progress.open_ask_event = candidate_event;
                progress.retired_ask_ordinal = candidate_retired_ordinal;
            }
        }
        progress.open_ask = current_open;

        if let (Some(state), Some(parent_key)) = (agent_state, child_parent_key) {
            let parent = self.per_agent.entry(parent_key).or_default();
            if state.status == AgentStatus::Running {
                parent
                    .running_native_children
                    .insert(state.agent_id.clone());
                parent.interrupted_native_children.remove(&state.agent_id);
            } else if !is_state_snapshot && state.status != AgentStatus::Waiting {
                let was_running = parent.running_native_children.remove(&state.agent_id);
                if was_running {
                    let is_interrupted_stop = event.reconciled_interrupted
                        || is_affirmative_child_turn_interrupted(
                            agent,
                            signal,
                            raw_was_subagent_stopped,
                            event_name,
                            hook_payload,
                        );
                    if is_interrupted_stop {
                        parent
                            .interrupted_native_children
                            .insert(state.agent_id.clone());
                    }
                }
            }
        }
    }

    fn open_ask_event(&self, agent_state: &AgentState) -> CheckpointOpenAskEvent {
        let key = (agent_state.kind.clone(), agent_state.agent_id.clone());
        self.per_agent
            .get(&key)
            .map_or(CheckpointOpenAskEvent::None, |progress| {
                progress.open_ask_event
            })
    }

    fn retired_ask_ordinal(&self, agent_state: &AgentState) -> Option<u32> {
        let key = (agent_state.kind.clone(), agent_state.agent_id.clone());
        self.per_agent
            .get(&key)
            .and_then(|progress| progress.retired_ask_ordinal)
    }

    fn left_parked(&self, agent_state: &AgentState) -> bool {
        let key = (agent_state.kind.clone(), agent_state.agent_id.clone());
        self.per_agent
            .get(&key)
            .is_some_and(|progress| progress.left_parked)
    }

    fn background_shell_removed_by_report(&self, agent_state: &AgentState) -> bool {
        let key = (agent_state.kind.clone(), agent_state.agent_id.clone());
        self.per_agent
            .get(&key)
            .is_some_and(|progress| progress.background_shell_removed_by_report)
    }

    fn interrupted_native_children(&self, agent_state: &AgentState) -> Vec<String> {
        let key = (agent_state.kind.clone(), agent_state.agent_id.clone());
        self.per_agent.get(&key).map_or_else(Vec::new, |progress| {
            progress
                .interrupted_native_children
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect()
        })
    }

    fn turn_interrupted(&self, agent_state: &AgentState) -> bool {
        let key = (agent_state.kind.clone(), agent_state.agent_id.clone());
        let by_lifecycle = self
            .per_agent
            .get(&key)
            .is_some_and(|progress| progress.current_turn_interrupted);
        let by_context = agent_state.turn_started_at.is_some()
            && settled_outcome(
                agent_state.status,
                agent_state.context.as_ref(),
                agent_state.last_activity,
            ) == Some(TurnSettleOutcome::Interrupted);
        by_lifecycle || by_context
    }
}

/// Adapters whose `spending_sources` ignores `login_env` and reads ambient host directories.
/// Replay refuses history walks for these adapters instead of reading the host machine's home.
const AMBIENT_SPEND_SOURCE_ADAPTERS: &[&str] = &["copilot", "kimi"];

/// Projected card values observed at one checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CheckpointProjected {
    pub(super) status: Option<AgentStatus>,
    pub(super) context_fill_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) context_fill_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) context_fill_is_measured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) compacted_unmeasured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reading_shape: Option<ReadingShapeMarker>,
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
    pub(super) current_tool: Option<CheckpointTool>,
    pub(super) permission_tool: Option<CheckpointTool>,
    pub(super) plan_body: Option<CheckpointPlanBody>,
    pub(super) compacting: Option<bool>,
    pub(super) compaction_count: Option<u32>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) thinking_enabled: Option<bool>,
    pub(super) fast: Option<bool>,
    pub(super) permission_mode: Option<crate::agents::LivePermissionMode>,
    pub(super) session_end_reason: Option<crate::agents::SessionEndReason>,
    pub(super) predecessor_end_reason: Option<crate::agents::SessionEndReason>,
    pub(super) request_retry: Option<crate::agents::RequestRetry>,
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
    pub(super) open_ask: Option<CheckpointOpenAsk>,
    pub(super) open_ask_event: Option<CheckpointOpenAskEvent>,
    pub(super) retired_ask_ordinal: Option<u32>,
    pub(super) listed_asks: Option<Vec<CheckpointListedAsk>>,
    pub(super) ask_detail_present: Option<bool>,
    pub(super) extra_questions: Option<usize>,
    pub(super) queued_asks: Option<Vec<CheckpointQueuedAsk>>,
    pub(super) recorded_answers: Option<Vec<CheckpointRecordedAnswer>>,
    pub(super) permission_settled: Option<bool>,
    pub(super) folder_trust: CheckpointFolderTrust,
    pub(super) hook_trust: CheckpointHookTrust,
    pub(super) sub_agents: Option<Vec<CheckpointSubAgent>>,
    pub(super) subagent_heading: Option<CheckpointSubAgentHeading>,
    pub(super) subagent_turn_dedup: Option<CheckpointSubagentTurnDedup>,
    pub(super) child_tool_calls: Option<BTreeMap<String, u32>>,
    pub(super) delegated_wait: Option<CheckpointDelegatedWait>,
    pub(super) parent_left_parked: Option<bool>,
    pub(super) background_shells: Option<Vec<CheckpointBackgroundShell>>,
    pub(super) background_shell_removed_by_report: Option<bool>,
    pub(super) shown_scripts: Option<Vec<CheckpointShownScript>>,
    pub(super) yielding_scripts: Option<usize>,
    pub(super) interrupted_native_children: Option<Vec<String>>,
    pub(super) turn_interrupted: Option<bool>,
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
    subagent_turn_dedup: Option<CheckpointSubagentTurnDedup>,
}

/// A sample checkpoint whose asserted fields did not match the projected card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct UnmetCheckpoint {
    pub(super) checkpoint: usize,
    pub(super) expected: Checkpoint,
    pub(super) projected: CheckpointProjected,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ReplayTrace {
    pub(super) scenario: String,
    pub(super) provenance: Provenance,
    pub(super) inputs: Vec<InputStepTrace>,
    pub(super) checkpoints: Vec<CheckpointTrace>,
    pub(super) unmet: Vec<UnmetCheckpoint>,
    pub(super) witnesses: Vec<CatalogWitnessTrace>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum InputStepTrace {
    Hook(Box<HookStepTrace>),
    Statusline(Box<StatuslineStepTrace>),
    Mod(Box<ModStepTrace>),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TracedEvent {
    pub(super) schema_version: String,
    pub(super) workspace_id: WorkspaceId,
    pub(super) session_name: String,
    pub(super) mux: Option<MuxName>,
    pub(super) source: String,
    pub(super) source_kind: String,
    pub(super) method: String,
    pub(super) timestamp: Timestamp,
    pub(super) params: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TracedContextObservation {
    pub(super) agent_id: AgentSessionId,
    pub(super) context: AgentContext,
    pub(super) provider_at_rest: bool,
    pub(super) provider_permission_pending: Option<bool>,
    pub(super) turn_error_observed: bool,
    pub(super) request_retry_observed: bool,
    pub(super) permission_mode_observed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TracedToolRun {
    pub(super) agent_id: AgentSessionId,
    pub(super) tool: Option<String>,
    pub(super) digest_ordinal: Option<u32>,
    pub(super) root_tool_used: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TracedHookRouting {
    pub(super) context_agent_id: Option<AgentSessionId>,
    pub(super) event_agent_id: Option<AgentSessionId>,
    pub(super) worktree_path: Option<String>,
    pub(super) server_url: Option<String>,
}

impl TracedHookRouting {
    fn from_routing(routing: &HookRouting) -> Self {
        Self {
            context_agent_id: routing.context_agent_id().cloned(),
            event_agent_id: routing.event_agent_id().cloned(),
            worktree_path: routing.worktree_path().map(str::to_owned),
            server_url: routing.server_url().map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HookStepTrace {
    pub(super) offset_ms: u32,
    pub(super) event: String,
    pub(super) decoded_event_name: String,
    pub(super) class: AgentHookClass,
    pub(super) ask_kind: Option<AskKind>,
    pub(super) routing: TracedHookRouting,
    pub(super) tool_start: Option<crate::agent_activity::ToolUse>,
    pub(super) permission_tool: Option<crate::agent_activity::ToolUse>,
    pub(super) admitted: bool,
    pub(super) provider_rest: Option<ProviderRest>,
    pub(super) is_state_snapshot: bool,
    pub(super) ends_session: bool,
    pub(super) records_progress: bool,
    pub(super) opens_native_subagent: bool,
    pub(super) events: Vec<TracedEvent>,
    pub(super) context: Option<TracedContextObservation>,
    pub(super) turn_error: Option<(AgentSessionId, AgentTurnError)>,
    pub(super) activity: Vec<TracedToolRun>,
    pub(super) transcript_entries: Vec<TranscriptEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct StatuslineStepTrace {
    pub(super) offset_ms: u32,
    pub(super) context: Option<TracedContextObservation>,
    pub(super) emitted_events: Vec<&'static str>,
    pub(super) provider_rest: Option<ProviderRest>,
    pub(super) events: Vec<TracedEvent>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TracedModReport {
    pub(super) session_id: String,
    pub(super) mod_version: String,
    pub(super) provider_version: Option<String>,
    pub(super) subagents: Vec<(String, SubagentContext)>,
    pub(super) context: AgentContext,
    pub(super) readings: bool,
    pub(super) turn_report: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ModStepTrace {
    pub(super) offset_ms: u32,
    pub(super) report: Option<TracedModReport>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum TracedAccountProbe {
    Found(Box<AgentAccount>),
    LoggedOut,
    Unavailable(AccountProbeError),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TracedAccountIdentity {
    pub(super) probe: TracedAccountProbe,
    pub(super) used_provider: Option<(&'static str, Option<String>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CheckpointTrace {
    pub(super) offset_ms: Option<u32>,
    pub(super) resolved_offset_ms: i64,
    pub(super) rows: Vec<SidebarRow>,
    pub(super) projected: CheckpointProjected,
    pub(super) account: Option<TracedAccountIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CatalogWitnessTrace {
    pub(super) element_id: &'static str,
    pub(super) matched: Vec<bool>,
}

/// Result of replaying one versioned sample through the production decoders and projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReplayedSample {
    pub(super) scenario: String,
    pub(super) provenance: Provenance,
    pub(super) unmet: Vec<UnmetCheckpoint>,
    pub(super) checkpoints: Vec<CheckpointProjected>,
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

fn shared_replay_pricing_cache() -> Result<&'static Path, String> {
    static CACHE: OnceLock<Result<(TempDir, PathBuf), String>> = OnceLock::new();
    let entry = CACHE.get_or_init(|| {
        let dir =
            TempDir::new().map_err(|err| format!("creating shared replay pricing dir: {err}"))?;
        let path = dir.path().join("prices.sqlite");
        seed_replay_pricing_cache(&path)?;
        Ok((dir, path))
    });
    match entry {
        Ok((_, path)) => Ok(path.as_path()),
        Err(err) => Err(err.clone()),
    }
}

struct TraceNormalizer {
    provider_home: PathBuf,
    fake_home: PathBuf,
    staged_workspace: PathBuf,
    ask_ids: HashMap<String, String>,
    tool_digests: HashMap<String, u32>,
}

impl TraceNormalizer {
    fn new(provider_home: &Path, fake_home: &Path, staged_workspace: &Path) -> Self {
        Self {
            provider_home: provider_home.to_path_buf(),
            fake_home: fake_home.to_path_buf(),
            staged_workspace: staged_workspace.to_path_buf(),
            ask_ids: HashMap::new(),
            tool_digests: HashMap::new(),
        }
    }

    fn normalize_ask_id_str(&mut self, raw: &str) -> String {
        if let Some(existing) = self.ask_ids.get(raw) {
            return existing.clone();
        }
        let ordinal = self.ask_ids.len() as u32 + 1;
        let normalized = format!("ask_{ordinal:016x}");
        self.ask_ids.insert(raw.to_owned(), normalized.clone());
        normalized
    }

    fn tool_digest_ordinal(&mut self, digest: &str) -> u32 {
        let next = self.tool_digests.len() as u32 + 1;
        *self.tool_digests.entry(digest.to_owned()).or_insert(next)
    }

    fn normalize_value(&mut self, value: serde_json::Value) -> serde_json::Value {
        let restored = restore_sample_tokens(
            &value,
            &self.provider_home,
            &self.fake_home,
            &self.staged_workspace,
        );
        self.rewrite_ask_ids(restored)
    }

    fn rewrite_ask_ids(&mut self, value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) => {
                if AskId::parse(&text).is_ok() {
                    serde_json::Value::String(self.normalize_ask_id_str(&text))
                } else {
                    let mut out = text;
                    for (raw, normalized) in &self.ask_ids {
                        if out.contains(raw.as_str()) {
                            out = out.replace(raw.as_str(), normalized);
                        }
                    }
                    serde_json::Value::String(out)
                }
            }
            serde_json::Value::Array(items) => serde_json::Value::Array(
                items
                    .into_iter()
                    .map(|item| self.rewrite_ask_ids(item))
                    .collect(),
            ),
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, self.rewrite_ask_ids(v)))
                    .collect(),
            ),
            other => other,
        }
    }

    fn normalize_serde<T>(&mut self, value: &T, label: &str) -> Result<T, String>
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let encoded = serde_json::to_value(value)
            .map_err(|err| format!("serializing {label} for trace normalization: {err}"))?;
        let normalized = self.normalize_value(encoded);
        serde_json::from_value(normalized)
            .map_err(|err| format!("deserializing normalized {label}: {err}"))
    }

    fn normalize_events(
        &mut self,
        envelopes: Vec<EventEnvelope>,
    ) -> Result<Vec<TracedEvent>, String> {
        envelopes
            .into_iter()
            .map(|envelope| {
                let params: serde_json::Value = serde_json::from_str(envelope.params.get())
                    .map_err(|err| {
                        format!("parsing event params for trace normalization: {err}")
                    })?;
                Ok(TracedEvent {
                    schema_version: envelope.schema_version,
                    workspace_id: envelope.workspace_id,
                    session_name: envelope.session_name,
                    mux: envelope.mux,
                    source: envelope.source,
                    source_kind: envelope.source_kind,
                    method: envelope.method,
                    timestamp: envelope.timestamp,
                    params: self.normalize_value(params),
                })
            })
            .collect()
    }

    fn normalize_context_observation(
        &mut self,
        obs: &ContextObservation,
    ) -> Result<TracedContextObservation, String> {
        Ok(TracedContextObservation {
            agent_id: obs.agent_id.clone(),
            context: self.normalize_serde(&obs.context, "agent context")?,
            provider_at_rest: obs.provider_at_rest,
            provider_permission_pending: obs.provider_permission_pending,
            turn_error_observed: obs.turn_error_observed,
            request_retry_observed: obs.request_retry_observed,
            permission_mode_observed: obs.permission_mode_observed,
        })
    }

    fn normalize_row(&mut self, row: &SidebarRow) -> Result<SidebarRow, String> {
        let mut normalized = self.normalize_serde(row, "sidebar row")?;
        if let Some(card) = normalized.as_agent_mut()
            && let Some(repeat) = card.tool_repeat.as_mut()
        {
            let ordinal = self.tool_digest_ordinal(&repeat.digest);
            repeat.digest = format!("digest_{ordinal}");
        }
        Ok(normalized)
    }

    fn normalize_transcript_entries(
        &mut self,
        entries: Vec<TranscriptEntry>,
    ) -> Result<Vec<TranscriptEntry>, String> {
        entries
            .into_iter()
            .map(|entry| self.normalize_serde(&entry, "transcript entry"))
            .collect()
    }
}

struct TraceCollector {
    normalizer: TraceNormalizer,
    inputs: Vec<InputStepTrace>,
    checkpoints: Vec<CheckpointTrace>,
}

fn evaluate_sample_witnesses(sample: &Sample) -> Vec<CatalogWitnessTrace> {
    OBSERVATION_ELEMENTS
        .iter()
        .filter_map(|element| {
            let check = element.check?;
            if check.scenario != sample.scenario || check.witnesses.is_empty() {
                return None;
            }
            let matched = check
                .witnesses
                .iter()
                .map(|&witness| witness.matches_steps(&sample.steps))
                .collect();
            Some(CatalogWitnessTrace {
                element_id: element.id,
                matched,
            })
        })
        .collect()
}

pub(super) fn trace_sample(sample: &Sample) -> Result<ReplayTrace, String> {
    let (_, trace) = replay_sample_inner(sample, None, true)?;
    trace.ok_or_else(|| "replay trace was not collected".to_owned())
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
    let (replayed, _) = replay_sample_inner(sample, prices_json, false)?;
    Ok(replayed)
}

fn replay_sample_inner(
    sample: &Sample,
    prices_json: Option<&str>,
    record_trace: bool,
) -> Result<(ReplayedSample, Option<ReplayTrace>), String> {
    let _managed_pricing = pricing::managed_pricing_isolation::ignore_host();
    let agent = definition_by_kind(&sample.adapter)
        .map_err(|err| format!("resolving adapter `{}`: {err}", sample.adapter))?;
    let staged_root = TempDir::new().map_err(|err| format!("creating staged root: {err}"))?;
    let provider_home = create_canonical_subdir(staged_root.path(), "provider_home")?;
    let fake_home = create_canonical_subdir(staged_root.path(), "home")?;
    let staged_workspace = create_canonical_subdir(staged_root.path(), "workspace")?;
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
    let runtime_pricing_path = runtime_paths.shared_pricing_table_path();
    let pricing_cache_path = match prices_json {
        Some(raw) => {
            seed_replay_pricing_cache_from_json(
                &runtime_pricing_path,
                raw,
                "inline replay price book",
            )?;
            runtime_pricing_path
        }
        None => {
            let shared = shared_replay_pricing_cache()?;
            if let Some(parent) = runtime_pricing_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("creating pricing cache parent dir: {err}"))?;
            }
            if fs::hard_link(shared, &runtime_pricing_path).is_err() {
                fs::copy(shared, &runtime_pricing_path)
                    .map_err(|err| format!("copying shared replay pricing cache: {err}"))?;
            }
            shared.to_path_buf()
        }
    };

    let login_env = provider_login_env(agent, &provider_home, &fake_home);
    let mut trust_login_env = login_env.clone();
    trust_login_env.insert("HOME".to_owned(), fake_home.to_string_lossy().into_owned());
    let kind_id = agent.spec().kind_id();

    if let Some(mode) = sample.permission_mode {
        append_staged_launch(
            &workspace_id,
            &kind_id,
            &sample.workspace,
            mode,
            sample.clock_epoch,
            &paths,
        )?;
    }

    let mut cursor = RollupCursor::new();
    let mut ask_tracker = AskTracker::default();
    let mut staged_files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut context_records: BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord> =
        BTreeMap::new();
    let mut probe_captures = super::account_tests::ReplayProbeCapture::default();
    let mut seen_account_keys: Vec<String> = Vec::new();
    let mut saw_rimz_ingress = false;
    let mut last_step_time: Option<Timestamp> = None;
    let mut checkpoint_index = 0usize;
    let mut unmet = Vec::new();
    let mut checkpoints = Vec::new();
    let mut trace = record_trace.then(|| TraceCollector {
        normalizer: TraceNormalizer::new(&provider_home, &fake_home, &staged_workspace),
        inputs: Vec::new(),
        checkpoints: Vec::new(),
    });

    for step in &sample.steps {
        match step {
            Step::Input(input) => {
                let step_time = sample.step_timestamp(input.offset_ms);
                last_step_time = Some(step_time);
                match &input.channel {
                    ChannelInput::Transcript { path, rows }
                    | ChannelInput::SessionFile { path, rows } => {
                        append_jsonl_rows(
                            &provider_home,
                            &fake_home,
                            &staged_workspace,
                            path,
                            rows,
                            step_time,
                        )?;
                    }
                    ChannelInput::File {
                        root,
                        path,
                        content,
                    } => {
                        write_staged_file(
                            *root,
                            &provider_home,
                            &fake_home,
                            &staged_workspace,
                            path,
                            content,
                            step_time,
                            &mut staged_files,
                        )?;
                    }
                    ChannelInput::Sqlite { root, path, tables } => {
                        write_staged_sqlite(
                            *root,
                            &provider_home,
                            &fake_home,
                            &staged_workspace,
                            path,
                            tables,
                            step_time,
                            &mut staged_files,
                        )?;
                    }
                    ChannelInput::ProbeResponse { response } => {
                        probe_captures.record(response);
                    }
                    ChannelInput::Hook { event, payload } => {
                        saw_rimz_ingress = true;
                        let resolved = resolve_sample_tokens(
                            payload,
                            &provider_home,
                            &fake_home,
                            &staged_workspace,
                        );
                        let wall_before = Timestamp::now();
                        let mut decoded = agent
                            .decode_hook(event, &resolved, &login_env)
                            .map_err(|err| format!("decoding hook `{event}`: {err}"))?;
                        let wall_after = Timestamp::now();
                        let event_name = decoded.event_name().to_owned();
                        let hook_class = decoded.class();
                        let hook_ask_kind = decoded.ask_kind();
                        let provider_rest = decoded.provider_rest();
                        let ends_session = decoded.ends_session();
                        let records_progress = decoded.records_progress();
                        let opens_native_subagent = decoded.opens_native_subagent();
                        let is_state_snapshot = decoded
                            .lifecycle()
                            .is_some_and(AgentLifecycleObservation::is_state_snapshot);
                        let mut hook_trace = match trace.as_mut() {
                            Some(trace) => {
                                let routing = trace.normalizer.normalize_serde(
                                    &TracedHookRouting::from_routing(decoded.routing()),
                                    "hook routing",
                                )?;
                                let tool_start = decoded.tool_start().and_then(|start| {
                                    crate::agent_activity::ToolUse::name_only(Some(&start.name))
                                });
                                let permission_tool = match decoded.permission_tool() {
                                    Some(tool) => Some(
                                        trace
                                            .normalizer
                                            .normalize_serde(tool, "hook permission tool")?,
                                    ),
                                    None => None,
                                };
                                Some(HookStepTrace {
                                    offset_ms: input.offset_ms,
                                    event: event.clone(),
                                    decoded_event_name: event_name.clone(),
                                    class: hook_class,
                                    ask_kind: hook_ask_kind,
                                    routing,
                                    tool_start,
                                    permission_tool,
                                    admitted: true,
                                    provider_rest,
                                    is_state_snapshot,
                                    ends_session,
                                    records_progress,
                                    opens_native_subagent,
                                    events: Vec::new(),
                                    context: None,
                                    turn_error: None,
                                    activity: Vec::new(),
                                    transcript_entries: Vec::new(),
                                })
                            }
                            None => None,
                        };
                        if !admit_decoded_hook(agent.spec().capabilities.native_ask_ui, &decoded) {
                            if let (Some(trace), Some(mut step_trace)) =
                                (trace.as_mut(), hook_trace)
                            {
                                step_trace.admitted = false;
                                trace
                                    .inputs
                                    .push(InputStepTrace::Hook(Box::new(step_trace)));
                            }
                            continue;
                        }
                        let mut step_envelopes = trace.as_ref().map(|_| Vec::new());
                        if provider_rest.is_some() {
                            apply_provider_rest(
                                agent,
                                &workspace_id,
                                &paths,
                                &mut cursor,
                                &context_records,
                                &pricing_cache_path,
                                &mut ask_tracker,
                                &decoded,
                                &staged_workspace,
                                &login_env,
                                step_time,
                                step_envelopes.as_mut(),
                            )?;
                            if let (Some(trace), Some(mut step_trace)) =
                                (trace.as_mut(), hook_trace)
                            {
                                step_trace.events = trace
                                    .normalizer
                                    .normalize_events(step_envelopes.unwrap_or_default())?;
                                trace
                                    .inputs
                                    .push(InputStepTrace::Hook(Box::new(step_trace)));
                            }
                            continue;
                        }
                        let hook_turn_error = decoded.turn_error().cloned();
                        let decoded_context_agent_id = decoded.context_agent_id().cloned();
                        let event_agent_id = decoded.event_agent_id().cloned();
                        if is_state_snapshot {
                            if let Some(mut obs) = decoded.take_observed_context() {
                                normalize_agent_context(&mut obs.context, step_time);
                                if let (Some(trace), Some(step_trace)) =
                                    (trace.as_mut(), hook_trace.as_mut())
                                {
                                    step_trace.context =
                                        Some(trace.normalizer.normalize_context_observation(&obs)?);
                                }
                                merge_hook_context_observation(
                                    agent,
                                    obs,
                                    step_time,
                                    &mut context_records,
                                );
                            }
                            if let Some(mut obs) = decoded.take_lifecycle() {
                                normalize_lifecycle_clocks(
                                    &mut obs,
                                    wall_before,
                                    wall_after,
                                    step_time,
                                );
                                record_lifecycle_observation(
                                    agent,
                                    &workspace_id,
                                    &paths,
                                    &mut cursor,
                                    &context_records,
                                    &pricing_cache_path,
                                    &mut ask_tracker,
                                    &event_name,
                                    obs,
                                    Some(&resolved),
                                    opens_native_subagent,
                                    &staged_workspace,
                                    &login_env,
                                    step_time,
                                    step_envelopes.as_mut(),
                                )?;
                            }
                            if let (Some(trace), Some(mut step_trace)) =
                                (trace.as_mut(), hook_trace)
                            {
                                step_trace.events = trace
                                    .normalizer
                                    .normalize_events(step_envelopes.unwrap_or_default())?;
                                trace
                                    .inputs
                                    .push(InputStepTrace::Hook(Box::new(step_trace)));
                            }
                            continue;
                        }
                        let recorded = if let Some(mut obs) = decoded.take_lifecycle() {
                            normalize_lifecycle_clocks(
                                &mut obs,
                                wall_before,
                                wall_after,
                                step_time,
                            );
                            record_lifecycle_observation(
                                agent,
                                &workspace_id,
                                &paths,
                                &mut cursor,
                                &context_records,
                                &pricing_cache_path,
                                &mut ask_tracker,
                                &event_name,
                                obs,
                                Some(&resolved),
                                opens_native_subagent,
                                &staged_workspace,
                                &login_env,
                                step_time,
                                step_envelopes.as_mut(),
                            )?
                        } else {
                            None
                        };
                        if event_name == PROVIDER_PERMISSION_ASK_EVENT && recorded.is_none() {
                            if let (Some(trace), Some(mut step_trace)) =
                                (trace.as_mut(), hook_trace)
                            {
                                step_trace.events = trace
                                    .normalizer
                                    .normalize_events(step_envelopes.unwrap_or_default())?;
                                trace
                                    .inputs
                                    .push(InputStepTrace::Hook(Box::new(step_trace)));
                            }
                            continue;
                        }
                        let (
                            observed_agent_id,
                            parent_agent_id,
                            root_tool_used,
                            tool_call,
                            subagent_stopped_parent,
                        ) = match recorded.as_ref().map(|item| &item.observation) {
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
                                    subagent_stopped_parent,
                                )
                            }
                            None => (
                                None,
                                None,
                                false,
                                agent.tool_call_signature(&event_name, &resolved, None),
                                None,
                            ),
                        };
                        let context_agent_id = observed_agent_id
                            .or_else(|| decoded_context_agent_id.clone())
                            .or(event_agent_id);
                        if let Some(agent_id) = context_agent_id.as_ref() {
                            if ends_session {
                                context_records.remove(&(kind_id.clone(), agent_id.clone()));
                            }
                            let tool_run =
                                tool_call.as_ref().map_or(ToolRun::Reset, |(tool, digest)| {
                                    ToolRun::Call { tool, digest }
                                });
                            let signal = recorded.as_ref().map(|item| &item.observation.signal);
                            let record_progress = records_progress || parent_agent_id.is_some();
                            let tool_change = decoded.tool_activity_change(signal);
                            let update_tools =
                                !matches!(tool_change, agent_activity::ToolActivityChange::Keep);
                            if record_progress || root_tool_used || update_tools {
                                agent_activity::record_activity(
                                    &runtime_paths,
                                    agent.spec().kind,
                                    agent_id.as_str(),
                                    record_progress.then_some(tool_run),
                                    root_tool_used,
                                    tool_change,
                                    step_time,
                                )
                                .map_err(|err| format!("updating agent activity: {err}"))?;
                                if record_progress {
                                    if let (Some(trace), Some(step_trace)) =
                                        (trace.as_mut(), hook_trace.as_mut())
                                    {
                                        let (tool, digest_ordinal) = match tool_call.as_ref() {
                                            Some((tool, digest)) => (
                                                Some((*tool).to_owned()),
                                                Some(trace.normalizer.tool_digest_ordinal(digest)),
                                            ),
                                            None => (None, None),
                                        };
                                        step_trace.activity.push(TracedToolRun {
                                            agent_id: agent_id.clone(),
                                            tool,
                                            digest_ordinal,
                                            root_tool_used,
                                        });
                                    }
                                } else if root_tool_used
                                    && let Some(step_trace) = hook_trace.as_mut()
                                {
                                    step_trace.activity.push(TracedToolRun {
                                        agent_id: agent_id.clone(),
                                        tool: None,
                                        digest_ordinal: None,
                                        root_tool_used: true,
                                    });
                                }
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
                                if let Some(step_trace) = hook_trace.as_mut() {
                                    step_trace.activity.push(TracedToolRun {
                                        agent_id: parent_id.clone(),
                                        tool: None,
                                        digest_ordinal: None,
                                        root_tool_used: false,
                                    });
                                }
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
                                if let (Some(trace), Some(step_trace)) =
                                    (trace.as_mut(), hook_trace.as_mut())
                                {
                                    step_trace.turn_error = Some((
                                        agent_id.clone(),
                                        trace
                                            .normalizer
                                            .normalize_serde(&marker, "hook turn error")?,
                                    ));
                                }
                                record_hook_turn_error(
                                    agent,
                                    agent_id,
                                    marker,
                                    step_time,
                                    &mut context_records,
                                );
                            }
                            let sets_retry = decoded
                                .observed_context()
                                .is_some_and(|obs| obs.context.request_retry.is_some());
                            if let Some(mut obs) = decoded.take_observed_context() {
                                normalize_agent_context(&mut obs.context, step_time);
                                if let (Some(trace), Some(step_trace)) =
                                    (trace.as_mut(), hook_trace.as_mut())
                                {
                                    step_trace.context =
                                        Some(trace.normalizer.normalize_context_observation(&obs)?);
                                }
                                merge_hook_context_observation(
                                    agent,
                                    obs,
                                    step_time,
                                    &mut context_records,
                                );
                            }
                            if !sets_retry
                                && recorded
                                    .as_ref()
                                    .is_some_and(|r| r.observation.signal.clears_request_retry())
                                && let Some(agent_id) = context_agent_id.as_ref()
                                && let Some(record) = context_records
                                    .get_mut(&(agent.spec().kind_id(), agent_id.clone()))
                            {
                                record.clear_request_retry(step_time);
                            }
                        }
                        let mut step_transcript = trace.as_ref().map(|_| Vec::new());
                        record_replay_native_answer(
                            agent,
                            &paths,
                            &mut cursor,
                            &decoded,
                            recorded.as_ref(),
                            step_time,
                            step_transcript.as_mut(),
                        )?;
                        if let Some(recorded) = recorded.as_ref() {
                            record_replay_conversation(
                                agent,
                                &paths,
                                &decoded,
                                recorded,
                                step_time,
                                step_transcript.as_mut(),
                            )?;
                        }
                        if let (Some(trace), Some(mut step_trace)) = (trace.as_mut(), hook_trace) {
                            step_trace.events = trace
                                .normalizer
                                .normalize_events(step_envelopes.unwrap_or_default())?;
                            step_trace.transcript_entries =
                                trace.normalizer.normalize_transcript_entries(
                                    step_transcript.unwrap_or_default(),
                                )?;
                            trace
                                .inputs
                                .push(InputStepTrace::Hook(Box::new(step_trace)));
                        }
                    }
                    ChannelInput::Statusline { payload } => {
                        saw_rimz_ingress = true;
                        let resolved = resolve_sample_tokens(
                            payload,
                            &provider_home,
                            &fake_home,
                            &staged_workspace,
                        );
                        let _clock = crate::utils::time::pin_clock(step_time);
                        let mut step_envelopes = trace.as_ref().map(|_| Vec::new());
                        let mut traced_context = None;
                        let mut traced_emitted = Vec::new();
                        let mut traced_provider_rest = None;
                        if let Some(mut obs) = agent.observe_context(agent.spec().kind, &resolved) {
                            agent.attach_context_cost(
                                &resolved,
                                &|| pricing::cached_book(&pricing_cache_path),
                                &mut obs.context,
                            );
                            normalize_agent_context(&mut obs.context, step_time);
                            if let Some(trace) = trace.as_mut() {
                                traced_context =
                                    Some(trace.normalizer.normalize_context_observation(&obs)?);
                            }
                            let emitted = record_context_observation(
                                agent,
                                &obs,
                                step_time,
                                &mut context_records,
                            );
                            if trace.is_some() {
                                traced_emitted = emitted.clone();
                            }
                            for event in emitted {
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
                                            let opens_native_subagent =
                                                decoded.opens_native_subagent();
                                            record_lifecycle_observation(
                                                agent,
                                                &workspace_id,
                                                &paths,
                                                &mut cursor,
                                                &context_records,
                                                &pricing_cache_path,
                                                &mut ask_tracker,
                                                PROVIDER_PERMISSION_ASK_EVENT,
                                                obs,
                                                Some(&resolved),
                                                opens_native_subagent,
                                                &staged_workspace,
                                                &login_env,
                                                step_time,
                                                step_envelopes.as_mut(),
                                            )?;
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
                                        traced_provider_rest = decoded.provider_rest();
                                        if traced_provider_rest.is_some() {
                                            apply_provider_rest(
                                                agent,
                                                &workspace_id,
                                                &paths,
                                                &mut cursor,
                                                &context_records,
                                                &pricing_cache_path,
                                                &mut ask_tracker,
                                                &decoded,
                                                &staged_workspace,
                                                &login_env,
                                                step_time,
                                                step_envelopes.as_mut(),
                                            )?;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        if let Some(trace) = trace.as_mut() {
                            let events = trace
                                .normalizer
                                .normalize_events(step_envelopes.unwrap_or_default())?;
                            trace.inputs.push(InputStepTrace::Statusline(Box::new(
                                StatuslineStepTrace {
                                    offset_ms: input.offset_ms,
                                    context: traced_context,
                                    emitted_events: traced_emitted,
                                    provider_rest: traced_provider_rest,
                                    events,
                                },
                            )));
                        }
                    }
                    ChannelInput::Mod { payload } => {
                        saw_rimz_ingress = true;
                        let resolved = resolve_sample_tokens(
                            payload,
                            &provider_home,
                            &fake_home,
                            &staged_workspace,
                        );
                        let _clock = crate::utils::time::pin_clock(step_time);
                        let wall_before = Timestamp::now();
                        let mut traced_report = None;
                        if let Some(mut report) = agent.observe_mod_report(&resolved) {
                            let wall_after = Timestamp::now();
                            for obs in &mut report.subagents {
                                obs.context.observed_at = step_time;
                            }
                            normalize_agent_context(&mut report.context, step_time);
                            if let Some(error) = report.context.turn_error.as_mut() {
                                normalize_hook_turn_error(
                                    error,
                                    wall_before,
                                    wall_after,
                                    step_time,
                                );
                            }
                            if let Some(settle) = report.context.settle.as_mut()
                                && settle.at >= wall_before
                                && settle.at <= wall_after
                            {
                                settle.at = step_time;
                            }
                            if let Some(trace) = trace.as_mut() {
                                let mut traced_subagents =
                                    Vec::with_capacity(report.subagents.len());
                                for obs in &report.subagents {
                                    traced_subagents.push((
                                        obs.agent_id.clone(),
                                        trace
                                            .normalizer
                                            .normalize_serde(&obs.context, "subagent context")?,
                                    ));
                                }
                                let session_id = trace
                                    .normalizer
                                    .normalize_serde(&report.session_id, "mod session id")?;
                                let mod_version = trace
                                    .normalizer
                                    .normalize_serde(&report.mod_version, "mod version")?;
                                let provider_version = trace.normalizer.normalize_serde(
                                    &report.provider_version,
                                    "mod provider version",
                                )?;
                                let context = trace
                                    .normalizer
                                    .normalize_serde(&report.context, "mod context")?;
                                traced_report = Some(TracedModReport {
                                    session_id,
                                    mod_version,
                                    provider_version,
                                    subagents: traced_subagents,
                                    context,
                                    readings: report.readings,
                                    turn_report: report.turn_report,
                                });
                            }
                            if !report.subagents.is_empty() {
                                subagent_context::write_observations(
                                    &runtime_paths,
                                    agent,
                                    &resolved,
                                    &report.subagents,
                                )
                                .map_err(|err| {
                                    format!("writing subagent context sidecar: {err}")
                                })?;
                            }
                        }
                        if let Some(trace) = trace.as_mut() {
                            trace
                                .inputs
                                .push(InputStepTrace::Mod(Box::new(ModStepTrace {
                                    offset_ms: input.offset_ms,
                                    report: traced_report,
                                })));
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
                let subagent_contexts = subagent_context::read_all(&runtime_paths);
                snapshot = snapshot
                    .with_agent_context(context_records.values().cloned().collect())
                    .with_subagent_context(subagent_contexts)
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
                        &provider_home,
                        &fake_home,
                        state_root.path(),
                        &runtime_paths,
                        &login_env,
                        &pricing_cache_path,
                        &snapshot,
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
                    agent,
                    &snapshot,
                    rollup.iter(),
                    &paths,
                    &kind_id,
                    sample.clock_epoch,
                    projected_account,
                    projected_history,
                    &staged_workspace,
                    &sample.workspace,
                    &trust_login_env,
                    &staged_files,
                    &mut ask_tracker,
                )?;
                let resolved_checkpoint = resolve_checkpoint_tokens(
                    checkpoint,
                    &provider_home,
                    &fake_home,
                    &staged_workspace,
                )?;
                let met = checkpoint_met(&resolved_checkpoint, &projected);
                let redacted = if trace.is_some() || !met {
                    Some(restore_projected_tokens(
                        &projected,
                        &provider_home,
                        &fake_home,
                        &staged_workspace,
                    )?)
                } else {
                    None
                };
                if let Some(trace) = trace.as_mut() {
                    let mut rows = snapshot
                        .rows()
                        .map(|row| trace.normalizer.normalize_row(row))
                        .collect::<Result<Vec<_>, _>>()?;
                    let mut projected = redacted
                        .clone()
                        .ok_or_else(|| "redacted projected checkpoint missing".to_owned())?;
                    if checkpoint.current_tool.is_none() {
                        for row in &mut rows {
                            if let Some(card) = row.as_agent_mut()
                                && let Some(tool) = card.current_tool.as_mut()
                            {
                                tool.target = None;
                            }
                        }
                        if let Some(CheckpointTool::Present { target, .. }) =
                            projected.current_tool.as_mut()
                        {
                            *target = None;
                        }
                    }
                    if checkpoint.plan_body.is_none() {
                        for row in &mut rows {
                            if let Some(card) = row.as_agent_mut() {
                                card.plan_excerpt = None;
                            }
                        }
                        projected.plan_body = None;
                    }
                    let account = match super::account_tests::probe_account_identity_for_trace(
                        agent,
                        &login_env,
                        &probe_captures,
                        checkpoint_time,
                    ) {
                        Some(probed) => {
                            let traced_probe = match probed.probe {
                                AccountProbe::Found(account) => {
                                    TracedAccountProbe::Found(Box::new(
                                        trace
                                            .normalizer
                                            .normalize_serde(&account, "account identity")?,
                                    ))
                                }
                                AccountProbe::LoggedOut => TracedAccountProbe::LoggedOut,
                                AccountProbe::Unavailable(err) => {
                                    TracedAccountProbe::Unavailable(err)
                                }
                            };
                            Some(TracedAccountIdentity {
                                probe: traced_probe,
                                used_provider: probed.used_provider,
                            })
                        }
                        None => None,
                    };
                    let resolved_offset_ms =
                        checkpoint_time.as_millisecond() - sample.clock_epoch.as_millisecond();
                    trace.checkpoints.push(CheckpointTrace {
                        offset_ms: checkpoint.offset_ms,
                        resolved_offset_ms,
                        rows,
                        projected,
                        account,
                    });
                }
                if !met {
                    let projected = redacted
                        .ok_or_else(|| "redacted projected checkpoint missing".to_owned())?;
                    unmet.push(UnmetCheckpoint {
                        checkpoint: checkpoint_index,
                        expected: checkpoint.as_ref().clone(),
                        projected,
                    });
                }
                checkpoints.push(projected);
                checkpoint_index += 1;
            }
        }
    }

    let trace_out = trace.map(|collector| ReplayTrace {
        scenario: sample.scenario.clone(),
        provenance: sample.provenance,
        inputs: collector.inputs,
        checkpoints: collector.checkpoints,
        unmet: unmet.clone(),
        witnesses: evaluate_sample_witnesses(sample),
    });

    Ok((
        ReplayedSample {
            scenario: sample.scenario.clone(),
            provenance: sample.provenance,
            unmet,
            checkpoints,
        },
        trace_out,
    ))
}

#[allow(clippy::too_many_arguments)]
fn project_checkpoint<'a>(
    agent: &AgentDefinition,
    snapshot: &SidebarSnapshot,
    rollup_agents: impl IntoIterator<Item = &'a AgentState>,
    paths: &StatePaths,
    kind_id: &AgentKind,
    clock_epoch: Timestamp,
    account: Option<super::account_tests::ProjectedAccount>,
    history: Option<ProjectedHistory>,
    staged_workspace: &Path,
    sample_workspace: &str,
    login_env: &BTreeMap<String, String>,
    staged_files: &BTreeSet<PathBuf>,
    ask_tracker: &mut AskTracker,
) -> Result<CheckpointProjected, String> {
    let pane_id = synthetic_pane_id();
    let agent_row_count = snapshot.rows().filter(|row| row.is_agent()).count();
    let row = snapshot.rows().find(|row| {
        row.is_agent()
            && row
                .pane
                .as_ref()
                .is_some_and(|pane| pane.pane_id == pane_id)
    });
    let card = row.and_then(SidebarRow::as_agent);
    let compaction_meter = row.map(|row| row.context_meter(ContextMeterScale::Compaction));
    let window_meter = row.map(|row| row.context_meter(ContextMeterScale::Window));
    let context_fill = row.and_then(SidebarRow::context_fill);
    let call_split = card.and_then(AgentCard::call_split);
    let reading_shape = card.and_then(|card| {
        let joined = card.context_reading()?;
        if joined.is_sidecar() {
            card.context.as_ref()?.tokens.as_ref()?.reading_shape()
        } else {
            card.usage.reading_shape()
        }
    });
    let tokens = card.and_then(|card| card.context.as_ref()?.tokens.as_ref());
    let cost = card.and_then(|card| card.context.as_ref()?.cost.as_ref());
    let agent_state = row.and_then(|row| {
        snapshot
            .agents
            .iter()
            .find(|state| state.kind == *kind_id && state.agent_id.as_str() == row.id)
    });
    let agent_reported_window = tokens
        .and_then(|tokens| tokens.context_window_size)
        .is_some()
        || agent_state.is_some_and(|state| state.usage.context_window.is_some());
    let open_ask = agent_state.map(|state| match state.open_ask.as_ref() {
        Some(ask) => CheckpointOpenAsk::Present {
            kind: ask.kind,
            ordinal: ask_tracker.ordinal_of(&ask.id),
        },
        None => CheckpointOpenAsk::Absent,
    });
    let open_ask_event = agent_state.map(|state| ask_tracker.open_ask_event(state));
    let retired_ask_ordinal = agent_state.and_then(|state| ask_tracker.retired_ask_ordinal(state));
    let listed_asks = match agent_state {
        Some(root) => {
            let mut views: Vec<(Timestamp, bool, String, u32, CheckpointListedAsk)> = Vec::new();
            let ask_owners = std::iter::once((root, CheckpointAskOwner::Parent)).chain(
                snapshot
                    .agents
                    .iter()
                    .filter(|child| {
                        child.is_provider_subagent()
                            && child.parent_agent_kind.as_ref().unwrap_or(&child.kind) == &root.kind
                            && child.parent_agent_id.as_ref() == Some(&root.agent_id)
                    })
                    .map(|child| {
                        (
                            child,
                            CheckpointAskOwner::Child {
                                child_id: child.agent_id.to_string(),
                            },
                        )
                    }),
            );
            for (state, owner) in ask_owners {
                for (ask, delivery) in state.actionable_asks() {
                    if delivery == AskDelivery::Blocking
                        && state.attention_ask(snapshot.now).is_none()
                    {
                        continue;
                    }
                    if let Some(detail) =
                        read_open_ask_at(paths, state, Some(&ask.id), snapshot.now)
                            .map_err(|err| format!("reading open ask: {err}"))?
                    {
                        let ordinal = ask_tracker.ordinal_of(&detail.open.id);
                        let child_sort_key = match &owner {
                            CheckpointAskOwner::Parent => String::new(),
                            CheckpointAskOwner::Child { child_id } => child_id.clone(),
                        };
                        let questions = detail
                            .questions
                            .into_iter()
                            .map(|question| CheckpointAskQuestion {
                                question: question.question,
                                options: question
                                    .options
                                    .into_iter()
                                    .map(|option| CheckpointAskOption {
                                        label: option.label,
                                        description: option.description,
                                    })
                                    .collect(),
                                multi_select: question.multi_select,
                            })
                            .collect();
                        views.push((
                            detail.open.since,
                            !owner.is_parent(),
                            child_sort_key,
                            ordinal,
                            CheckpointListedAsk {
                                owner: owner.clone(),
                                ordinal,
                                kind: detail.open.kind,
                                delivery: match detail.delivery {
                                    AskDelivery::Blocking => CheckpointAskDelivery::Blocking,
                                    AskDelivery::Async => CheckpointAskDelivery::Async,
                                    AskDelivery::Raised => CheckpointAskDelivery::Raised,
                                },
                                detail: detail.open.detail,
                                context: detail.context,
                                questions: Some(questions),
                            },
                        ));
                    }
                }
            }
            views.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.3.cmp(&b.3))
            });
            Some(views.into_iter().map(|(_, _, _, _, item)| item).collect())
        }
        None => None,
    };
    let queued_asks = card.map(|card| {
        card.queued_asks
            .iter()
            .map(|ask| CheckpointQueuedAsk {
                ordinal: ask_tracker.ordinal_of(&ask.id),
                detail: ask.detail.clone(),
            })
            .collect()
    });
    let recorded_answers = match agent_state {
        Some(state) => {
            let read = transcript::read_since(paths, transcript::recent_floor_at(snapshot.now))
                .map_err(|err| format!("reading transcript answers: {err}"))?;
            let items = read
                .entries
                .into_iter()
                .filter(|entry| {
                    entry.entry == TranscriptKind::Answer
                        && entry.kind == *kind_id
                        && entry.agent_id == state.agent_id
                })
                .filter_map(|entry| {
                    let ask_ordinal = entry
                        .id
                        .as_ref()
                        .and_then(|id| ask_tracker.existing_ordinal(id))?;
                    let answers = entry
                        .answers
                        .into_iter()
                        .map(|answer| CheckpointAskAnswer {
                            question: answer.question,
                            chosen: answer.chosen,
                            note: answer.note,
                        })
                        .collect();
                    Some(CheckpointRecordedAnswer {
                        ask_ordinal,
                        answers,
                    })
                })
                .collect();
            Some(items)
        }
        None => None,
    };
    let permission_settled = agent_state.map(AgentState::permission_settled);
    let folder_trust = project_folder_trust(
        agent,
        staged_workspace,
        sample_workspace,
        login_env,
        staged_files,
    );
    let hook_trust = project_hook_trust(agent, kind_id, login_env);
    let sub_agents = card.map(|card| {
        card.sub_agents
            .iter()
            .map(|child| project_sub_agent(child, clock_epoch))
            .collect()
    });
    let subagent_heading = card.map(|card| {
        let total_cost_usd = card.sub_agents.iter().fold(None, |total, child| {
            spending::sum_optional_cost(total, child.cost_usd)
        });
        CheckpointSubAgentHeading {
            count: card.sub_agents.len(),
            cost_micro_usd: total_cost_usd.and_then(usd_to_micros),
        }
    });
    let child_tool_calls = card.map(|card| {
        let current_native_ids: BTreeSet<&str> = card
            .current_sub_agents()
            .filter(|child| child.provider_native)
            .map(|child| child.id.as_str())
            .collect();
        let mut totals: BTreeMap<String, u32> = BTreeMap::new();
        for state in snapshot.agents.iter() {
            if state.kind == *kind_id
                && state.is_provider_subagent()
                && current_native_ids.contains(state.agent_id.as_str())
            {
                for (tool, &count) in &state.tool_calls {
                    let total = totals.entry(tool.clone()).or_default();
                    *total = total.saturating_add(count);
                }
            }
        }
        totals
    });
    let delegated_wait = card.map(|card| match card.delegated_wait.as_ref() {
        Some(wait) => CheckpointDelegatedWait::Present {
            child_id: wait.child_id.clone(),
            handle: wait.handle.clone(),
            detail: wait.detail.clone(),
        },
        None => CheckpointDelegatedWait::Absent,
    });
    let parent_left_parked = agent_state.map(|state| ask_tracker.left_parked(state));
    let background_shells = card.map(|card| {
        card.background_shells
            .iter()
            .map(|shell| CheckpointBackgroundShell {
                label: shell_display_label(shell),
                started_at_offset_ms: shell.started_at.as_millisecond()
                    - clock_epoch.as_millisecond(),
            })
            .collect()
    });
    let background_shell_removed_by_report =
        agent_state.map(|state| ask_tracker.background_shell_removed_by_report(state));
    let shown_scripts = card.map(|card| {
        card.shown_scripts(snapshot.now)
            .map(|script| CheckpointShownScript {
                label: script.label.clone(),
                started_at_offset_ms: script.started_at.as_millisecond()
                    - clock_epoch.as_millisecond(),
            })
            .collect()
    });
    let yielding_scripts = agent_state.map(|state| count_yielding_scripts(state, snapshot.now));
    let session_end_reason = rollup_agents
        .into_iter()
        .filter(|state| {
            state.kind == *kind_id
                && !state.is_provider_subagent()
                && state.ended_at.is_some()
                && state
                    .pane
                    .as_ref()
                    .is_some_and(|pane| pane.pane_id == pane_id)
        })
        .max_by(|a, b| {
            (a.ended_at, a.last_activity, a.agent_id.as_str()).cmp(&(
                b.ended_at,
                b.last_activity,
                b.agent_id.as_str(),
            ))
        })
        .and_then(|state| state.end_reason);
    let predecessor_end_reason = card.and_then(|card| {
        matches!(
            card.description(snapshot.now),
            CardDescription::PredecessorEnded(_)
        )
        .then(|| card.predecessor_end_reason())
        .flatten()
    });
    let request_retry = card.and_then(|card| {
        matches!(card.description(snapshot.now), CardDescription::Retrying(_))
            .then(|| card.request_retry())
            .flatten()
    });
    let interrupted_native_children =
        agent_state.map(|state| ask_tracker.interrupted_native_children(state));
    let turn_interrupted = agent_state.map(|state| ask_tracker.turn_interrupted(state));
    Ok(CheckpointProjected {
        status: card.map(|card| card.status),
        context_fill_pct: context_fill.and_then(ContextFill::display_percent),
        context_fill_tokens: context_fill.and_then(ContextFill::tokens),
        context_fill_is_measured: context_fill.map(ContextFill::is_measured),
        compacted_unmeasured: card.map(|card| card.compacted_unmeasured),
        reading_shape,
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
        current_tool: card.map(|card| CheckpointTool::from_tool(card.current_tool())),
        permission_tool: card.map(|card| CheckpointTool::from_tool(card.permission_tool())),
        plan_body: card.map(|card| match card.plan_excerpt() {
            Some(excerpt) => CheckpointPlanBody::Present {
                excerpt: excerpt.to_owned(),
            },
            None => CheckpointPlanBody::Absent,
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
        permission_mode: card.and_then(AgentCard::live_permission_mode),
        session_end_reason,
        predecessor_end_reason,
        request_retry,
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
            let total_tokens = context_fill
                .filter(|fill| fill.is_estimate())
                .and_then(ContextFill::tokens)?;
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
            .then(|| row.and_then(SidebarRow::context_window))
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
        open_ask,
        open_ask_event,
        retired_ask_ordinal,
        listed_asks,
        ask_detail_present: card.map(|card| card.ask_detail.is_some()),
        extra_questions: card.map(|card| card.extra_questions),
        queued_asks,
        recorded_answers,
        permission_settled,
        folder_trust,
        hook_trust,
        sub_agents,
        subagent_heading,
        subagent_turn_dedup: history.as_ref().and_then(|hist| hist.subagent_turn_dedup),
        child_tool_calls,
        delegated_wait,
        parent_left_parked,
        background_shells,
        background_shell_removed_by_report,
        shown_scripts,
        yielding_scripts,
        interrupted_native_children,
        turn_interrupted,
    })
}

pub(super) fn usd_to_micros(usd: f64) -> Option<u64> {
    (usd.is_finite() && usd >= 0.0).then(|| (usd * 1_000_000.0).round() as u64)
}

fn percent_to_bps(percent: f64) -> Option<u16> {
    (percent.is_finite() && (0.0..=100.0).contains(&percent))
        .then(|| (percent * 100.0).round().clamp(0.0, 10_000.0) as u16)
}

fn project_sub_agent(child: &SidebarSubAgent, clock_epoch: Timestamp) -> CheckpointSubAgent {
    CheckpointSubAgent {
        id: child.id.clone(),
        provider_native: child.provider_native,
        name: child.name.clone(),
        description: child.description.clone(),
        model: child.model.clone(),
        effort: child.effort.clone(),
        tokens: child.tokens.map(|tokens| match tokens {
            SubAgentTokens::Window(count) => CheckpointSubAgentTokens::Window(count),
            SubAgentTokens::Total(count) => CheckpointSubAgentTokens::Total(count),
        }),
        status: child.status,
        outcome: child.reported_outcome(),
        phase: child.phase,
        compacting: child.compacting,
        compaction_count: child.compaction_count,
        cost_micro_usd: child.cost_usd.and_then(usd_to_micros),
        last_activity_offset_ms: Some(
            child.last_activity.as_millisecond() - clock_epoch.as_millisecond(),
        ),
    }
}

fn shell_display_label(shell: &BackgroundShell) -> Option<String> {
    shell
        .description
        .as_deref()
        .filter(|value| usable_description(value))
        .and_then(single_line_description)
        .or_else(|| {
            shell
                .command
                .as_deref()
                .map(program_label)
                .filter(|label| !label.trim().is_empty())
        })
}

fn count_yielding_scripts(state: &AgentState, now: Timestamp) -> usize {
    let held_key = (!state.is_reviewing_permission(now) && state.is_awaiting_input())
        .then(|| {
            state
                .open_ask
                .as_ref()
                .and_then(|ask| ask.native_key.as_deref())
        })
        .flatten();
    let Some(key) = held_key else {
        return 0;
    };
    state
        .background_scripts
        .iter()
        .filter(|script| {
            script.held_by.as_deref() == Some(key)
                && now.duration_since(script.started_at) >= BACKGROUND_SCRIPT_SHOWN_AFTER
        })
        .count()
}

struct RecordedReplayLifecycle {
    observation: AgentLifecycleObservation,
    waiting_cleared: bool,
    cleared_ask_id: Option<AskId>,
}

#[allow(clippy::too_many_arguments)]
fn record_lifecycle_observation(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    context_records: &BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
    pricing_cache_path: &Path,
    ask_tracker: &mut AskTracker,
    event_name: &str,
    mut obs: AgentLifecycleObservation,
    hook_payload: Option<&serde_json::Value>,
    opens_native_subagent: bool,
    default_workspace: &Path,
    login_env: &BTreeMap<String, String>,
    step_time: Timestamp,
    mut event_sink: Option<&mut Vec<EventEnvelope>>,
) -> Result<Option<RecordedReplayLifecycle>, String> {
    let is_state_snapshot = obs.is_state_snapshot();
    let raw_was_subagent_stopped = matches!(obs.signal, LifecycleSignal::SubagentStopped { .. });

    let (_, pre_rollup, _) = cursor
        .fold(paths)
        .map_err(|err| format!("folding event log: {err}"))?;
    if event_name == PROVIDER_PERMISSION_ASK_EVENT
        && matches!(obs.signal, LifecycleSignal::AwaitingInput { .. })
    {
        let admitted = obs
            .agent_id
            .as_ref()
            .and_then(|id| pre_rollup.find(agent.spec().kind, id))
            .is_some_and(|row| row.admits_provider_permission_ask(step_time));
        if !admitted {
            return Ok(None);
        }
    }

    ask_tracker.begin_lifecycle_input();
    obs.pane_id.get_or_insert_with(synthetic_pane_id);
    let released = if !is_state_snapshot
        && let Some(payload) = hook_payload
        && let Some(derived) = obs.resolved_keyed_ask(agent, payload, login_env, |id| {
            pre_rollup.find(agent.spec().kind, id)
        }) {
        append_lifecycle_observation(
            agent,
            workspace_id,
            paths,
            cursor,
            context_records,
            pricing_cache_path,
            ask_tracker,
            AgentLifecycleObservation::ASK_CALL_RESOLVED_EVENT,
            &derived,
            None,
            &[],
            false,
            step_time,
            event_sink.as_deref_mut(),
        )?;
        true
    } else {
        false
    };
    let correlate_rollup = if released {
        cursor
            .fold(paths)
            .map_err(|err| format!("folding event log: {err}"))?
            .1
    } else {
        pre_rollup
    };
    obs.correlate_subagent(
        agent,
        correlate_rollup.iter(),
        default_workspace,
        opens_native_subagent,
        || login_env,
    );

    let mut rollup_cache = None;
    let mut fold_err = None;
    obs.assign_ask_ids(|id| {
        if rollup_cache.is_none() && fold_err.is_none() {
            match cursor.fold(paths) {
                Ok((_, rollup, _)) => rollup_cache = Some(rollup),
                Err(err) => fold_err = Some(format!("folding event log: {err}")),
            }
        }
        rollup_cache
            .as_ref()
            .and_then(|rollup| rollup.find(agent.spec().kind, id))
            .cloned()
    });
    if let Some(err) = fold_err {
        return Err(err);
    }

    let spawned_subagents = obs.spawned_subagents(agent, Some(default_workspace), || login_env);
    let planned = append_lifecycle_observation(
        agent,
        workspace_id,
        paths,
        cursor,
        context_records,
        pricing_cache_path,
        ask_tracker,
        event_name,
        &obs,
        hook_payload,
        &spawned_subagents,
        raw_was_subagent_stopped,
        step_time,
        event_sink,
    )?;
    let waiting_cleared = planned.receipt.waiting_cleared;
    let cleared_ask_id = planned.receipt.cleared_ask_id;

    Ok(Some(RecordedReplayLifecycle {
        observation: obs,
        waiting_cleared,
        cleared_ask_id,
    }))
}

#[allow(clippy::too_many_arguments)]
fn append_lifecycle_observation(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    context_records: &BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
    pricing_cache_path: &Path,
    ask_tracker: &mut AskTracker,
    event_name: &str,
    obs: &AgentLifecycleObservation,
    hook_payload: Option<&serde_json::Value>,
    spawned_subagents: &[SpawnedSubagent],
    raw_was_subagent_stopped: bool,
    step_time: Timestamp,
    mut event_sink: Option<&mut Vec<EventEnvelope>>,
) -> Result<PlannedLifecycleEvents, String> {
    let mut obs = obs.clone();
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
    let known_side = obs
        .agent_id
        .as_ref()
        .is_some_and(|agent_id| cursor.is_side_session(agent_id));
    let intent = AgentLifecycleIntent {
        session_name: SYNTHETIC_SESSION_NAME,
        agent_kind: kind_id.clone(),
        event_name,
        observation: &obs,
        spawned_subagents,
    };
    let planned = plan_lifecycle_events(workspace_id, &intent, &rollup, known_side, |agent_id| {
        context_records
            .get(&(kind_id.clone(), agent_id.clone()))
            .and_then(|record| {
                record
                    .context
                    .tokens
                    .as_ref()
                    .map(|tokens| tokens.decode_reading(record.context.observed_at))
            })
    });
    for item in &planned.events {
        let mut envelope = item.envelope.clone();
        envelope.timestamp = step_time;
        event_log::append(&paths.events_log, &envelope)
            .map_err(|err| format!("appending lifecycle event: {err}"))?;
        if let Some(sink) = event_sink.as_deref_mut() {
            sink.push(envelope);
        }
        if let Some(event_agent_id) = item.agent_id.as_ref() {
            let (_, item_rollup, _) = cursor
                .fold(paths)
                .map_err(|err| format!("folding event log: {err}"))?;
            let key = (kind_id.clone(), event_agent_id.clone());
            ask_tracker.sync_planned_event(
                agent,
                item_rollup.find(agent.spec().kind, event_agent_id),
                &key,
                item,
                hook_payload,
                raw_was_subagent_stopped,
            );
        }
    }
    Ok(planned)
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

fn record_replay_native_answer(
    agent: &AgentDefinition,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    decoded: &HookOutput,
    recorded: Option<&RecordedReplayLifecycle>,
    step_time: Timestamp,
    transcript_sink: Option<&mut Vec<TranscriptEntry>>,
) -> Result<(), String> {
    let Some(agent_id) = decoded.event_agent_id() else {
        return Ok(());
    };
    let (_, rollup, _) = cursor
        .fold(paths)
        .map_err(|err| format!("folding event log for native answer: {err}"))?;
    let state = rollup.find(agent.spec().kind, agent_id);
    let Some(entry) = decoded.native_answer_entry(
        paths,
        NativeAnswerContext {
            kind: agent.spec().kind_id(),
            at: step_time,
            state,
            waiting_cleared: recorded.is_some_and(|recorded| recorded.waiting_cleared),
            cleared_ask_id: recorded.and_then(|recorded| recorded.cleared_ask_id.clone()),
            require_ask_id: false,
        },
        |_| false,
    ) else {
        return Ok(());
    };
    let appended = transcript::append_answer_if_missing_at(paths, &entry, step_time)
        .map_err(|err| format!("appending native ask answer: {err}"))?;
    if appended && let Some(sink) = transcript_sink {
        sink.push(entry);
    }
    Ok(())
}

fn record_replay_conversation(
    agent: &AgentDefinition,
    paths: &StatePaths,
    decoded: &HookOutput,
    recorded: &RecordedReplayLifecycle,
    step_time: Timestamp,
    mut transcript_sink: Option<&mut Vec<TranscriptEntry>>,
) -> Result<(), String> {
    let obs = &recorded.observation;
    if obs.parent_agent_id.is_some() && obs.ask_queue.is_none() {
        return Ok(());
    }
    let Some(agent_id) = obs.agent_id.clone() else {
        return Ok(());
    };
    let kind = agent.spec().kind_id();
    let entry_base = |entry_kind, text: String| {
        let mut entry =
            TranscriptEntry::new(step_time, kind.clone(), agent_id.clone(), entry_kind, text);
        entry.name = obs.agent_name.clone();
        entry.profile = obs.launch.profile.clone();
        entry.role = obs.launch.role.clone();
        entry
    };
    let (queued_asks, queued_answers) =
        obs.ask_queue_transcript_entries(true, &entry_base, |_| false);
    for entry in queued_asks {
        transcript::append(paths, &entry)
            .map_err(|err| format!("appending queued ask transcript entry: {err}"))?;
        if let Some(sink) = transcript_sink.as_deref_mut() {
            sink.push(entry);
        }
    }
    for entry in queued_answers {
        let appended = transcript::append_answer_if_missing_at(paths, &entry, step_time)
            .map_err(|err| format!("appending queued answer transcript entry: {err}"))?;
        if appended && let Some(sink) = transcript_sink.as_deref_mut() {
            sink.push(entry);
        }
    }
    if obs.parent_agent_id.is_some() {
        return Ok(());
    }
    match &obs.signal {
        LifecycleSignal::TurnStarted { .. }
        | LifecycleSignal::CompactionEnded { failed: false, .. } => {
            if let Some(prompt) = obs.prompt.as_deref() {
                let sections = crate::store::message::classify_submitted_prompt(prompt, &[], &[]);
                if let Some((index, ask_id)) =
                    crate::store::message::human_answer_for_prompt_sections(
                        paths,
                        &kind,
                        &agent_id,
                        step_time,
                        &obs.signal,
                        recorded.waiting_cleared,
                        &sections,
                        |idx| &sections[idx].origin,
                        || None,
                        |_| false,
                    )
                {
                    let mut entry =
                        entry_base(TranscriptKind::Prompt, sections[index].text.clone());
                    entry.make_human_answer(ask_id);
                    let appended = transcript::append_answer_if_missing_at(
                        paths, &entry, step_time,
                    )
                    .map_err(|err| format!("appending human answer transcript entry: {err}"))?;
                    if appended && let Some(sink) = transcript_sink {
                        sink.push(entry);
                    }
                }
            }
        }
        LifecycleSignal::AwaitingInput { .. } => {
            if let Some(entry) = obs.blocking_ask_transcript_entry(
                decoded.final_message(),
                decoded.questions(),
                entry_base,
            ) {
                transcript::append(paths, &entry)
                    .map_err(|err| format!("appending blocking ask transcript entry: {err}"))?;
                if let Some(sink) = transcript_sink {
                    sink.push(entry);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn append_staged_launch(
    workspace_id: &WorkspaceId,
    kind_id: &AgentKind,
    workspace: &str,
    mode: PermissionMode,
    clock_epoch: Timestamp,
    paths: &StatePaths,
) -> Result<(), String> {
    let agent_id = AgentSessionId::from(SYNTHETIC_LAUNCH_AGENT_ID);
    let mut envelope = EventEnvelope::agent_launched(
        workspace_id.clone(),
        SYNTHETIC_SESSION_NAME,
        kind_id,
        AgentLaunchPayload {
            agent_id: agent_id.clone(),
            launch_id: Some(agent_id),
            system_prompt_digest: None,
            agent_name: SYNTHETIC_LAUNCH_AGENT_NAME.to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                mode: Some(mode),
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Starting,
            run_id: None,
            pane_id: Some(synthetic_pane_id()),
            runtime_owner: None,
            worktree_path: Some(workspace.to_owned()),
            worktree_branch: None,
            prompt: None,
            description: None,
        },
    );
    envelope.timestamp = clock_epoch;
    event_log::append(&paths.events_log, &envelope)
        .map_err(|err| format!("appending staged launch event: {err}"))
}

fn create_canonical_subdir(root: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = root.join(name);
    fs::create_dir_all(&dir)
        .map_err(|err| format!("creating staged dir `{}`: {err}", dir.display()))?;
    Ok(fs::canonicalize(&dir).unwrap_or(dir))
}

fn prepare_staged_path(
    root: FileRoot,
    provider_home: &Path,
    fake_home: &Path,
    staged_workspace: &Path,
    relative_path: &str,
) -> Result<PathBuf, String> {
    let rel = validate_relative_provider_path(relative_path)?;
    let base = match root {
        FileRoot::ProviderHome => provider_home,
        FileRoot::Home => fake_home,
        FileRoot::Workspace => staged_workspace,
    };
    let full = base.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("creating staged dir `{}`: {err}", parent.display()))?;
    }
    Ok(full)
}

#[allow(clippy::too_many_arguments)]
fn write_staged_file(
    root: FileRoot,
    provider_home: &Path,
    fake_home: &Path,
    staged_workspace: &Path,
    relative_path: &str,
    content: &str,
    step_time: Timestamp,
    staged_files: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let full = prepare_staged_path(
        root,
        provider_home,
        fake_home,
        staged_workspace,
        relative_path,
    )?;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&full)
        .map_err(|err| format!("opening staged file `{}`: {err}", full.display()))?;
    let resolved = resolve_sample_tokens_str(content, provider_home, fake_home, staged_workspace);
    file.write_all(resolved.as_bytes())
        .map_err(|err| format!("writing staged file `{}`: {err}", full.display()))?;
    set_staged_mtime(&file, &full, step_time)?;
    if let Ok(canonical) = fs::canonicalize(&full) {
        staged_files.insert(canonical);
    }
    staged_files.insert(full);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_staged_sqlite(
    root: FileRoot,
    provider_home: &Path,
    fake_home: &Path,
    staged_workspace: &Path,
    relative_path: &str,
    tables: &BTreeMap<String, SqliteTable>,
    step_time: Timestamp,
    staged_files: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let full = prepare_staged_path(
        root,
        provider_home,
        fake_home,
        staged_workspace,
        relative_path,
    )?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut os = full.as_os_str().to_os_string();
        os.push(suffix);
        let target = PathBuf::from(os);
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "removing prior staged sqlite file `{}`: {err}",
                    target.display()
                ));
            }
        }
    }
    {
        let conn = rusqlite::Connection::open(&full)
            .map_err(|err| format!("creating staged sqlite db `{}`: {err}", full.display()))?;
        conn.execute_batch("PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF;")
            .map_err(|err| format!("configuring staged sqlite db `{}`: {err}", full.display()))?;
        populate_sqlite_connection(
            &conn,
            tables,
            Some((provider_home, fake_home, staged_workspace)),
        )?;
        if tables.is_empty() {
            conn.execute_batch("PRAGMA user_version = 0;")
                .map_err(|err| {
                    format!(
                        "initializing empty staged sqlite db `{}`: {err}",
                        full.display()
                    )
                })?;
        }
    }
    let file = OpenOptions::new()
        .write(true)
        .open(&full)
        .map_err(|err| format!("opening staged sqlite db `{}`: {err}", full.display()))?;
    set_staged_mtime(&file, &full, step_time)?;
    if let Ok(canonical) = fs::canonicalize(&full) {
        staged_files.insert(canonical);
    }
    staged_files.insert(full);
    Ok(())
}

fn is_staged_file(path: &Path, staged_files: &BTreeSet<PathBuf>) -> bool {
    if staged_files.contains(path) {
        return true;
    }
    path.canonicalize()
        .is_ok_and(|canonical| staged_files.contains(&canonical))
}

fn normalize_workspace_key(key: &Path, staged_workspace: &Path, sample_workspace: &str) -> String {
    if let Ok(rel) = key.strip_prefix(staged_workspace) {
        if rel.as_os_str().is_empty() {
            return sample_workspace.to_owned();
        }
        return Path::new(sample_workspace)
            .join(rel)
            .to_string_lossy()
            .into_owned();
    }
    key.to_string_lossy().into_owned()
}

fn project_folder_trust(
    agent: &AgentDefinition,
    staged_workspace: &Path,
    sample_workspace: &str,
    login_env: &BTreeMap<String, String>,
    staged_files: &BTreeSet<PathBuf>,
) -> CheckpointFolderTrust {
    if staged_files.is_empty() {
        return CheckpointFolderTrust::Absent;
    }
    let Some(trust) = agent.folder_trust(staged_workspace, None, login_env) else {
        return CheckpointFolderTrust::Absent;
    };
    match trust {
        FolderTrust::Decided => CheckpointFolderTrust::Decided,
        FolderTrust::Restricted { key } => CheckpointFolderTrust::Restricted {
            answer_location: normalize_workspace_key(&key, staged_workspace, sample_workspace),
        },
        FolderTrust::Undecided(gap) => {
            if !is_staged_file(&gap.path, staged_files) {
                return CheckpointFolderTrust::Absent;
            }
            CheckpointFolderTrust::Undecided {
                answer_location: normalize_workspace_key(
                    &gap.key,
                    staged_workspace,
                    sample_workspace,
                ),
            }
        }
    }
}

fn project_hook_trust(
    agent: &AgentDefinition,
    kind_id: &AgentKind,
    login_env: &BTreeMap<String, String>,
) -> CheckpointHookTrust {
    if agent.hook_trust_choice().is_none() {
        return CheckpointHookTrust::Absent;
    }
    match ProviderLogin::default_for(kind_id.clone()).health(login_env) {
        Ok(()) => CheckpointHookTrust::Trusted,
        Err(BirthLoginErr::HooksMissing { .. }) => CheckpointHookTrust::HooksMissing,
        Err(BirthLoginErr::HooksDisabled { .. }) => CheckpointHookTrust::HooksDisabled,
        Err(BirthLoginErr::HooksUntrusted {
            hooks, fix, choice, ..
        }) => CheckpointHookTrust::HooksUntrusted {
            hooks: hooks.into_string(),
            fix: fix.into_string(),
            choice: choice.map(str::to_owned),
        },
        Err(_) => CheckpointHookTrust::Absent,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_provider_rest(
    agent: &AgentDefinition,
    workspace_id: &WorkspaceId,
    paths: &StatePaths,
    cursor: &mut RollupCursor,
    context_records: &BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
    pricing_cache_path: &Path,
    ask_tracker: &mut AskTracker,
    decoded: &HookOutput,
    default_workspace: &Path,
    login_env: &BTreeMap<String, String>,
    step_time: Timestamp,
    event_sink: Option<&mut Vec<EventEnvelope>>,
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
    record_lifecycle_observation(
        agent,
        workspace_id,
        paths,
        cursor,
        context_records,
        pricing_cache_path,
        ask_tracker,
        decoded.event_name(),
        obs,
        None,
        false,
        default_workspace,
        login_env,
        step_time,
        event_sink,
    )?;
    Ok(())
}

fn provider_login_env(
    agent: &AgentDefinition,
    provider_home: &Path,
    fake_home: &Path,
) -> BTreeMap<String, String> {
    let provider_dir = provider_home.to_string_lossy().into_owned();
    let mut env = BTreeMap::new();
    for &key in agent.config_home_env_keys() {
        env.insert(key.to_owned(), provider_dir.clone());
    }
    if env.is_empty() {
        env.insert("HOME".to_owned(), fake_home.to_string_lossy().into_owned());
    }
    env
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
    fake_home: &Path,
    staged_workspace: &Path,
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
        let resolved = resolve_sample_tokens(row, provider_home, fake_home, staged_workspace);
        let encoded = serde_json::to_string(&resolved)
            .map_err(|err| format!("encoding staged JSONL row for `{relative_path}`: {err}"))?;
        writeln!(file, "{encoded}")
            .map_err(|err| format!("writing staged JSONL row for `{relative_path}`: {err}"))?;
    }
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
    fake_home: &Path,
    state_root: &Path,
    runtime_paths: &RuntimePaths,
    login_env: &BTreeMap<String, String>,
    pricing_cache_path: &Path,
    snapshot: &SidebarSnapshot,
    rollup_empty: bool,
    saw_rimz_ingress: bool,
    checkpoint: &Checkpoint,
    checkpoint_index: usize,
    checkpoint_time: Timestamp,
) -> Result<ProjectedHistory, String> {
    let _clock = crate::utils::time::pin_clock(checkpoint_time);
    let prices = pricing::cached_book(pricing_cache_path);
    let pane_id = synthetic_pane_id();
    let row = snapshot.rows().find(|row| {
        row.is_agent()
            && row
                .pane
                .as_ref()
                .is_some_and(|pane| pane.pane_id == pane_id)
    });
    let agent_state = row.and_then(|row| {
        snapshot.agents.iter().find(|state| {
            state.kind.as_str() == agent.spec().kind && state.agent_id.as_str() == row.id
        })
    });

    let mut projected = ProjectedHistory::default();

    if checkpoint.history_transcript_path.is_some() {
        projected.transcript_path = agent_state
            .and_then(|state| agent.session_transcript(state.agent_id.as_str(), None, login_env))
            .filter(|path| path.is_file())
            .as_deref()
            .map(|path| relative_staged_home_path(provider_home, fake_home, path))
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

    let breakdown = if checkpoint.history_effort.is_some()
        || checkpoint.history_subagent_spend.is_some()
        || checkpoint.subagent_turn_dedup.is_some()
    {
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
        || checkpoint.history_subagent_spend.is_some()
        || checkpoint.subagent_turn_dedup.is_some();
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

    let (session_paths, companion_paths): (Vec<PathBuf>, BTreeSet<PathBuf>) = if checkpoint
        .history_subagent_spend
        .is_some()
        || checkpoint.subagent_turn_dedup.is_some()
    {
        agent_state
            .map(|state| {
                let prior = state.transcript_path.as_deref().map(Path::new);
                let main_path = agent.session_transcript(state.agent_id.as_str(), prior, login_env);
                let session_paths =
                    agent.session_spend_transcripts(state.agent_id.as_str(), prior, login_env);
                let companion_paths = session_paths
                    .iter()
                    .filter(|path| main_path.as_ref() != Some(*path))
                    .cloned()
                    .collect();
                (session_paths, companion_paths)
            })
            .unwrap_or_default()
    } else {
        Default::default()
    };

    if checkpoint.history_subagent_spend.is_some() {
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

    if checkpoint.subagent_turn_dedup.is_some() {
        let canonicalize_or_clone =
            |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let session_path_set: BTreeSet<PathBuf> = session_paths
            .iter()
            .map(|path| canonicalize_or_clone(path))
            .collect();
        let companion_path_set: BTreeSet<PathBuf> = companion_paths
            .iter()
            .map(|path| canonicalize_or_clone(path))
            .collect();
        let parsed_files: Vec<(bool, Vec<spending::CachedEntry>)> = session_paths
            .iter()
            .map(|path| {
                let canon = canonicalize_or_clone(path);
                let file_is_child = spending::subagent_child_id(path).is_some()
                    || companion_path_set.contains(&canon);
                let entries = agent
                    .parse_spend(path, None, &prices)
                    .entries
                    .into_iter()
                    .filter(|entry| entry.ts_secs >= year_start)
                    .collect();
                (file_is_child, entries)
            })
            .collect();
        let mut main_chain = spending::SidechainDedup::default();
        let mut child_chain = spending::SidechainDedup::default();
        for (file_is_child, entries) in &parsed_files {
            for entry in entries {
                if *file_is_child || entry.is_sidechain {
                    child_chain.insert(entry);
                } else {
                    main_chain.insert(entry);
                }
            }
        }
        let mut raw_tokens = 0u64;
        let mut raw_usd = 0.0f64;
        let mut raw_child_tokens = 0u64;
        let mut raw_child_usd = 0.0f64;
        for entry in main_chain.into_counted() {
            raw_tokens = raw_tokens.saturating_add(entry_display_tokens(entry));
            raw_usd += entry.cost_usd;
        }
        for entry in child_chain.into_counted() {
            let tokens = entry_display_tokens(entry);
            raw_tokens = raw_tokens.saturating_add(tokens);
            raw_usd += entry.cost_usd;
            raw_child_tokens = raw_child_tokens.saturating_add(tokens);
            raw_child_usd += entry.cost_usd;
        }
        let mut stats_tokens = 0u64;
        let mut stats_usd = 0.0f64;
        let mut stats_child_tokens = 0u64;
        let mut stats_child_usd = 0.0f64;
        for (path, entry) in &counted {
            let canon = canonicalize_or_clone(path);
            if !session_path_set.contains(&canon) {
                continue;
            }
            let tokens = entry_display_tokens(entry);
            stats_tokens = stats_tokens.saturating_add(tokens);
            stats_usd += entry.cost_usd;
            if spending::subagent_child_id(path).is_some()
                || companion_path_set.contains(&canon)
                || entry.is_sidechain
            {
                stats_child_tokens = stats_child_tokens.saturating_add(tokens);
                stats_child_usd += entry.cost_usd;
            }
        }
        let effort_tokens = breakdown
            .as_ref()
            .map_or(0, |b| b.total.tokens.display_total());
        let effort_usd_micros = breakdown
            .as_ref()
            .and_then(|b| b.total.cost_usd)
            .and_then(usd_to_micros)
            .unwrap_or(0);
        let effort_subagent_tokens = breakdown.as_ref().map_or(0, |b| {
            b.subagents
                .values()
                .map(|slot| slot.tokens.display_total())
                .sum()
        });
        let effort_subagent_usd_micros = breakdown
            .as_ref()
            .and_then(|b| {
                b.subagents.values().fold(None, |total, slot| {
                    spending::sum_optional_cost(total, slot.cost_usd)
                })
            })
            .and_then(usd_to_micros)
            .unwrap_or(0);
        projected.subagent_turn_dedup = Some(CheckpointSubagentTurnDedup {
            raw_tokens,
            raw_usd_micros: usd_to_micros(raw_usd).unwrap_or(0),
            raw_child_tokens,
            raw_child_usd_micros: usd_to_micros(raw_child_usd).unwrap_or(0),
            stats_tokens,
            stats_usd_micros: usd_to_micros(stats_usd).unwrap_or(0),
            stats_child_tokens,
            stats_child_usd_micros: usd_to_micros(stats_child_usd).unwrap_or(0),
            effort_tokens,
            effort_usd_micros,
            effort_subagent_tokens,
            effort_subagent_usd_micros,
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

fn strip_staged_root(root: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    let canon_root = fs::canonicalize(root).ok()?;
    let canon_path = fs::canonicalize(path).ok()?;
    canon_path
        .strip_prefix(&canon_root)
        .ok()
        .map(Path::to_path_buf)
}

fn relative_staged_home_path(
    provider_home: &Path,
    fake_home: &Path,
    path: &Path,
) -> Result<String, String> {
    let rel = strip_staged_root(provider_home, path)
        .or_else(|| strip_staged_root(fake_home, path))
        .ok_or_else(|| {
            format!(
                "session_transcript returned path `{}` outside isolated provider home `{}` and staged home `{}`",
                path.display(),
                provider_home.display(),
                fake_home.display()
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

pub(super) fn normalize_lifecycle_clocks(
    obs: &mut AgentLifecycleObservation,
    wall_before: Timestamp,
    wall_after: Timestamp,
    step_time: Timestamp,
) {
    let shift = |ts: &mut Timestamp| {
        if *ts >= wall_before && *ts <= wall_after {
            *ts = step_time;
        }
    };
    if let Some(report) = &mut obs.background_shells {
        match report {
            BackgroundShellReport::Started { shell } => shift(&mut shell.started_at),
            BackgroundShellReport::Snapshot { shells } => {
                for shell in shells {
                    shift(&mut shell.started_at);
                }
            }
            BackgroundShellReport::Finished { .. } => {}
        }
    }
    if let Some(report) = &mut obs.background_scripts
        && let BackgroundScriptReport::Started { script } = report
    {
        shift(&mut script.started_at);
    }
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
fn normalize_agent_context(context: &mut AgentContext, step_time: Timestamp) {
    let raw_observed_at = context.observed_at;
    context.observed_at = step_time;
    if let Some(tokens) = &mut context.tokens {
        tokens.remap_reading_observed_at(raw_observed_at, step_time);
    }
    if let Some(settle) = &mut context.settle
        && settle.outcome == TurnSettleOutcome::NativeWait
    {
        settle.at = step_time;
    }
    if let Some(limits) = &mut context.rate_limits {
        for window in &mut limits.windows {
            if window.observed_at == Some(raw_observed_at) {
                window.observed_at = Some(step_time);
            }
        }
    }
    if let Some(error) = &mut context.turn_error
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

fn open_ask_event_rank(event: CheckpointOpenAskEvent) -> u8 {
    match event {
        CheckpointOpenAskEvent::RetiredSubagentAskAnswered
        | CheckpointOpenAskEvent::RetiredErrorTurnEnd
        | CheckpointOpenAskEvent::RetiredResume => 4,
        CheckpointOpenAskEvent::RetiredOther => 3,
        CheckpointOpenAskEvent::KeptUnrelatedTool | CheckpointOpenAskEvent::KeptParkedTurnEnd => 2,
        CheckpointOpenAskEvent::KeptOther => 1,
        CheckpointOpenAskEvent::None => 0,
    }
}

fn is_tool_completion_event(event_name: Option<&str>) -> bool {
    let Some(name) = event_name else {
        return false;
    };
    matches!(
        name,
        "PostToolUse"
            | "PostToolUseFailure"
            | "post_tool_use"
            | "post_tool_use_failure"
            | "postToolUse"
            | "postToolUseFailure"
            | "tool_result"
            | "tool_end"
            | "post_tool_call"
            | "tool_after"
            | "tool_execution_end"
            | "ui_prompt_end"
            | "tool_approval_resolved"
    ) || name.starts_with("PostToolUse:")
}

fn is_placeholder_tool_key(agent: &AgentDefinition, key: &str) -> bool {
    agent.spec().kind == "deepseek" && matches!(key, "deepseek:tool_start" | "deepseek:tool_end")
}

fn is_resume_registered(
    agent: &AgentDefinition,
    origin: Option<SessionOrigin>,
    event_name: Option<&str>,
    hook_payload: Option<&serde_json::Value>,
) -> bool {
    if matches!(
        origin,
        Some(SessionOrigin::Forked | SessionOrigin::SideConversation)
    ) || event_name == Some("on_session_reset")
    {
        return false;
    }
    if agent.spec().kind == "pi" && event_name == Some("session_start") {
        return hook_payload
            .and_then(|payload| payload.get("reason"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|reason| reason.eq_ignore_ascii_case("resume"));
    }
    match hook_payload
        .and_then(|payload| payload.get("source"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("resume") => true,
        Some("load") => agent.spec().kind == "grok" && origin.is_none(),
        Some(_) | None => false,
    }
}

fn is_grok_user_interrupt(
    agent: &AgentDefinition,
    event_name: Option<&str>,
    hook_payload: Option<&serde_json::Value>,
) -> bool {
    agent.spec().kind == "grok"
        && event_name == Some("StopCancelled")
        && hook_payload
            .and_then(|payload| payload.get("reason"))
            .and_then(serde_json::Value::as_str)
            == Some("user_interrupt")
}

fn is_affirmative_child_turn_interrupted(
    agent: &AgentDefinition,
    signal: &LifecycleSignal,
    raw_was_subagent_stopped: bool,
    event_name: Option<&str>,
    hook_payload: Option<&serde_json::Value>,
) -> bool {
    match agent.spec().kind {
        "grok" => {
            (matches!(signal, LifecycleSignal::TurnInterrupted { .. })
                || (!raw_was_subagent_stopped
                    && matches!(signal, LifecycleSignal::SubagentStopped { .. })))
                && is_grok_user_interrupt(agent, event_name, hook_payload)
        }
        "deepseek" => {
            matches!(signal, LifecycleSignal::SubagentStopped { .. })
                && event_name == Some("subagent_end")
                && hook_payload
                    .and_then(|payload| payload.get("stop_reason"))
                    .and_then(serde_json::Value::as_str)
                    == Some("aborted")
        }
        "codex" => matches!(signal, LifecycleSignal::TurnInterrupted { .. }),
        "pi" => {
            matches!(
                signal,
                LifecycleSignal::TurnInterrupted { .. } | LifecycleSignal::SubagentStopped { .. }
            ) && hook_payload
                .and_then(|payload| payload.get("stop_reason"))
                .and_then(serde_json::Value::as_str)
                == Some("aborted")
        }
        _ => false,
    }
}

fn merge_hook_context_observation(
    agent: &AgentDefinition,
    obs: ContextObservation,
    step_time: Timestamp,
    context_records: &mut BTreeMap<(AgentKind, AgentSessionId), AgentContextRecord>,
) {
    let agent_id = obs.agent_id.clone();
    let key = (agent.spec().kind_id(), agent_id.clone());
    let record = context_records.entry(key).or_insert_with(|| {
        AgentContextRecord::new(
            agent.spec().kind,
            agent_id.as_str(),
            AgentContext::new(agent.spec().kind, step_time),
        )
    });
    record.merge_context_observation(agent.spec().kind, obs, step_time);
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
        let open_permission_since = state.settleable_permission_since();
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

fn resolve_checkpoint_tokens(
    checkpoint: &Checkpoint,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Result<Checkpoint, String> {
    let value = serde_json::to_value(checkpoint)
        .map_err(|err| format!("serializing checkpoint for token expansion: {err}"))?;
    let resolved = resolve_sample_tokens(&value, provider_home, fake_home, workspace);
    serde_json::from_value(resolved)
        .map_err(|err| format!("deserializing resolved checkpoint: {err}"))
}

fn restore_projected_tokens(
    projected: &CheckpointProjected,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Result<CheckpointProjected, String> {
    let value = serde_json::to_value(projected)
        .map_err(|err| format!("serializing projected checkpoint for token redaction: {err}"))?;
    let restored = restore_sample_tokens(&value, provider_home, fake_home, workspace);
    serde_json::from_value(restored)
        .map_err(|err| format!("deserializing redacted projected checkpoint: {err}"))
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
            .current_tool
            .as_ref()
            .is_none_or(|expected| projected.current_tool.as_ref() == Some(expected))
        && checkpoint
            .permission_tool
            .as_ref()
            .is_none_or(|expected| projected.permission_tool.as_ref() == Some(expected))
        && checkpoint
            .plan_body
            .as_ref()
            .is_none_or(|expected| projected.plan_body.as_ref() == Some(expected))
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
            .permission_mode
            .is_none_or(|expected| projected.permission_mode == Some(expected))
        && checkpoint
            .session_end_reason
            .is_none_or(|expected| projected.session_end_reason == Some(expected))
        && checkpoint
            .predecessor_end_reason
            .is_none_or(|expected| projected.predecessor_end_reason == Some(expected))
        && checkpoint
            .request_retry
            .is_none_or(|expected| projected.request_retry == Some(expected))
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
        && checkpoint
            .open_ask
            .as_ref()
            .is_none_or(|expected| projected.open_ask.as_ref() == Some(expected))
        && checkpoint
            .open_ask_event
            .is_none_or(|expected| projected.open_ask_event == Some(expected))
        && checkpoint
            .retired_ask_ordinal
            .is_none_or(|expected| projected.retired_ask_ordinal == Some(expected))
        && checkpoint.listed_asks.as_ref().is_none_or(|expected| {
            projected
                .listed_asks
                .as_deref()
                .is_some_and(|actual| listed_asks_match(expected, actual))
        })
        && checkpoint
            .ask_detail_present
            .is_none_or(|expected| projected.ask_detail_present == Some(expected))
        && checkpoint
            .extra_questions
            .is_none_or(|expected| projected.extra_questions == Some(expected))
        && checkpoint
            .queued_asks
            .as_ref()
            .is_none_or(|expected| projected.queued_asks.as_ref() == Some(expected))
        && checkpoint
            .recorded_answers
            .as_ref()
            .is_none_or(|expected| projected.recorded_answers.as_ref() == Some(expected))
        && checkpoint
            .permission_settled
            .is_none_or(|expected| projected.permission_settled == Some(expected))
        && checkpoint
            .folder_trust
            .as_ref()
            .is_none_or(|expected| &projected.folder_trust == expected)
        && checkpoint
            .hook_trust
            .as_ref()
            .is_none_or(|expected| &projected.hook_trust == expected)
        && checkpoint.sub_agents.as_ref().is_none_or(|expected| {
            projected
                .sub_agents
                .as_deref()
                .is_some_and(|actual| sub_agents_match(expected, actual))
        })
        && checkpoint
            .subagent_heading
            .is_none_or(|expected| projected.subagent_heading == Some(expected))
        && checkpoint
            .subagent_turn_dedup
            .is_none_or(|expected| projected.subagent_turn_dedup == Some(expected))
        && checkpoint
            .child_tool_calls
            .as_ref()
            .is_none_or(|expected| projected.child_tool_calls.as_ref() == Some(expected))
        && checkpoint
            .delegated_wait
            .as_ref()
            .is_none_or(|expected| projected.delegated_wait.as_ref() == Some(expected))
        && checkpoint
            .parent_left_parked
            .is_none_or(|expected| projected.parent_left_parked == Some(expected))
        && checkpoint
            .background_shells
            .as_ref()
            .is_none_or(|expected| projected.background_shells.as_ref() == Some(expected))
        && checkpoint
            .background_shell_removed_by_report
            .is_none_or(|expected| projected.background_shell_removed_by_report == Some(expected))
        && checkpoint
            .shown_scripts
            .as_ref()
            .is_none_or(|expected| projected.shown_scripts.as_ref() == Some(expected))
        && checkpoint
            .yielding_scripts
            .is_none_or(|expected| projected.yielding_scripts == Some(expected))
        && checkpoint
            .interrupted_native_children
            .as_ref()
            .is_none_or(|expected| projected.interrupted_native_children.as_ref() == Some(expected))
        && checkpoint
            .turn_interrupted
            .is_none_or(|expected| projected.turn_interrupted == Some(expected))
}

fn sub_agents_match(expected: &[CheckpointSubAgent], actual: &[CheckpointSubAgent]) -> bool {
    expected.len() == actual.len()
        && expected.iter().zip(actual).all(|(exp, act)| {
            exp.id == act.id
                && exp.provider_native == act.provider_native
                && exp.name == act.name
                && exp.status == act.status
                && exp
                    .outcome
                    .is_none_or(|outcome| act.outcome == Some(outcome))
                && exp.phase == act.phase
                && exp.compacting == act.compacting
                && exp.compaction_count == act.compaction_count
                && exp
                    .description
                    .as_ref()
                    .is_none_or(|desc| act.description.as_ref() == Some(desc))
                && exp
                    .model
                    .as_ref()
                    .is_none_or(|model| act.model.as_ref() == Some(model))
                && exp
                    .effort
                    .as_ref()
                    .is_none_or(|effort| act.effort.as_ref() == Some(effort))
                && exp.tokens.is_none_or(|tokens| act.tokens == Some(tokens))
                && exp
                    .cost_micro_usd
                    .is_none_or(|cost| act.cost_micro_usd == Some(cost))
                && exp
                    .last_activity_offset_ms
                    .is_none_or(|offset| act.last_activity_offset_ms == Some(offset))
        })
}

fn listed_asks_match(expected: &[CheckpointListedAsk], actual: &[CheckpointListedAsk]) -> bool {
    expected.len() == actual.len()
        && expected.iter().zip(actual).all(|(exp, act)| {
            exp.owner == act.owner
                && exp.ordinal == act.ordinal
                && exp.kind == act.kind
                && exp.delivery == act.delivery
                && exp.detail == act.detail
                && exp
                    .context
                    .as_ref()
                    .is_none_or(|context| act.context.as_ref() == Some(context))
                && exp
                    .questions
                    .as_ref()
                    .is_none_or(|questions| act.questions.as_ref() == Some(questions))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::context::reading::{ContextReading, Occupancy, OccupancyMeasure};
    use crate::agents::context::{AgentRateLimits, AgentTokenUsage, RateLimitWindow, TurnSettle};

    #[test]
    fn normalize_agent_context_remaps_observation_clocks_and_keeps_transcript_instants() {
        let raw_observed_at: Timestamp = "2026-06-01T10:00:00Z".parse().unwrap();
        let transcript_at: Timestamp = "2026-06-01T09:55:00Z".parse().unwrap();
        let step_time: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
        let refill_offset = jiff::SignedDuration::from_secs(300);

        let mut observed = AgentContext::new("claude", raw_observed_at);
        observed.tokens = Some(AgentTokenUsage::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(100),
                OccupancyMeasure::CallInput,
                raw_observed_at,
            ),
        ));
        observed.settle = Some(TurnSettle::new(
            raw_observed_at,
            TurnSettleOutcome::NativeWait,
        ));
        observed.rate_limits = Some(AgentRateLimits {
            windows: vec![
                RateLimitWindow {
                    observed_at: Some(raw_observed_at),
                    ..Default::default()
                },
                RateLimitWindow {
                    observed_at: Some(transcript_at),
                    ..Default::default()
                },
            ],
        });
        observed.turn_error = Some(AgentTurnError {
            at: raw_observed_at,
            refill_at: Some(raw_observed_at.checked_add(refill_offset).unwrap()),
            ..Default::default()
        });

        normalize_agent_context(&mut observed, step_time);

        assert_eq!(observed.observed_at, step_time);
        assert_eq!(
            observed
                .tokens
                .as_ref()
                .unwrap()
                .reading()
                .unwrap()
                .observed_at(),
            step_time
        );
        assert_eq!(observed.settle.unwrap().at, step_time);
        let windows = &observed.rate_limits.as_ref().unwrap().windows;
        assert_eq!(windows[0].observed_at, Some(step_time));
        assert_eq!(windows[1].observed_at, Some(transcript_at));
        let error = observed.turn_error.as_ref().unwrap();
        assert_eq!(error.at, step_time);
        assert_eq!(
            error.refill_at,
            Some(step_time.checked_add(refill_offset).unwrap())
        );

        let mut transcript_origin = AgentContext::new("claude", raw_observed_at);
        transcript_origin.tokens = Some(AgentTokenUsage::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(100),
                OccupancyMeasure::CallInput,
                transcript_at,
            ),
        ));
        transcript_origin.settle =
            Some(TurnSettle::new(transcript_at, TurnSettleOutcome::Complete));
        transcript_origin.turn_error = Some(AgentTurnError {
            at: transcript_at,
            refill_at: Some(transcript_at.checked_add(refill_offset).unwrap()),
            ..Default::default()
        });

        normalize_agent_context(&mut transcript_origin, step_time);

        assert_eq!(transcript_origin.observed_at, step_time);
        assert_eq!(
            transcript_origin
                .tokens
                .as_ref()
                .unwrap()
                .reading()
                .unwrap()
                .observed_at(),
            transcript_at
        );
        assert_eq!(transcript_origin.settle.unwrap().at, transcript_at);
        let error = transcript_origin.turn_error.as_ref().unwrap();
        assert_eq!(error.at, transcript_at);
        assert_eq!(
            error.refill_at,
            Some(transcript_at.checked_add(refill_offset).unwrap())
        );

        let mut native_wait_other_instant = AgentContext::new("claude", raw_observed_at);
        native_wait_other_instant.settle = Some(TurnSettle::new(
            transcript_at,
            TurnSettleOutcome::NativeWait,
        ));

        normalize_agent_context(&mut native_wait_other_instant, step_time);

        assert_eq!(native_wait_other_instant.settle.unwrap().at, step_time);
    }
}
