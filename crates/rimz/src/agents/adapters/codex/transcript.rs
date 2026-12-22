//! Codex rollout transcript read path for local context refresh.
//!
//! This module locates session JSONL files, reads bounded tails, folds token usage, and enriches
//! context/cost fields without touching the live app-server. Costs use the shared cached price
//! book, so refreshed prices heal post-release models.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{LazyLock, Mutex};

use jiff::Timestamp;
use serde_json::Value;

use super::install::{codex_config_path, read_existing_table};
use super::rollout::{
    CodexTaskComplete, RolloutError, RolloutKind, RolloutRecord, decode_line, read_rollout_header,
};
use super::spend::{live_fast_mode, live_fold_needs_token_counter_backfill, resume_live_fold};
use crate::agents::capabilities::LaunchCapability;
use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy};
use crate::agents::context::{
    AgentCost, AgentTokenUsage, AgentTurnError, ModelContextLimits, PermissionSettle,
    TurnErrorClass, TurnSettle, TurnSettleOutcome, cap_turn_error_label,
};
use crate::agents::pricing;
use crate::agents::{
    FieldPatch, LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx, LocalSpendFold,
    LocalTokenPatch, ProviderCapacity, SessionOrigin, TranscriptStat, optional_payload_string,
    read_transcript_tail,
};
use crate::ids::AgentSessionId;

