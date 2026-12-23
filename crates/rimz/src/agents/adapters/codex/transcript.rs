//! Codex rollout transcript read path for local context refresh.
//!
//! This module locates session JSONL files, reads bounded tails, folds token usage, and enriches
//! context/cost fields without touching the live app-server. Costs use the shared cached price
//! book, so refreshed prices heal post-release models.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{LazyLock, Mutex};

use jiff::Timestamp;
use serde_json::Value;

use super::install::{codex_config_path, read_existing_table};
use super::local_sessions::find_session_transcript;
#[cfg(test)]
use super::local_sessions::with_test_path;
use super::rollout::{
    CodexRolloutHeader, CodexTaskComplete, RolloutKind, RolloutRecord, decode_line,
    read_rollout_header,
};
use super::session_index;
use super::spend::{live_fast_mode, live_fold_needs_token_counter_backfill, resume_live_fold};
use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy};
use crate::agents::context::{
    AgentCost, AgentTokenUsage, AgentTurnError, ModelContextLimits, PermissionSettle,
    TurnErrorClass, TurnSettle, TurnSettleOutcome, cap_turn_error_label,
};
use crate::agents::pricing;
use crate::agents::{
    FieldPatch, LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx, LocalSpendFold,
    LocalTokenPatch, ProviderCapacity, SessionOrigin, TranscriptStat, non_empty_trimmed,
    optional_payload_string, read_transcript_tail,
};
use crate::ids::AgentSessionId;

pub(super) fn refresh_local_context_under(
    ctx: &LocalContextRefreshCtx<'_>,
    codex_home: Option<&Path>,
) -> Option<LocalContextRefresh> {
    let mut refresh = refresh_transcript_context(ctx);
    let session_name = codex_home
        .and_then(|home| session_index::session_name_under(home, ctx.agent_id))
        .filter(|name| Some(name.as_str()) != ctx.prior_session_name);
    let model = refresh
        .as_ref()
        .and_then(|refresh| match &refresh.context.model_id {
            FieldPatch::Set(model) => Some(model.as_str()),
            _ => None,
        })
        .or(ctx.model_hint);
    let catalog_path = codex_home.map(|home| home.join("models_cache.json"));
    let config_path = configured_config_path(ctx.login_env);
    let limits_key = model.map(
        |model| crate::agents::context::record::ModelContextLimitsKey {
            model: model.to_owned(),
            catalog: catalog_path.as_deref().and_then(TranscriptStat::from_path),
            config: config_path.as_deref().and_then(TranscriptStat::from_path),
        },
    );
    let limits_changed = limits_key
        .as_ref()
        .is_some_and(|key| Some(key) != ctx.prior_model_context_limits_key);
    if refresh.is_none() && session_name.is_none() && !limits_changed {
        return None;
    }
    let enriched = refresh.get_or_insert_with(|| LocalContextRefresh {
        transcript_path: ctx.prior_transcript_path.map(str::to_owned),
        transcript_stat: ctx.prior_transcript_stat.copied(),
        ..LocalContextRefresh::default()
    });
    if let Some(session_name) = session_name {
        enriched.context.session_name = FieldPatch::Set(session_name);
    }
    if let Some(key) = limits_key.as_ref().filter(|_| limits_changed) {
        enriched.context.model_context_limits = FieldPatch::Set(model_context_limits(
            &key.model,
            catalog_path.as_deref(),
            config_path.as_deref(),
        ));
    }
    enriched.model_context_limits_key =
        limits_key.or_else(|| ctx.prior_model_context_limits_key.cloned());
    refresh
}

/// Refresh Codex's local transcript-derived context for one session, skipping the
/// tail read when the stat and fold are current and no permission needs proof.
/// When the stat is unchanged and only an unpriced live fold needs repricing under
/// a new price book, skips the tail scan and patches only `cost` and `spend_fold`.
///
/// Any condition that lets a refresh past the unchanged-stat gate must return `None`
/// when its read finds nothing new (every `Some` stamps `observed_at` and wakes the
/// sidebar) and build from `LocalContextPatch::default()` without rescanning an
/// unchanged tail, leaving untouched fields `Keep`.
pub(super) fn refresh_transcript_context(
    ctx: &LocalContextRefreshCtx<'_>,
) -> Option<LocalContextRefresh> {
    let mut path = ctx.current_transcript_path.map(PathBuf::from);
    let mut stat = path.as_deref().and_then(TranscriptStat::from_path);
    if stat.is_none() && ctx.prior_transcript_path != ctx.current_transcript_path {
        path = ctx.prior_transcript_path.map(PathBuf::from);
        stat = path.as_deref().and_then(TranscriptStat::from_path);
    }
    if stat.is_none() {
        path = find_session_transcript(ctx.agent_id, ctx.login_env);
        stat = path.as_deref().and_then(TranscriptStat::from_path);
    }
    let path = path?;
    let stat = stat?;
    let same_transcript = ctx.prior_transcript_path.map(Path::new) == Some(path.as_path());
    let prior_spend_fold = same_transcript.then_some(ctx.prior_spend_fold).flatten();
    let needs_token_counter_backfill =
        prior_spend_fold.is_some_and(live_fold_needs_token_counter_backfill);
    let needs_permission_proof = ctx.open_permission_since.is_some_and(|since| {
        !ctx.prior_permission_settle
            .is_some_and(|proof| proof.answers(since))
    });
    let mut cached_pricing = None;
    let stat_unchanged = same_transcript
        && ctx
            .prior_transcript_stat
            .is_some_and(|prior| *prior == stat)
        && !needs_token_counter_backfill;
    let needs_reprice =
        if stat_unchanged && prior_spend_fold.is_some_and(LocalSpendFold::has_unpriced) {
            let pricing = cached_pricing.get_or_insert_with(|| {
                pricing::cached_book_with_fingerprint(ctx.shared_pricing_cache_path)
            });
            prior_spend_fold.is_some_and(|fold| fold.needs_reprice(pricing.1.as_deref()))
        } else {
            false
        };
    if stat_unchanged && !needs_reprice && !needs_permission_proof {
        return None;
    }

    let (tail, permission_settle) = if stat_unchanged && !needs_permission_proof {
        (None, None)
    } else {
        let tail = read_transcript_tail(&path);
        let permission_settle = ctx
            .open_permission_since
            .and_then(|since| permission_settle_from_tail(tail.as_deref()?, since));
        (tail, permission_settle)
    };
    // On an unchanged rollout with no settle to publish, a reprice is the only work left: it
    // patches the cost and the fold and leaves every tail-derived field as stored.
    let reprice_only = stat_unchanged && permission_settle.is_none();
    if reprice_only && !needs_reprice {
        return None;
    }
    let (prices, book_fingerprint) = cached_pricing
        .unwrap_or_else(|| pricing::cached_book_with_fingerprint(ctx.shared_pricing_cache_path));
    let (spend_fold, spend_read_error) = resume_live_fold(
        &path,
        prior_spend_fold,
        stat.len,
        &prices,
        book_fingerprint.as_deref(),
    );
    if reprice_only {
        if spend_read_error {
            return None;
        }
        return Some(LocalContextRefresh {
            context: LocalContextPatch {
                cost: live_cost_patch(&spend_fold),
                ..LocalContextPatch::default()
            },
            transcript_path: Some(path.to_string_lossy().into_owned()),
            transcript_stat: Some(stat),
            spend_fold: FieldPatch::Set(spend_fold),
            model_context_limits_key: None,
        });
    }
    let scan = tail
        .as_deref()
        .map(|tail| scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome))
        .unwrap_or_default();
    let (settle, turn_error) = if tail.is_none() {
        (FieldPatch::Keep, FieldPatch::Keep)
    } else {
        match scan.outcome {
            Some(RestingTurnOutcome::Complete(at)) => (
                FieldPatch::Set(TurnSettle::new(at, TurnSettleOutcome::Complete)),
                FieldPatch::Clear,
            ),
            Some(RestingTurnOutcome::PlanProposed(plan)) => (
                FieldPatch::Set(TurnSettle::new(plan.at, TurnSettleOutcome::PlanProposed)),
                FieldPatch::Clear,
            ),
            Some(RestingTurnOutcome::Interrupted(at)) => (
                FieldPatch::Set(TurnSettle::new(at, TurnSettleOutcome::Interrupted)),
                FieldPatch::Clear,
            ),
            Some(RestingTurnOutcome::Died(error)) => (FieldPatch::Clear, FieldPatch::Set(error)),
            None => (FieldPatch::Clear, FieldPatch::Clear),
        }
    };
    let (tokens, model_id) = transcript_enrichment(&scan.usage, ctx.model_hint, ctx.login_env);
    let (fast, cost, spend_fold) = if spend_read_error {
        (
            FieldPatch::Keep,
            FieldPatch::Keep,
            if same_transcript {
                FieldPatch::Keep
            } else {
                FieldPatch::Set(LocalSpendFold::default())
            },
        )
    } else {
        (
            live_fast_mode(&spend_fold).map_or(FieldPatch::Keep, FieldPatch::Set),
            live_cost_patch(&spend_fold),
            FieldPatch::Set(spend_fold),
        )
    };
    Some(LocalContextRefresh {
        context: LocalContextPatch {
            model_id: model_id.map_or(FieldPatch::Keep, FieldPatch::Set),
            effort: scan.usage.effort.map_or(FieldPatch::Keep, FieldPatch::Set),
            fast,
            tokens: LocalTokenPatch::PreserveEstablished(tokens),
            cost,
            turn_error,
            settle,
            permission_settle: permission_settle.map_or(FieldPatch::Keep, FieldPatch::Set),
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some(path.to_string_lossy().into_owned()),
        transcript_stat: (tail.is_some() && !spend_read_error).then_some(stat),
        spend_fold,
        model_context_limits_key: None,
    })
}

/// The card's cost from the live fold. A fold that totals nothing keeps the stored figure.
fn live_cost_patch(fold: &LocalSpendFold) -> FieldPatch<AgentCost> {
    if fold.total_usd > 0.0 {
        FieldPatch::Set(AgentCost {
            total_cost_usd: Some(fold.total_usd),
            ..AgentCost::default()
        })
    } else {
        FieldPatch::Keep
    }
}