/// Refresh Codex's local transcript-derived context for one session, skipping the
/// tail read when the stat and fold are current and no permission needs proof.
/// When the stat is unchanged and only an unpriced live fold needs repricing under
/// a new price book, skips the tail scan and patches only `cost` and `spend_fold`.
///
/// Any condition that lets a refresh past the unchanged-stat gate must return `None`
/// when its read finds nothing new (every `Some` stamps `observed_at` and wakes the
/// sidebar) and build from `LocalContextPatch::default()` without rescanning an
/// unchanged tail, leaving untouched fields `Keep`.
pub fn refresh_transcript_context(ctx: &LocalContextRefreshCtx<'_>) -> Option<LocalContextRefresh> {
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
    let (usage, outcome, _) = tail
        .as_deref()
        .map(|tail| scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).into_parts())
        .unwrap_or_default();
    let (settle, turn_error) = if tail.is_none() {
        (FieldPatch::Keep, FieldPatch::Keep)
    } else {
        match outcome {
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
    let (tokens, model_id) = transcript_enrichment(&usage, ctx.model_hint, ctx.login_env);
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
            effort: usage.effort.map_or(FieldPatch::Keep, FieldPatch::Set),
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

/// Context-window usage derived from a Codex rollout tail.
#[derive(Default)]
pub(super) struct TranscriptUsage {
    /// The newest nonzero `model_context_window` reported by `task_started`
    /// or `token_count` in the rollout tail, used for the card's window label.
    pub(super) context_window: Option<u64>,
    pub(super) total_tokens: Option<u64>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    /// The latest call's full input from `last_token_usage.input_tokens` —
    /// the cache-read and cache-write slices included, so this is the window
    /// numerator the composition line splits.
    pub(super) last_input_tokens: Option<u64>,
    /// The cached slice of the latest call's input from
    /// `last_token_usage.cached_input_tokens` — the card's `◌` cache-read
    /// figure.
    pub(super) last_cached_input_tokens: Option<u64>,
    /// The cache-write slice of the latest call's input from
    /// `last_token_usage.cache_write_input_tokens` — the card's `◍` figure.
    pub(super) last_cache_write_tokens: Option<u64>,
    /// The latest call's output from `last_token_usage.output_tokens`.
    pub(super) last_output_tokens: Option<u64>,
    pub(super) observed_at: Option<Timestamp>,
    pub(super) compacted_before_usage: bool,
    pub(super) compacted_at: Option<Timestamp>,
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
        .or_else(|| configured_model(login_env));
    (tokens, model_id)
}

pub(super) fn payload_reasoning_effort(payload: &Value) -> Option<String> {
    optional_payload_string(
        payload,
        &["model_reasoning_effort", "reasoning_effort", "effort"],
    )
}

pub(super) fn configured_reasoning_effort(
    login_env: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    configured_config_path(login_env).and_then(|path| configured_reasoning_effort_at(&path))
}

pub(super) fn configured_model(
    login_env: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    configured_config_path(login_env).and_then(|path| configured_model_at(&path))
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
static TEST_CODEX_SESSIONS_ROOT: LazyLock<Mutex<Option<PathBuf>>> =
    LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
fn with_test_path<T>(
    slot: &'static LazyLock<Mutex<Option<PathBuf>>>,
    path: &Path,
    f: impl FnOnce() -> T,
) -> T {
    struct Guard(&'static LazyLock<Mutex<Option<PathBuf>>>, Option<PathBuf>);
    impl Drop for Guard {
        fn drop(&mut self) {
            *self.0.lock().expect("test path mutex is not poisoned") = self.1.take();
        }
    }
    let prior = slot
        .lock()
        .expect("test path mutex is not poisoned")
        .replace(path.to_path_buf());
    let _guard = Guard(slot, prior);
    f()
}

#[cfg(test)]
pub(super) fn with_codex_config_path<T>(path: &Path, f: impl FnOnce() -> T) -> T {
    with_test_path(&TEST_CODEX_CONFIG, path, f)
}

#[cfg(test)]
pub(crate) fn with_codex_sessions_root<T>(path: &Path, f: impl FnOnce() -> T) -> T {
    with_test_path(&TEST_CODEX_SESSIONS_ROOT, path, f)
}

fn configured_str_at(path: &Path, key: &str) -> Option<String> {
    read_existing_table(path)
        .ok()?
        .get(key)?
        .as_str()
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn configured_model_at(path: &Path) -> Option<String> {
    configured_str_at(path, "model")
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

pub(super) fn configured_reasoning_effort_at(path: &Path) -> Option<String> {
    configured_str_at(path, "model_reasoning_effort")
}

impl TranscriptUsage {
    pub(super) fn reading_update(&self, fallback_at: Timestamp) -> CodexReading {
        if self.compacted_before_usage {
            return CodexReading::Cleared(self.compacted_at.unwrap_or(fallback_at));
        }
        match codex_usage_reading(
            self.last_input_tokens,
            self.last_cached_input_tokens,
            self.last_cache_write_tokens,
            self.last_output_tokens,
            self.total_tokens,
            self.observed_at.unwrap_or(fallback_at),
        ) {
            Some(reading) => CodexReading::Reading(reading),
            None => CodexReading::None,
        }
    }
}

fn codex_usage_reading(
    input: Option<u64>,
    cached: Option<u64>,
    cache_write: Option<u64>,
    output: Option<u64>,
    total: Option<u64>,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    let fresh = input.map(|input| {
        input
            .saturating_sub(cached.unwrap_or(0))
            .saturating_sub(cache_write.unwrap_or(0))
    });
    if let Some(call) = CallSplit::new(fresh, cache_write, cached, output) {
        return Some(ContextReading::from_call(call, observed_at));
    }
    let slices_zero = input == Some(0)
        && cached == Some(0)
        && cache_write.is_none_or(|tokens| tokens == 0)
        && output == Some(0);
    if slices_zero && let Some(total) = total.filter(|total| *total > 0) {
        return Some(ContextReading::post_compaction_estimate(
            Occupancy::tokens(total),
            observed_at,
        ));
    }
    None
}

/// Root directory holding Codex rollout JSONL files. Honours
/// `RIMZ_CODEX_SESSIONS` so tests can point at a tempdir without touching the
/// real `~/.codex/sessions/` tree.
fn codex_sessions_root(login_env: &std::collections::BTreeMap<String, String>) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_CODEX_SESSIONS_ROOT
        .lock()
        .expect("test sessions mutex is not poisoned")
        .clone()
    {
        return Some(path);
    }
    if let Some(raw) = login_env
        .get("RIMZ_CODEX_SESSIONS")
        .filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(raw));
    }
    super::CodexAdapter
        .config_home(login_env)
        .map(|home| home.join("sessions"))
}

/// Locate the rollout JSONL for a Codex session by its `session_id`. Codex
/// writes one file per session at
/// `~/.codex/sessions/YYYY/MM/DD/rollout-*-{session_id}[_rollout_id].jsonl`,
/// so the walk descends the date hierarchy newest-first, then checks the flat
/// sibling `archived_sessions/` directory.
pub(super) fn find_session_transcript(
    session_id: &str,
    login_env: &std::collections::BTreeMap<String, String>,
) -> Option<PathBuf> {
    let sessions = codex_sessions_root(login_env)?;
    find_session_transcript_under(&sessions, session_id).or_else(|| {
        if sessions.file_name().and_then(|name| name.to_str()) != Some("sessions") {
            return None;
        }
        let archived = sessions.parent()?.join("archived_sessions");
        find_session_transcript_under(&archived, session_id)
    })
}

/// Same active-tree or flat-directory walk as [`find_session_transcript`] but
/// rooted at an explicit directory — kept separate so tests can pass a tempdir
/// without setting `HOME` or `RIMZ_CODEX_SESSIONS` in-process. Bounded by a
/// day-directory budget so a hook never stalls on a large active history.
pub(super) fn find_session_transcript_under(root: &Path, session_id: &str) -> Option<PathBuf> {
    const DAY_BUDGET: usize = 16;
    if let Some(path) = newest_session_rollout_in(root, session_id) {
        return Some(path);
    }
    let mut budget = DAY_BUDGET;
    for year in sorted_subdirs_desc(root) {
        for month in sorted_subdirs_desc(&year) {
            for day in sorted_subdirs_desc(&month) {
                if budget == 0 {
                    return None;
                }
                budget -= 1;
                if let Some(path) = newest_session_rollout_in(&day, session_id) {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn newest_session_rollout_in(dir: &Path, session_id: &str) -> Option<PathBuf> {
    crate::agents::local_session_cache::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            crate::agents::local_session_cache::entry_file_type(entry)
                .is_ok_and(|file_type| file_type.is_file())
        })
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            rollout_filename_matches_session(&name, session_id).then_some((name, entry.path()))
        })
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, path)| path)
}

pub(super) fn rollout_filename_matches_session(name: &str, session_id: &str) -> bool {
    rollout_filename_session_id(name) == Some(session_id)
}

pub(super) fn rollout_filename_session_id(name: &str) -> Option<&str> {
    let core = name
        .strip_prefix("rollout-")
        .and_then(|name| name.strip_suffix(".jsonl"))?;
    if core.as_bytes().get(19) != Some(&b'-') {
        return None;
    }
    let ids = core.get(20..)?;
    let session_id = match ids.split_once('_') {
        Some((session_id, rollout_id)) if !rollout_id.is_empty() => session_id,
        Some(_) => return None,
        None => ids,
    };
    (!session_id.is_empty()).then_some(session_id)
}

fn sorted_subdirs_desc(path: &Path) -> Vec<PathBuf> {
    let Ok(read) = crate::agents::local_session_cache::read_dir(path) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .filter(|entry| {
            crate::agents::local_session_cache::entry_file_type(entry)
                .is_ok_and(|kind| kind.is_dir())
        })
        .map(|e| e.path())
        .collect();
    entries.sort();
    entries.reverse();
    entries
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
    scan_transcript_tail(&tail, TranscriptScanNeed::UsageOnly).into_usage()
}

const MESSAGELESS_TASK_COMPLETE_LABEL: &str = "turn ended with no final message";

pub(super) enum RestingTurnOutcome {
    Complete(Timestamp),
    PlanProposed(PlanProposal),
    Interrupted(Timestamp),
    Died(AgentTurnError),
}

fn non_empty_text(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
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
    match scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).into_outcome() {
        Some(RestingTurnOutcome::PlanProposed(plan)) => Some(plan),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn detect_turn_error(tail: &str) -> Option<AgentTurnError> {
    scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).into_raw_error()
}

#[cfg(test)]
fn detect_resting_turn_outcome(tail: &str) -> Option<RestingTurnOutcome> {
    scan_transcript_tail(tail, TranscriptScanNeed::UsageAndOutcome).into_outcome()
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
    let text = item.plan_text.as_deref().and_then(non_empty_text)?;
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

pub fn turn_death_needs_pane_confirmation(error: &AgentTurnError) -> bool {
    error.class == TurnErrorClass::Unknown
        && error.label.as_deref() == Some(MESSAGELESS_TASK_COMPLETE_LABEL)
}

pub fn refine_turn_death_from_frame(error: &mut AgentTurnError, frame: &str) {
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
pub(crate) fn infer_turn_death_from_spent_window(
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
        ..AgentTurnError::classified(at, turn_error_label(error), verdict)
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

fn turn_error_label(error: &RolloutError<'_>) -> Option<String> {
    error.label.as_deref().and_then(cap_turn_error_label)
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

struct LastUsage {
    input: Option<u64>,
    total: Option<u64>,
    window: u64,
    cached: Option<u64>,
    cache_write: Option<u64>,
    output: Option<u64>,
    observed_at: Option<Timestamp>,
}

impl LastUsage {
    fn has_reading(&self) -> bool {
        codex_usage_reading(
            self.input,
            self.cached,
            self.cache_write,
            self.output,
            self.total,
            self.observed_at.unwrap_or(Timestamp::UNIX_EPOCH),
        )
        .is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptScanNeed<'a> {
    UsageOnly,
    UsageAndOutcome,
    StoppedTurn(&'a str),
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
pub(super) struct TranscriptScan {
    latest_model: Option<String>,
    latest_effort: Option<String>,
    request_effort: Option<String>,
    latest_usage: Option<LastUsage>,
    compacted_before_usage: bool,
    compacted_at: Option<Timestamp>,
    latest_window: Option<u64>,
    outcome: OutcomeScan,
    raw_error: RawErrorScan,
}

impl TranscriptScan {
    fn usage_complete(&self) -> bool {
        self.latest_model.is_some()
            && self.latest_effort.is_some()
            && (self.compacted_before_usage
                || self
                    .latest_usage
                    .as_ref()
                    .is_some_and(LastUsage::has_reading))
            && self.latest_window.is_some()
    }

    fn complete(&self, need: TranscriptScanNeed<'_>) -> bool {
        self.usage_complete()
            && (need == TranscriptScanNeed::UsageOnly
                || matches!(self.outcome, OutcomeScan::Resolved(_))
                    && matches!(self.raw_error, RawErrorScan::Resolved(_)))
    }

    pub(super) fn into_usage(self) -> TranscriptUsage {
        let mut usage = match self.latest_usage {
            Some(last) if !self.compacted_before_usage => {
                usage_from_last_record(last, self.latest_model, self.latest_effort)
            }
            _ => TranscriptUsage {
                model: self.latest_model,
                effort: self.latest_effort,
                compacted_before_usage: self.compacted_before_usage,
                compacted_at: self.compacted_at,
                ..TranscriptUsage::default()
            },
        };
        usage.context_window = self.latest_window.or(usage.context_window);
        usage
    }

    #[cfg(test)]
    pub(super) fn into_outcome(self) -> Option<RestingTurnOutcome> {
        self.into_parts().1
    }

    #[cfg(test)]
    pub(super) fn into_raw_error(self) -> Option<AgentTurnError> {
        self.into_parts().2
    }

    pub(super) fn into_parts(
        mut self,
    ) -> (
        TranscriptUsage,
        Option<RestingTurnOutcome>,
        Option<AgentTurnError>,
    ) {
        let outcome = match std::mem::take(&mut self.outcome) {
            OutcomeScan::Resolved(outcome) => outcome,
            OutcomeScan::SeekingPlan { fallback, .. } => fallback,
            OutcomeScan::Searching => None,
        };
        let raw_error = match std::mem::take(&mut self.raw_error) {
            RawErrorScan::Resolved(error) => error,
            RawErrorScan::Searching => None,
        };
        (self.into_usage(), outcome, raw_error)
    }
}

pub(super) fn scan_transcript_tail(text: &str, need: TranscriptScanNeed<'_>) -> TranscriptScan {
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
    scan.outcome = match std::mem::take(&mut scan.outcome) {
        OutcomeScan::SeekingPlan { fallback, .. } => OutcomeScan::Resolved(fallback),
        OutcomeScan::Searching => OutcomeScan::Resolved(None),
        resolved => resolved,
    };
    if matches!(scan.raw_error, RawErrorScan::Searching) {
        scan.raw_error = RawErrorScan::Resolved(None);
    }
    scan.latest_effort = scan.latest_effort.or(scan.request_effort.take());
    scan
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
    if !scan.compacted_before_usage {
        match &record.kind {
            RolloutKind::Compacted
                if scan
                    .latest_usage
                    .as_ref()
                    .is_none_or(|usage| !usage.has_reading()) =>
            {
                scan.compacted_before_usage = true;
                scan.compacted_at = record.event_timestamp();
            }
            RolloutKind::TokenCount(token_count)
                if scan
                    .latest_usage
                    .as_ref()
                    .is_none_or(|usage| !usage.has_reading()) =>
            {
                if let Some(usage) =
                    last_usage_from_info(token_count.info(), record.event_timestamp())
                    && (usage.has_reading() || scan.latest_usage.is_none())
                {
                    scan.latest_usage = Some(usage);
                }
            }
            _ => {}
        }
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
            let Some(turn_id) = task.turn_id.as_deref().and_then(non_empty_text) else {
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
fn last_usage_from_info(
    info: Option<&super::rollout::CodexUsageInfo<'_>>,
    observed_at: Option<Timestamp>,
) -> Option<LastUsage> {
    let window = info.and_then(|info| info.model_context_window).unwrap_or(0);
    let last = info.and_then(|info| info.last_token_usage)?;
    let input = last.input_reported().then_some(last.input_tokens);
    let total = last.total_reported().then_some(last.total_tokens);
    let cached = last.cached_reported().then_some(last.cached_input_tokens);
    let cache_write = last
        .cache_write_reported()
        .then_some(last.cache_write_input_tokens);
    let output = last.output_reported().then_some(last.output_tokens);
    (input.is_some()
        || cached.is_some()
        || cache_write.is_some()
        || output.is_some()
        || total.is_some())
    .then_some(LastUsage {
        input,
        total,
        window,
        cached,
        cache_write,
        output,
        observed_at,
    })
}

fn usage_from_last_record(
    last: LastUsage,
    model: Option<String>,
    effort: Option<String>,
) -> TranscriptUsage {
    TranscriptUsage {
        context_window: (last.window > 0).then_some(last.window),
        total_tokens: last.total,
        model,
        effort,
        last_input_tokens: last.input,
        last_cached_input_tokens: last.cached,
        last_cache_write_tokens: last.cache_write,
        last_output_tokens: last.output,
        observed_at: last.observed_at,
        compacted_before_usage: false,
        compacted_at: None,
    }
}