fn permission_settle_from_tail(text: &str, since: Timestamp) -> Option<PermissionSettle> {
    let records: Vec<_> = text
        .lines()
        .filter_map(|line| decode_line(line.as_bytes()).map(|record| (line, record)))
        .collect();
    let (index, (line, _)) = records.iter().enumerate().rfind(|(_, (_, record))| {
        matches!(record.kind, RolloutKind::ToolCall(_))
            && record.event_timestamp().is_some_and(|at| at <= since)
    })?;
    let asking = response_payload(line)?;
    let original_id = asking.get("call_id")?.as_str()?;
    let mut cell = match (asking.get("type")?.as_str()?, asking.get("name")?.as_str()?) {
        ("custom_tool_call", "exec") => None,
        ("function_call", "wait") => Some(wait_cell_id(&asking)?),
        _ => return None,
    };
    let mut calls = HashSet::from([original_id.to_owned()]);
    for (line, record) in &records[index + 1..] {
        let Some(item) = response_payload(line) else {
            continue;
        };
        let Some(call_id) = item.get("call_id").and_then(Value::as_str) else {
            continue;
        };
        if item.get("type").and_then(Value::as_str) == Some("function_call")
            && item.get("name").and_then(Value::as_str) == Some("wait")
            && cell.is_some()
            && wait_cell_id(&item) == cell
        {
            calls.insert(call_id.to_owned());
            continue;
        }
        if !matches!(
            item.get("type").and_then(Value::as_str),
            Some("custom_tool_call_output" | "function_call_output")
        ) || !calls.contains(call_id)
        {
            continue;
        }
        let Some(status) = item.get("output").and_then(code_mode_status) else {
            continue;
        };
        if let Some(id) = status.strip_prefix("Script running with cell ID ") {
            if call_id == original_id && !id.is_empty() {
                cell = Some(id.to_owned());
            }
            continue;
        }
        if matches!(
            status,
            "Script completed" | "Script failed" | "Script terminated"
        ) && let Some(at) = record.event_timestamp().filter(|at| *at > since)
        {
            return Some(PermissionSettle {
                ask_since: since,
                at,
            });
        }
    }
    None
}

fn response_payload(line: &str) -> Option<Value> {
    let record: Value = serde_json::from_str(line).ok()?;
    (record.get("type")?.as_str()? == "response_item")
        .then(|| record.get("payload").cloned())
        .flatten()
}

fn wait_cell_id(item: &Value) -> Option<String> {
    let arguments: Value = serde_json::from_str(item.get("arguments")?.as_str()?).ok()?;
    arguments
        .get("cell_id")?
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn code_mode_status(output: &Value) -> Option<&str> {
    let text = match output {
        Value::String(text) => text.as_str(),
        Value::Array(items) => {
            let first = items.first()?;
            if first.get("type")?.as_str()? != "input_text" {
                return None;
            }
            first.get("text")?.as_str()?
        }
        _ => return None,
    };
    let mut lines = text.lines();
    let status = lines.next()?;
    if !lines.next()?.starts_with("Wall time ") || lines.next()? != "Output:" {
        return None;
    }
    Some(status)
}

fn codex_transcript_path(payload: &Value, login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    optional_payload_string(payload, &["transcript_path"])
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            optional_payload_string(payload, &["session_id"])
                .and_then(|id| find_session_transcript(&id, login_env))
        })
}

struct CodexChildTranscript {
    path: PathBuf,
    validated_header: Option<CodexRolloutHeader>,
}

fn codex_child_transcript_path(
    payload: &Value,
    child_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<CodexChildTranscript> {
    optional_payload_string(payload, &["agent_transcript_path"])
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .map(|path| CodexChildTranscript {
            path,
            validated_header: None,
        })
        .or_else(|| {
            let path = optional_payload_string(payload, &["transcript_path"])
                .map(PathBuf::from)
                .filter(|path| path.is_file())?;
            let header = read_rollout_header(&path)?;
            (header.session_id.as_deref() == Some(child_id)).then_some(CodexChildTranscript {
                path,
                validated_header: Some(header),
            })
        })
        .or_else(|| {
            find_session_transcript(child_id, login_env).map(|path| CodexChildTranscript {
                path,
                validated_header: None,
            })
        })
}

pub(super) struct CodexTranscriptObservation {
    pub(super) path: Option<PathBuf>,
    pub(super) header: Option<CodexRolloutHeader>,
    pub(super) usage: TranscriptUsage,
    pub(super) turn_error: Option<AgentTurnError>,
    pub(super) plan_proposed: Option<PlanProposal>,
    pub(super) child_outcome: Option<crate::agents::SubagentOutcome>,
}

pub(super) fn codex_transcript_observation(
    payload: &Value,
    child_id: Option<&str>,
    need: TranscriptScanNeed<'_>,
    login_env: &BTreeMap<String, String>,
) -> CodexTranscriptObservation {
    let (path, validated_header) = match child_id {
        Some(child_id) => codex_child_transcript_path(payload, child_id, login_env)
            .map(|transcript| (Some(transcript.path), transcript.validated_header))
            .unwrap_or_default(),
        None => (codex_transcript_path(payload, login_env), None),
    };
    let header = child_id.and_then(|child_id| {
        let header = validated_header.or_else(|| path.as_deref().and_then(read_rollout_header))?;
        (header.session_id.as_deref() == Some(child_id)).then_some(header)
    });
    let tail = path.as_deref().and_then(read_transcript_tail);
    let scan = tail
        .as_deref()
        .map(|tail| scan_transcript_tail(tail, need))
        .unwrap_or_default();
    let (child_outcome, plan_proposed) = match scan.outcome {
        Some(RestingTurnOutcome::Interrupted(_)) => {
            (Some(crate::agents::SubagentOutcome::Cancelled), None)
        }
        Some(RestingTurnOutcome::Complete(_)) => {
            (Some(crate::agents::SubagentOutcome::Succeeded), None)
        }
        Some(RestingTurnOutcome::PlanProposed(plan)) => {
            (Some(crate::agents::SubagentOutcome::Succeeded), Some(plan))
        }
        Some(RestingTurnOutcome::Died(_)) | None => (None, None),
    };
    CodexTranscriptObservation {
        path,
        header,
        usage: scan.usage,
        turn_error: scan.raw_error,
        plan_proposed,
        child_outcome,
    }
}

/// Read a session's origin and fork predecessor from the first rollout line.
/// `None` means unknown: the rollout was absent, unreadable, malformed, did not
/// start with `session_meta`, or named a different session id than
/// `session_id`, so callers keep every session.
pub(super) fn session_lineage(
    transcript_path: Option<&Path>,
    session_id: &str,
    login_env: &std::collections::BTreeMap<String, String>,
) -> Option<(SessionOrigin, Option<AgentSessionId>)> {
    let matches_session = |header: &super::rollout::CodexRolloutHeader| {
        session_id.is_empty() || header.session_id.as_deref() == Some(session_id)
    };
    let header = transcript_path
        .and_then(read_rollout_header)
        .filter(matches_session)
        .or_else(|| {
            read_rollout_header(&find_session_transcript(session_id, login_env)?)
                .filter(matches_session)
        })?;
    let forked_from = header.forked_from_id.map(AgentSessionId::from);
    let origin = if forked_from.is_some() {
        SessionOrigin::Forked
    } else {
        SessionOrigin::Fresh
    };
    Some((origin, forked_from))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TranscriptReading {
    Call(CallSplit, Option<Timestamp>),
    PostCompactionEstimate(u64, Option<Timestamp>),
    Cleared(Option<Timestamp>),
}

/// Context-window usage derived from a Codex rollout tail.
#[derive(Default)]
pub(super) struct TranscriptUsage {
    /// The newest nonzero `model_context_window` reported by `task_started`
    /// or `token_count` in the rollout tail, used for the card's window label.
    pub(super) context_window: Option<u64>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) reading: Option<TranscriptReading>,
}

pub(super) enum CodexReading {
    Reading(ContextReading),
    Cleared(Timestamp),
    None,
}

pub(super) fn transcript_enrichment(
    usage: &TranscriptUsage,
    model_hint: Option<&str>,
    login_env: &std::collections::BTreeMap<String, String>,
) -> (Option<AgentTokenUsage>, Option<String>) {
    let tokens = match usage.reading_update(Timestamp::now()) {
        CodexReading::Reading(reading) => {
            Some(AgentTokenUsage::from_reading(reading).with_context_window(usage.context_window))
        }
        CodexReading::Cleared(at) => {
            Some(AgentTokenUsage::cleared(at).with_context_window(usage.context_window))
        }
        CodexReading::None => None,
    };
    let model_id = model_hint
        .filter(|model| !model.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| usage.model.clone())
        .or_else(|| configured_identity(login_env).0);
    (tokens, model_id)
}

pub(super) fn payload_reasoning_effort(payload: &Value) -> Option<String> {
    optional_payload_string(
        payload,
        &["model_reasoning_effort", "reasoning_effort", "effort"],
    )
}

pub(super) fn configured_identity(
    login_env: &std::collections::BTreeMap<String, String>,
) -> (Option<String>, Option<String>) {
    let Some(table) =
        configured_config_path(login_env).and_then(|path| read_existing_table(&path).ok())
    else {
        return (None, None);
    };
    let read = |key| {
        table
            .get(key)?
            .as_str()
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
    };
    (read("model"), read("model_reasoning_effort"))
}

#[cfg(not(test))]
pub(super) fn configured_config_path(
    login_env: &std::collections::BTreeMap<String, String>,
) -> Option<PathBuf> {
    codex_config_path(login_env).ok()
}

#[cfg(test)]
pub(super) fn configured_config_path(
    login_env: &std::collections::BTreeMap<String, String>,
) -> Option<PathBuf> {
    if let Some(path) = TEST_CODEX_CONFIG
        .lock()
        .expect("test config mutex is not poisoned")
        .clone()
    {
        return Some(path);
    }
    let has_override = ["RIMZ_CODEX_CONFIG", "CODEX_HOME"]
        .into_iter()
        .any(|key| login_env.get(key).is_some_and(|value| !value.is_empty()));
    has_override.then(|| codex_config_path(login_env).ok())?
}

#[cfg(test)]
static TEST_CODEX_CONFIG: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
pub(super) fn with_codex_config_path<T>(path: &Path, f: impl FnOnce() -> T) -> T {
    with_test_path(&TEST_CODEX_CONFIG, path, f)
}

pub(super) fn model_context_limits(
    model: &str,
    catalog_path: Option<&Path>,
    config_path: Option<&Path>,
) -> ModelContextLimits {
    let catalog = catalog_path
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let entry = catalog
        .as_ref()
        .and_then(|catalog| catalog.get("models"))
        .and_then(Value::as_array)
        .and_then(|models| {
            models
                .iter()
                .find(|entry| entry["slug"].as_str() == Some(model))
        });
    let configured_limit = config_path
        .and_then(|path| read_existing_table(path).ok())
        .and_then(|root| root.get("model_auto_compact_token_limit")?.as_integer())
        .and_then(|limit| u64::try_from(limit).ok());
    ModelContextLimits {
        model: model.to_owned(),
        max_window: entry.and_then(|entry| entry["max_context_window"].as_u64()),
        usable_percent: entry.and_then(|entry| entry["effective_context_window_percent"].as_u64()),
        own_compact_limit: configured_limit
            .or_else(|| entry.and_then(|entry| entry["auto_compact_token_limit"].as_u64())),
    }
}

impl TranscriptUsage {
    pub(super) fn reading_update(&self, fallback_at: Timestamp) -> CodexReading {
        match self.reading {
            Some(TranscriptReading::Call(call, at)) => {
                CodexReading::Reading(ContextReading::from_call(call, at.unwrap_or(fallback_at)))
            }
            Some(TranscriptReading::PostCompactionEstimate(tokens, at)) => {
                CodexReading::Reading(ContextReading::post_compaction_estimate(
                    Occupancy::tokens(tokens),
                    at.unwrap_or(fallback_at),
                ))
            }
            Some(TranscriptReading::Cleared(at)) => {
                CodexReading::Cleared(at.unwrap_or(fallback_at))
            }
            None => CodexReading::None,
        }
    }
}

/// Derive context-window usage from the tail of a Codex rollout JSONL. Codex
/// emits `task_started` with the window at turn start and `token_count` with
/// `last_token_usage` (gauge) and the window after each model call. This reads
/// a bounded tail and takes the newest usage and reported window independently.
/// Best-effort: any IO or parse failure yields empty fields (enrichment, never
/// correctness). Test-only: the refresh path reads the tail once for usage and
/// turn-completion together.
#[cfg(test)]
pub(super) fn usage_from_transcript(path: &Path) -> TranscriptUsage {
    let Some(tail) = read_transcript_tail(path) else {
        return TranscriptUsage::default();
    };
    scan_transcript_tail(&tail, TranscriptScanNeed::UsageOnly).usage
}

const MESSAGELESS_TASK_COMPLETE_LABEL: &str = "turn ended with no final message";

pub(super) enum RestingTurnOutcome {
    Complete(Timestamp),
    PlanProposed(PlanProposal),
    Interrupted(Timestamp),
    Died(AgentTurnError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlanProposal {
    pub(super) text: String,
    pub(super) at: Timestamp,
}

/// Detect a completed Codex planning turn resting on the client-side
/// "Implement this plan?" selector. The authoritative evidence is a clean
/// `task_complete` and a same-turn `item_completed` whose item is a non-empty
/// `Plan`; `update_plan` tool calls use a different record shape and cannot
/// match. Records after the completion clear the marker through the same live
/// vocabulary as the other resting-turn detectors.
#[cfg(test)]
pub(super) fn detect_plan_proposed(tail: &str) -> Option<PlanProposal> {
    match scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).outcome {
        Some(RestingTurnOutcome::PlanProposed(plan)) => Some(plan),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn detect_turn_error(tail: &str) -> Option<AgentTurnError> {
    scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).raw_error
}

#[cfg(test)]
fn detect_resting_turn_outcome(tail: &str) -> Option<RestingTurnOutcome> {
    scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).outcome
}

fn completed_turn_fallback(task: &CodexTaskComplete<'_>, at: Timestamp) -> RestingTurnOutcome {
    if task_complete_has_final_message(task) {
        RestingTurnOutcome::Complete(at)
    } else {
        RestingTurnOutcome::Died(messageless_task_complete(at))
    }
}

fn plan_proposal_from_record(
    record: &RolloutRecord<'_>,
    turn_id: &str,
    completed_at: Option<Timestamp>,
) -> Option<PlanProposal> {
    let RolloutKind::ItemCompleted(item) = &record.kind else {
        return None;
    };
    if item.turn_id.as_deref() != Some(turn_id) {
        return None;
    }
    let text = item.plan_text.as_deref().and_then(non_empty_trimmed)?;
    let at = completed_at.or_else(|| record.event_timestamp())?;
    Some(PlanProposal { text, at })
}

fn terminal_outcome_from_record(record: &RolloutRecord<'_>) -> Option<Option<RestingTurnOutcome>> {
    if record.proves_recovery() {
        return Some(None);
    }
    if let Some(error) = turn_error_from_record(record) {
        return Some(Some(RestingTurnOutcome::Died(error)));
    }
    match &record.kind {
        RolloutKind::TurnAborted => Some(
            record
                .event_timestamp()
                .map(RestingTurnOutcome::Interrupted),
        ),
        RolloutKind::TaskComplete(task) if !task.error_field_present => Some(
            record
                .event_timestamp()
                .map(|at| completed_turn_fallback(task, at)),
        ),
        RolloutKind::TaskComplete(_) => Some(None),
        _ => None,
    }
}

/// Detect a cleanly-completed Codex turn from the rollout tail. Codex closes a
/// turn — including a `/review` turn that runs in review mode and fires no
/// `Stop` hook — with an `event_msg`/`task_complete` payload. Returns that
/// record's timestamp only when the session is at rest on a no-error completion
/// whose `last_agent_message` is a non-empty string. A later
/// `user_message`/`task_started` (a fresh turn already underway), an errored
/// `task_complete` (owned by [`detect_turn_error`]), an ambiguous empty `error`
/// (`null`/`false`/`""`/`{}`), or a message-less clean-looking completion yields
/// `None`. The display-only success sibling of [`detect_turn_error`]; the
/// projection compares the timestamp against the row's `last_activity`, so a
/// stale completion never reclassifies fresh work.
#[cfg(test)]
pub(super) fn detect_turn_complete(tail: &str) -> Option<Timestamp> {
    match detect_resting_turn_outcome(tail) {
        Some(RestingTurnOutcome::Complete(at)) => Some(at),
        _ => None,
    }
}

/// Detect a turn interrupted without a `Stop` hook from a resting rollout tail.
/// Codex writes `event_msg`/`turn_aborted` for Esc and `/clear` of a running
/// turn. Any abort reason counts when no error is present; an errored abort is
/// a turn death. A later live record clears the resting marker.
#[cfg(test)]
pub(super) fn detect_turn_interrupted(tail: &str) -> Option<Timestamp> {
    match detect_resting_turn_outcome(tail) {
        Some(RestingTurnOutcome::Interrupted(at)) => Some(at),
        _ => None,
    }
}

pub(super) fn turn_death_needs_pane_confirmation(error: &AgentTurnError) -> bool {
    error.class == TurnErrorClass::Unknown
        && error.label.as_deref() == Some(MESSAGELESS_TASK_COMPLETE_LABEL)
}

pub(super) fn refine_turn_death_from_frame(error: &mut AgentTurnError, frame: &str) {
    if !turn_death_needs_pane_confirmation(error) {
        return;
    }
    let Some(warning) = death_warning_from_frame_scan(frame) else {
        return;
    };
    error.label = Some(warning.label);
    error.class = warning.class;
}

/// Infer a generic messageless Codex turn death from the fused account budget
/// when pane text cannot prove it. [`ProviderCapacity::latest_spent_window_reset`]
/// is the same clock `resume_park` arms against, so the inferred pause class and
/// auto-resume deadline cannot disagree.
pub(super) fn infer_turn_death_from_spent_window(
    error: &mut AgentTurnError,
    capacity: Option<&ProviderCapacity>,
    now: Timestamp,
) {
    if !turn_death_needs_pane_confirmation(error) {
        return;
    }
    if capacity
        .and_then(|capacity| capacity.latest_spent_window_reset(now))
        .is_some()
    {
        error.class = TurnErrorClass::PausedRateLimit;
        error.label = Some("usage limit inferred (rate-limit window spent)".to_owned());
    }
}

#[cfg(test)]
pub(super) fn death_warning_from_frame(frame: &str) -> Option<String> {
    death_warning_from_frame_scan(frame).map(|warning| warning.label)
}

struct DeathWarning {
    label: String,
    class: TurnErrorClass,
}

fn death_warning_from_frame_scan(frame: &str) -> Option<DeathWarning> {
    let lines: Vec<&str> = frame.lines().collect();
    let prompt_idx = lines.iter().rposition(|line| is_codex_input_prompt(line));
    let search_len = prompt_idx.unwrap_or(lines.len());
    for idx in (0..search_len).rev() {
        let line = trim_frame_line(lines[idx]);
        let banner = line.starts_with('⚠');
        if line.is_empty() || is_codex_input_prompt_text(line) {
            continue;
        }
        let class = TurnErrorClass::classify_label(Some(line));
        if !banner && !class.is_limit() {
            continue;
        }
        let anchor = trim_banner_ornaments(line);
        let mut block = vec![anchor];
        for continuation in &lines[idx + 1..search_len] {
            let continuation = trim_frame_line(continuation);
            if continuation.is_empty()
                || is_codex_input_prompt_text(continuation)
                || continuation
                    .chars()
                    .next()
                    .is_some_and(|ch| !ch.is_alphanumeric())
            {
                break;
            }
            block.push(continuation);
        }
        let label = cap_turn_error_label(&block.join(" "))?;
        return Some(DeathWarning { label, class });
    }
    None
}

fn task_complete_has_final_message(task: &CodexTaskComplete<'_>) -> bool {
    task.last_agent_message
        .as_deref()
        .is_some_and(|message| !message.trim().is_empty())
}

fn messageless_task_complete(at: Timestamp) -> AgentTurnError {
    AgentTurnError {
        ended_turn: true,
        ..AgentTurnError::classified(
            at,
            Some(MESSAGELESS_TASK_COMPLETE_LABEL.to_owned()),
            Some(TurnErrorClass::Unknown),
        )
    }
}

fn turn_error_from_record(record: &RolloutRecord<'_>) -> Option<AgentTurnError> {
    let error = record.error.as_ref()?;
    let at = record.event_timestamp()?;
    let verdict = error
        .kinds
        .iter()
        .find_map(|kind| class_from_codex_error_kind(kind));
    Some(AgentTurnError {
        ended_turn: matches!(
            record.kind,
            RolloutKind::TaskComplete(_) | RolloutKind::TurnAborted
        ),
        ..AgentTurnError::classified(
            at,
            error.label.as_deref().and_then(cap_turn_error_label),
            verdict,
        )
    })
}

fn trim_frame_line(line: &str) -> &str {
    let mut text = line.trim();
    if let Some(stripped) = text.strip_prefix('│') {
        text = stripped.trim_start();
    }
    if let Some(stripped) = text.strip_suffix('│') {
        text = stripped.trim_end();
    }
    text
}

fn trim_banner_ornaments(line: &str) -> &str {
    line.trim_start_matches(|ch: char| !ch.is_alphanumeric())
        .trim_start()
}

fn is_codex_input_prompt(line: &str) -> bool {
    is_codex_input_prompt_text(trim_frame_line(line))
}

fn is_codex_input_prompt_text(text: &str) -> bool {
    text.starts_with('›')
}

/// Map Codex's error-kind vocabulary to a display class. The app-server schema
/// names kinds in camelCase and the rollout writes the same vocabulary in
/// snake_case, so both fold to one key. Upstream's `other` catch-all carries no
/// verdict and falls through to the label, where a 503 or capacity message can
/// still identify itself.
fn class_from_codex_error_kind(kind: &str) -> Option<TurnErrorClass> {
    let key: String = kind
        .chars()
        .filter(|c| *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match key.as_str() {
        "usagelimitexceeded" | "ratelimitexceeded" => Some(TurnErrorClass::PausedRateLimit),
        "serveroverloaded" | "internalservererror" | "flexunavailable" => {
            Some(TurnErrorClass::PausedOverloaded)
        }
        "contextwindowexceeded"
        | "unauthorized"
        | "badrequest"
        | "sandboxerror"
        | "cyberpolicy"
        | "biopolicy"
        | "invalidprompt"
        | "toomanydenials"
        | "misalignmentpolicyviolation"
        | "sessionbudgetexceeded"
        | "threadrollbackfailed" => Some(TurnErrorClass::Failed),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptScanNeed<'a> {
    UsageOnly,
    UsageAndOutcome,
    StoppedTurn(&'a str),
}

#[derive(Default)]
pub(super) struct TranscriptTailScan {
    pub(super) usage: TranscriptUsage,
    pub(super) outcome: Option<RestingTurnOutcome>,
    pub(super) raw_error: Option<AgentTurnError>,
}

#[derive(Default)]
enum OutcomeScan {
    #[default]
    Searching,
    SeekingPlan {
        turn_id: String,
        at: Option<Timestamp>,
        fallback: Option<RestingTurnOutcome>,
    },
    Resolved(Option<RestingTurnOutcome>),
}

#[derive(Default)]
enum RawErrorScan {
    #[default]
    Searching,
    Resolved(Option<AgentTurnError>),
}

#[derive(Default)]
struct TranscriptScan {
    latest_model: Option<String>,
    latest_effort: Option<String>,
    request_effort: Option<String>,
    reading: Option<TranscriptReading>,
    latest_window: Option<u64>,
    outcome: OutcomeScan,
    raw_error: RawErrorScan,
}

impl TranscriptScan {
    fn usage_complete(&self) -> bool {
        self.latest_model.is_some()
            && self.latest_effort.is_some()
            && self.reading.is_some()
            && self.latest_window.is_some()
    }

    fn complete(&self, need: TranscriptScanNeed<'_>) -> bool {
        self.usage_complete()
            && (need == TranscriptScanNeed::UsageOnly
                || matches!(self.outcome, OutcomeScan::Resolved(_))
                    && matches!(self.raw_error, RawErrorScan::Resolved(_)))
    }
}

pub(super) fn scan_transcript_tail(text: &str, need: TranscriptScanNeed<'_>) -> TranscriptTailScan {
    let mut scan = TranscriptScan::default();
    if let TranscriptScanNeed::StoppedTurn(turn_id) = need {
        scan.outcome = OutcomeScan::SeekingPlan {
            turn_id: turn_id.to_owned(),
            at: None,
            fallback: None,
        };
    }
    for line in text.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = decode_line(line.as_bytes()) else {
            continue;
        };
        scan_transcript_record(&record, &mut scan, need);
        if scan.complete(need) {
            break;
        }
    }
    let outcome = match scan.outcome {
        OutcomeScan::Resolved(outcome) => outcome,
        OutcomeScan::SeekingPlan { fallback, .. } => fallback,
        OutcomeScan::Searching => None,
    };
    let raw_error = match scan.raw_error {
        RawErrorScan::Resolved(error) => error,
        RawErrorScan::Searching => None,
    };
    TranscriptTailScan {
        usage: TranscriptUsage {
            context_window: scan.latest_window,
            model: scan.latest_model,
            effort: scan.latest_effort.or(scan.request_effort),
            reading: scan.reading,
        },
        outcome,
        raw_error,
    }
}

fn scan_transcript_record(
    record: &RolloutRecord<'_>,
    scan: &mut TranscriptScan,
    need: TranscriptScanNeed<'_>,
) {
    match &record.kind {
        RolloutKind::TurnContext(context) => {
            if scan.latest_model.is_none() {
                scan.latest_model = context.model().map(ToOwned::to_owned);
            }
            if scan.latest_effort.is_none() {
                let request_effort = scan.request_effort.take();
                scan.latest_effort = context
                    .effort()
                    .filter(|chosen| {
                        request_effort.is_none() || matches!(*chosen, "ultra" | "persistent")
                    })
                    .map(ToOwned::to_owned)
                    .or(request_effort);
            }
        }
        RolloutKind::ConfigurationUpdate { effort }
            if scan.latest_effort.is_none() && scan.request_effort.is_none() =>
        {
            scan.request_effort = Some(effort.trim().to_owned());
        }
        _ => {}
    }
    if scan.reading.is_none() {
        scan.reading = match &record.kind {
            RolloutKind::Compacted => Some(TranscriptReading::Cleared(record.event_timestamp())),
            RolloutKind::TokenCount(token_count) => {
                reading_from_info(token_count.info(), record.event_timestamp())
            }
            _ => None,
        };
    }
    if scan.latest_window.is_none() {
        let window = match &record.kind {
            RolloutKind::TaskStarted {
                model_context_window,
            } => *model_context_window,
            RolloutKind::TokenCount(token_count) => token_count
                .info()
                .and_then(|info| info.model_context_window),
            _ => None,
        };
        scan.latest_window = window.filter(|window| *window > 0);
    }
    if need != TranscriptScanNeed::UsageOnly {
        scan_outcome_record(record, &mut scan.outcome);
        scan_raw_error_record(record, &mut scan.raw_error);
    }
}

fn scan_raw_error_record(record: &RolloutRecord<'_>, state: &mut RawErrorScan) {
    if !matches!(state, RawErrorScan::Searching) {
        return;
    }
    if record.proves_recovery() {
        *state = RawErrorScan::Resolved(None);
    } else if let Some(error) = turn_error_from_record(record) {
        *state = RawErrorScan::Resolved(Some(error));
    }
}

fn scan_outcome_record(record: &RolloutRecord<'_>, state: &mut OutcomeScan) {
    match state {
        OutcomeScan::Resolved(_) => {}
        OutcomeScan::Searching => {
            let Some(outcome) = terminal_outcome_from_record(record) else {
                return;
            };
            let RolloutKind::TaskComplete(task) = &record.kind else {
                *state = OutcomeScan::Resolved(outcome);
                return;
            };
            let clean_completion = !task.error_field_present;
            if !clean_completion {
                *state = OutcomeScan::Resolved(outcome);
                return;
            }
            let Some(turn_id) = task.turn_id.as_deref().and_then(non_empty_trimmed) else {
                *state = OutcomeScan::Resolved(outcome);
                return;
            };
            let Some(at) = record.event_timestamp() else {
                *state = OutcomeScan::Resolved(None);
                return;
            };
            *state = OutcomeScan::SeekingPlan {
                turn_id,
                at: Some(at),
                fallback: outcome,
            };
        }
        OutcomeScan::SeekingPlan {
            turn_id,
            at,
            fallback,
        } => {
            let left_plan = match &record.kind {
                RolloutKind::TaskComplete(task) => {
                    task.error_field_present || task.turn_id.as_deref() != Some(&**turn_id)
                }
                RolloutKind::TaskStarted { .. }
                | RolloutKind::TurnAborted
                | RolloutKind::UserMessage => true,
                _ => false,
            };
            if left_plan {
                *state = OutcomeScan::Resolved(fallback.take());
                return;
            }
            if let Some(plan) = plan_proposal_from_record(record, turn_id, *at) {
                *state = OutcomeScan::Resolved(Some(RestingTurnOutcome::PlanProposed(plan)));
            }
        }
    }
}

fn reading_from_info(
    info: Option<&super::rollout::CodexUsageInfo<'_>>,
    observed_at: Option<Timestamp>,
) -> Option<TranscriptReading> {
    let last = info?.last_token_usage?;
    let input = last.input_reported().then_some(last.input_tokens);
    let total = last.total_reported().then_some(last.total_tokens);
    let cached = last.cached_reported().then_some(last.cached_input_tokens);
    let cache_write = last
        .cache_write_reported()
        .then_some(last.cache_write_input_tokens);
    let output = last.output_reported().then_some(last.output_tokens);
    let fresh = input.map(|input| {
        input
            .saturating_sub(cached.unwrap_or(0))
            .saturating_sub(cache_write.unwrap_or(0))
    });
    if let Some(call) = CallSplit::new(fresh, cache_write, cached, output) {
        return Some(TranscriptReading::Call(call, observed_at));
    }
    let slices_zero = input == Some(0)
        && cached == Some(0)
        && cache_write.is_none_or(|tokens| tokens == 0)
        && output == Some(0);
    if slices_zero && let Some(total) = total.filter(|total| *total > 0) {
        return Some(TranscriptReading::PostCompactionEstimate(
            total,
            observed_at,
        ));
    }
    None
}
