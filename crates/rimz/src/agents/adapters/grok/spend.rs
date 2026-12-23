use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Deserialize;

use crate::agents::spending::{
    CachedEntry, SpendCursor, SpendParse, SpendUpdate, iso_to_unix_secs, origin_path, price_split,
};
use crate::agents::turns::{TurnOutcome, TurnRecord};
use crate::agents::{
    AgentCost, AgentSessionUsage, PriceBook, TokenSplit, TranscriptMessage, TranscriptRole,
    non_empty_trimmed,
};

use super::{paths, session};

const USD_TICKS_PER_USD: f64 = 10_000_000_000.0;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct UsageFile {
    session_id: Option<String>,
    updated_at: Option<String>,
    session: Option<UsageTotals>,
    turns: Vec<UsageTurn>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct UsageTokens {
    input_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    total_tokens: u64,
}

impl UsageTokens {
    fn add(&mut self, other: Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_read_tokens = self
            .cached_read_tokens
            .saturating_add(other.cached_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
    }

    fn exceeds(self, whole: Self) -> bool {
        self.input_tokens > whole.input_tokens
            || self.cached_read_tokens > whole.cached_read_tokens
            || self.cache_creation_tokens > whole.cache_creation_tokens
            || self.output_tokens > whole.output_tokens
    }

    fn saturating_sub(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(other.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(other.output_tokens),
            cached_read_tokens: self
                .cached_read_tokens
                .saturating_sub(other.cached_read_tokens),
            cache_creation_tokens: self
                .cache_creation_tokens
                .saturating_sub(other.cache_creation_tokens),
            ..Self::default()
        }
    }

    fn is_zero(self) -> bool {
        self.input_tokens == 0
            && self.cached_read_tokens == 0
            && self.cache_creation_tokens == 0
            && self.output_tokens == 0
    }

    fn token_split(self) -> TokenSplit {
        let uncached_input = self
            .input_tokens
            .saturating_sub(self.cached_read_tokens)
            .saturating_sub(self.cache_creation_tokens);
        TokenSplit::new(uncached_input, self.output_tokens)
            .cached(self.cache_creation_tokens, self.cached_read_tokens)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct UsageTotals {
    input_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    total_tokens: u64,
    primary_model_id: Option<String>,
}

impl UsageTotals {
    fn tokens(&self) -> UsageTokens {
        UsageTokens {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_read_tokens: self.cached_read_tokens,
            cache_creation_tokens: self.cache_creation_tokens,
            reasoning_tokens: self.reasoning_tokens,
            total_tokens: self.total_tokens,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct UsageTurn {
    turn_number: u64,
    ended_at: Option<String>,
    turn_id: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    total_tokens: u64,
    primary_model_id: Option<String>,
    cost_usd_ticks: Option<i64>,
    cost_is_partial: bool,
    usage_is_incomplete: bool,
    model_usage: BTreeMap<String, ModelUsage>,
}

impl UsageTurn {
    fn tokens(&self) -> UsageTokens {
        UsageTokens {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_read_tokens: self.cached_read_tokens,
            cache_creation_tokens: self.cache_creation_tokens,
            reasoning_tokens: self.reasoning_tokens,
            total_tokens: self.total_tokens,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ModelUsage {
    input_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    total_tokens: u64,
    cost_usd_ticks: Option<i64>,
    cost_is_partial: bool,
}

impl ModelUsage {
    fn tokens(&self) -> UsageTokens {
        UsageTokens {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_read_tokens: self.cached_read_tokens,
            cache_creation_tokens: self.cache_creation_tokens,
            reasoning_tokens: self.reasoning_tokens,
            total_tokens: self.total_tokens,
        }
    }
}

pub(super) fn parse(path: &Path, resume: Option<&SpendCursor>, prices: &PriceBook) -> SpendParse {
    let (usage_path, from_transcript) = match resolve_usage_input(path) {
        Some(resolved) => resolved,
        None => {
            return match std::fs::read(path) {
                Ok(_) => SpendParse {
                    update: SpendUpdate::Replace,
                    ..SpendParse::default()
                },
                Err(error) => SpendParse {
                    read_error: Some(error.kind()),
                    ..SpendParse::stalled(resume)
                },
            };
        }
    };

    let bytes = match std::fs::read(&usage_path) {
        Ok(bytes) => bytes,
        Err(error) if from_transcript && error.kind() == std::io::ErrorKind::NotFound => {
            return match std::fs::File::open(path) {
                Ok(_) => SpendParse {
                    update: SpendUpdate::Replace,
                    ..SpendParse::stalled(resume)
                },
                Err(transcript_err) => SpendParse {
                    read_error: Some(transcript_err.kind()),
                    ..SpendParse::stalled(resume)
                },
            };
        }
        Err(error) => {
            return SpendParse {
                read_error: Some(error.kind()),
                ..SpendParse::stalled(resume)
            };
        }
    };

    let cursor = anchored_cursor(bytes.len());
    if bytes.iter().all(u8::is_ascii_whitespace) {
        if resume.is_some() {
            return SpendParse::stalled(resume);
        }
        return SpendParse {
            cursor,
            update: SpendUpdate::Replace,
            ..SpendParse::default()
        };
    }

    let Ok(usage_file) = serde_json::from_slice::<UsageFile>(&bytes) else {
        return SpendParse::stalled(resume);
    };

    let session_dir = usage_path.parent();
    let session_id = resolve_session_id(&usage_file, session_dir, None);

    let origin = session_dir
        .and_then(|dir| session::read_meta(dir, &session_id))
        .and_then(|meta| origin_path(meta.primary_workspace().as_deref()));

    if is_subagent_session(session_dir, &session_id) {
        return SpendParse {
            origin,
            cursor,
            update: SpendUpdate::Replace,
            ..SpendParse::default()
        };
    }

    let mut unknown_models = BTreeMap::new();
    let entries = entries_from_usage(
        session_dir,
        &usage_file,
        &session_id,
        prices,
        &mut unknown_models,
    );
    SpendParse {
        entries,
        origin,
        cursor,
        unknown_models,
        update: SpendUpdate::Replace,
        read_error: None,
    }
}

fn resolve_session_id(
    usage_file: &UsageFile,
    session_dir: Option<&Path>,
    hint: Option<&str>,
) -> String {
    usage_file
        .session_id
        .as_deref()
        .and_then(non_empty_trimmed)
        .or_else(|| hint.and_then(non_empty_trimmed))
        .or_else(|| {
            session_dir
                .and_then(Path::file_name)
                .and_then(|value| value.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

fn anchored_cursor(len: usize) -> SpendCursor {
    let mut cursor = SpendCursor::new(len as u64);
    cursor.anchor = Some(1);
    cursor
}

fn is_subagent_session(session_dir: Option<&Path>, session_id: &str) -> bool {
    session_dir
        .and_then(paths::agent_host_from_session_dir)
        .is_some_and(|agent_host| session::is_subagent(&agent_host, session_id))
}

fn resolve_usage_input(path: &Path) -> Option<(PathBuf, bool)> {
    if path.file_name().and_then(|name| name.to_str()) == Some("usage.json") {
        return Some((path.to_path_buf(), false));
    }
    let (agent_host, session_id) = paths::agent_host_from_transcript(path)?;
    Some((
        agent_host
            .join("sessions")
            .join(session_id)
            .join("usage.json"),
        true,
    ))
}

pub(super) fn read_usage(session_dir: &Path) -> Option<UsageFile> {
    let bytes = std::fs::read(session_dir.join("usage.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn latest_model_id(usage: &UsageFile) -> Option<String> {
    usage
        .turns
        .iter()
        .rev()
        .find_map(|turn| turn.primary_model_id.as_deref().and_then(non_empty_trimmed))
        .or_else(|| {
            usage
                .session
                .as_ref()
                .and_then(|totals| totals.primary_model_id.as_deref())
                .and_then(non_empty_trimmed)
        })
}

pub(super) fn session_usage(
    session_dir: Option<&Path>,
    usage: &UsageFile,
    session_id: &str,
) -> Option<AgentSessionUsage> {
    if is_subagent_session(session_dir, session_id) {
        return None;
    }
    let mut inherited_turns = session_dir
        .map(|dir| inherited_fork_turns(dir, session_id))
        .unwrap_or_default();
    let totals = if !inherited_turns.is_empty() || usage.session.is_none() {
        let mut folded = UsageTokens::default();
        for turn in &usage.turns {
            if turn.usage_is_incomplete || is_zero_turn(turn) {
                continue;
            }
            if inherited_turns.consume(turn) {
                continue;
            }
            folded.add(turn.tokens());
        }
        folded
    } else {
        usage.session.as_ref()?.tokens()
    };
    if totals.is_zero() && totals.total_tokens == 0 {
        return None;
    }
    let split = totals.token_split();
    let (output_tokens, thinking_tokens) =
        if totals.reasoning_tokens > 0 && totals.reasoning_tokens <= totals.output_tokens {
            (
                totals.output_tokens - totals.reasoning_tokens,
                Some(totals.reasoning_tokens),
            )
        } else {
            (totals.output_tokens, None)
        };
    Some(AgentSessionUsage {
        input_tokens: Some(split.input),
        output_tokens: Some(output_tokens),
        cache_creation_input_tokens: (split.cache_write > 0).then_some(split.cache_write),
        cache_read_input_tokens: (split.cache_read > 0).then_some(split.cache_read),
        thinking_tokens,
    })
}

pub(super) fn cost_from_usage(
    session_dir: &Path,
    usage: &UsageFile,
    session_id: &str,
    prices: &PriceBook,
) -> Option<AgentCost> {
    if is_subagent_session(Some(session_dir), session_id) {
        return None;
    }
    let entries = entries_from_usage(
        Some(session_dir),
        usage,
        session_id,
        prices,
        &mut BTreeMap::new(),
    );
    crate::agents::spending::session_cost_from_entries(&entries, session_id)
}

struct PendingChild {
    turn_number: u64,
    ended_secs: Option<u64>,
    entries: Vec<CachedEntry>,
}

struct RootTurn {
    turn_number: u64,
    inherited: bool,
    ended_secs: Option<u64>,
    entries: Vec<CachedEntry>,
}

pub(super) fn session_turns(
    path: &Path,
    messages: &[TranscriptMessage],
    entries: &[CachedEntry],
    session_id: &str,
    session_open: bool,
    prices: &PriceBook,
) -> Vec<TurnRecord> {
    let Some((usage_path, _)) = resolve_usage_input(path) else {
        return crate::agents::turns::session_turns(messages, entries, session_id, session_open);
    };
    let session_dir = usage_path.parent();
    let Some(usage_file) = session_dir.and_then(read_usage) else {
        return crate::agents::turns::session_turns(messages, &[], session_id, session_open);
    };
    let effective_session_id = resolve_session_id(&usage_file, session_dir, Some(session_id));

    if is_subagent_session(session_dir, &effective_session_id)
        || is_subagent_session(session_dir, session_id)
    {
        return crate::agents::turns::session_turns(messages, &[], session_id, session_open);
    }

    let mut inherited_turns = session_dir
        .map(|dir| inherited_fork_turns(dir, &effective_session_id))
        .unwrap_or_default();
    let fallback_ts = usage_file
        .updated_at
        .as_deref()
        .and_then(iso_to_unix_secs)
        .unwrap_or(0);
    let mut unknown_models = BTreeMap::new();

    let mut root_turns: Vec<RootTurn> = Vec::new();
    let mut pending_children: Vec<PendingChild> = Vec::new();
    for turn in &usage_file.turns {
        if turn.usage_is_incomplete || is_zero_turn(turn) {
            continue;
        }
        let raw_turn_id = turn.turn_id.as_deref().and_then(non_empty_trimmed);
        let ended_secs = turn.ended_at.as_deref().and_then(iso_to_unix_secs);
        if raw_turn_id
            .as_deref()
            .is_some_and(|id| id.starts_with("usage:"))
        {
            let child_entries = if inherited_turns.consume(turn) {
                Vec::new()
            } else {
                entries_for_turn(
                    turn,
                    &effective_session_id,
                    fallback_ts,
                    prices,
                    &mut unknown_models,
                )
            };
            pending_children.push(PendingChild {
                turn_number: turn.turn_number,
                ended_secs,
                entries: child_entries,
            });
            continue;
        }
        let inherited = inherited_turns.consume(turn);
        let mut root_ended = ended_secs;
        let mut root_entries = Vec::new();
        for child in pending_children.drain(..) {
            root_ended = root_ended.max(child.ended_secs);
            if !inherited {
                root_entries.extend(child.entries);
            }
        }
        if !inherited {
            root_entries.extend(entries_for_turn(
                turn,
                &effective_session_id,
                fallback_ts,
                prices,
                &mut unknown_models,
            ));
        }
        root_turns.push(RootTurn {
            turn_number: turn.turn_number,
            inherited,
            ended_secs: root_ended,
            entries: root_entries,
        });
    }
    if let Some(last) = root_turns.last_mut() {
        for child in pending_children {
            if child.turn_number == last.turn_number {
                last.ended_secs = last.ended_secs.max(child.ended_secs);
                if !last.inherited {
                    last.entries.extend(child.entries);
                }
            }
        }
    }

    let starts = messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            (message.role == TranscriptRole::User)
                .then_some(message.at.map(|at| (index, at)))
                .flatten()
        })
        .collect::<Vec<_>>();

    let mut turn_cursor = 0usize;
    let mut records = Vec::with_capacity(starts.len());
    for (prompt_index, &(message_index, started_at)) in starts.iter().enumerate() {
        let next_message_index = starts
            .get(prompt_index + 1)
            .map_or(messages.len(), |(index, _)| *index);
        let turn_messages = &messages[message_index..next_message_index];
        let replied = turn_messages
            .iter()
            .any(|message| message.role == TranscriptRole::Assistant);
        let final_turn = prompt_index + 1 == starts.len();
        let outcome = if replied {
            TurnOutcome::Done
        } else if final_turn && session_open {
            TurnOutcome::Open
        } else {
            TurnOutcome::Unknown
        };

        while root_turns
            .get(turn_cursor)
            .and_then(|rt| rt.ended_secs)
            .and_then(|secs| i64::try_from(secs).ok())
            .is_some_and(|ended| ended < started_at.as_second())
        {
            turn_cursor += 1;
        }

        let remaining_prompts = starts.len() - prompt_index;
        let remaining_roots = root_turns.len().saturating_sub(turn_cursor);
        let paired = if turn_cursor < root_turns.len()
            && (replied || (!session_open && remaining_roots >= remaining_prompts))
        {
            let root = &root_turns[turn_cursor];
            turn_cursor += 1;
            Some(root)
        } else {
            None
        };

        let mut fresh_input = 0u64;
        let mut output = 0u64;
        let mut cache_read = 0u64;
        let mut cache_write = 0u64;
        let mut cost_usd = 0.0;
        let mut api_calls = 0usize;
        let mut ended_at = turn_messages.iter().filter_map(|message| message.at).max();
        if let Some(root) = paired
            && !root.inherited
        {
            for row in &root.entries {
                fresh_input = fresh_input.saturating_add(row.input);
                output = output.saturating_add(row.output);
                cache_read = cache_read.saturating_add(row.cache_read);
                cache_write = cache_write.saturating_add(row.cache_write);
                if row.cost_usd.is_finite() && row.cost_usd > 0.0 {
                    cost_usd += row.cost_usd;
                }
                api_calls = api_calls.saturating_add(1);
                ended_at = ended_at.max(unix_timestamp(row.ts_secs));
            }
            if let Some(root_ended) = root.ended_secs.and_then(unix_timestamp) {
                ended_at = ended_at.max(Some(root_ended));
            }
        }

        records.push(TurnRecord {
            started_at,
            ended_at,
            prompt: messages[message_index].text.clone(),
            fresh_input,
            output,
            cache_read,
            cache_write,
            cost_usd: (cost_usd > 0.0).then_some(cost_usd),
            api_calls,
            outcome,
        });
    }
    records
}

fn unix_timestamp(seconds: u64) -> Option<Timestamp> {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
}

fn entries_from_usage(
    session_dir: Option<&Path>,
    usage_file: &UsageFile,
    session_id: &str,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Vec<CachedEntry> {
    let mut inherited_turns = session_dir
        .map(|dir| inherited_fork_turns(dir, session_id))
        .unwrap_or_default();
    let fallback_ts = usage_file
        .updated_at
        .as_deref()
        .and_then(iso_to_unix_secs)
        .unwrap_or(0);

    let mut entries = Vec::new();
    for turn in &usage_file.turns {
        if turn.usage_is_incomplete || is_zero_turn(turn) || inherited_turns.consume(turn) {
            continue;
        }
        entries.extend(entries_for_turn(
            turn,
            session_id,
            fallback_ts,
            prices,
            unknown_models,
        ));
    }
    entries
}

#[derive(PartialEq, Eq, Hash)]
struct IdlessTurnKey {
    turn_number: u64,
    ended_at: Option<String>,
    tokens: UsageTokens,
    primary_model_id: Option<String>,
    cost_usd_ticks: Option<i64>,
    cost_is_partial: bool,
    model_usage: BTreeMap<String, ModelUsage>,
}

impl IdlessTurnKey {
    fn from_turn(turn: &UsageTurn) -> Self {
        Self {
            turn_number: turn.turn_number,
            ended_at: turn.ended_at.clone(),
            tokens: turn.tokens(),
            primary_model_id: turn.primary_model_id.clone(),
            cost_usd_ticks: turn.cost_usd_ticks,
            cost_is_partial: turn.cost_is_partial,
            model_usage: turn.model_usage.clone(),
        }
    }
}

#[derive(Default)]
struct InheritedForkTurns {
    turn_ids: HashSet<String>,
    idless_turns: HashMap<IdlessTurnKey, usize>,
}

impl InheritedForkTurns {
    fn is_empty(&self) -> bool {
        self.turn_ids.is_empty() && self.idless_turns.is_empty()
    }

    fn consume(&mut self, turn: &UsageTurn) -> bool {
        if let Some(id) = turn.turn_id.as_deref().and_then(non_empty_trimmed) {
            return self.turn_ids.contains(&id);
        }
        let key = IdlessTurnKey::from_turn(turn);
        match self.idless_turns.get_mut(&key) {
            Some(count) if *count > 0 => {
                *count -= 1;
                true
            }
            _ => false,
        }
    }
}

fn inherited_fork_turns(session_dir: &Path, session_id: &str) -> InheritedForkTurns {
    let Some(parent_id) = session::read_fork_parent(session_dir) else {
        return InheritedForkTurns::default();
    };
    if parent_id == session_id {
        return InheritedForkTurns::default();
    }
    let Some(parent_dir) = session_dir.parent().map(|root| root.join(&parent_id)) else {
        return InheritedForkTurns::default();
    };
    let Some(parent_usage) = read_usage(&parent_dir) else {
        return InheritedForkTurns::default();
    };
    let mut inherited = InheritedForkTurns::default();
    for turn in parent_usage.turns {
        if let Some(id) = turn.turn_id.as_deref().and_then(non_empty_trimmed) {
            inherited.turn_ids.insert(id);
        } else if !turn.usage_is_incomplete && !is_zero_turn(&turn) {
            *inherited
                .idless_turns
                .entry(IdlessTurnKey::from_turn(&turn))
                .or_default() += 1;
        }
    }
    inherited
}

fn is_zero_turn(turn: &UsageTurn) -> bool {
    turn.tokens().is_zero()
        && turn.total_tokens == 0
        && turn.cost_usd_ticks.is_none_or(|ticks| ticks == 0)
}

fn entries_for_turn(
    turn: &UsageTurn,
    session_id: &str,
    fallback_ts: u64,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Vec<CachedEntry> {
    let native_turn_id = turn.turn_id.as_deref().and_then(non_empty_trimmed);
    let turn_id =
        native_turn_id.unwrap_or_else(|| format!("{session_id}:turn-{}", turn.turn_number));
    let timestamp = turn
        .ended_at
        .as_deref()
        .and_then(iso_to_unix_secs)
        .unwrap_or(fallback_ts);

    if !turn.cost_is_partial
        && let Some(aggregate_ticks) = turn.cost_usd_ticks
        && aggregate_ticks >= 0
    {
        return exact_entries(turn, session_id, &turn_id, timestamp, aggregate_ticks);
    }
    estimated_entries(
        turn,
        session_id,
        &turn_id,
        timestamp,
        prices,
        unknown_models,
    )
}

fn exact_entries(
    turn: &UsageTurn,
    session_id: &str,
    turn_id: &str,
    timestamp: u64,
    aggregate_ticks: i64,
) -> Vec<CachedEntry> {
    let whole = turn.tokens();
    let aggregate = |model: Option<&str>| {
        vec![entry(
            session_id,
            turn_id,
            model,
            timestamp,
            whole,
            ticks_to_usd(aggregate_ticks),
        )]
    };
    if turn.model_usage.is_empty() {
        return aggregate(turn.primary_model_id.as_deref());
    }

    let mut entries = Vec::new();
    let mut attributed = UsageTokens::default();
    let mut attributed_ticks = 0_i64;
    for (model, model_usage) in &turn.model_usage {
        let Some(cost_ticks) = trusted_model_ticks(model_usage) else {
            return aggregate(None);
        };
        attributed.add(model_usage.tokens());
        attributed_ticks = attributed_ticks.saturating_add(cost_ticks);
        entries.push(entry(
            session_id,
            turn_id,
            Some(model),
            timestamp,
            model_usage.tokens(),
            ticks_to_usd(cost_ticks),
        ));
    }
    if attributed.exceeds(whole) || attributed_ticks > aggregate_ticks {
        return aggregate(None);
    }
    let residual = whole.saturating_sub(attributed);
    let residual_ticks = aggregate_ticks.saturating_sub(attributed_ticks);
    if !residual.is_zero() || residual_ticks > 0 || entries.is_empty() {
        entries.push(entry(
            session_id,
            turn_id,
            None,
            timestamp,
            residual,
            ticks_to_usd(residual_ticks),
        ));
    }
    entries
}

fn estimated_entries(
    turn: &UsageTurn,
    session_id: &str,
    turn_id: &str,
    timestamp: u64,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Vec<CachedEntry> {
    let whole = turn.tokens();
    if turn.model_usage.is_empty() {
        let Some(model) = turn.primary_model_id.as_deref().and_then(non_empty_trimmed) else {
            return Vec::new();
        };
        return estimated_entry(
            session_id,
            turn_id,
            &model,
            timestamp,
            whole,
            prices,
            unknown_models,
        )
        .into_iter()
        .collect();
    }
    if turn.model_usage.len() == 1
        && let Some((model, _)) = turn.model_usage.first_key_value()
    {
        return estimated_entry(
            session_id,
            turn_id,
            model,
            timestamp,
            whole,
            prices,
            unknown_models,
        )
        .into_iter()
        .collect();
    }

    let mut entries = Vec::new();
    let mut attributed = UsageTokens::default();
    for (model, model_usage) in &turn.model_usage {
        attributed.add(model_usage.tokens());
        if let Some(entry) = estimated_entry(
            session_id,
            turn_id,
            model,
            timestamp,
            model_usage.tokens(),
            prices,
            unknown_models,
        ) {
            entries.push(entry);
        }
    }
    if attributed.exceeds(whole) {
        return Vec::new();
    }
    let residual = whole.saturating_sub(attributed);
    if !residual.is_zero() {
        entries.push(entry(session_id, turn_id, None, timestamp, residual, 0.0));
    }
    entries
}

#[allow(clippy::too_many_arguments)]
fn estimated_entry(
    session_id: &str,
    turn_id: &str,
    model: &str,
    timestamp: u64,
    tokens: UsageTokens,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Option<CachedEntry> {
    let split = tokens.token_split();
    let cost_usd = price_split(prices, model, split, timestamp, unknown_models)?;
    Some(entry(
        session_id,
        turn_id,
        Some(model),
        timestamp,
        tokens,
        cost_usd,
    ))
}

fn trusted_model_ticks(usage: &ModelUsage) -> Option<i64> {
    (!usage.cost_is_partial)
        .then_some(usage.cost_usd_ticks?)
        .filter(|ticks| *ticks >= 0)
}

fn entry(
    session_id: &str,
    turn_id: &str,
    model: Option<&str>,
    ts_secs: u64,
    tokens: UsageTokens,
    cost_usd: f64,
) -> CachedEntry {
    let model_key = model.unwrap_or("aggregate");
    let split = tokens.token_split();
    CachedEntry {
        dedup_key: Some(format!("grok:{turn_id}:{model_key}").into_boxed_str()),
        thread_id: Some(session_id.into()),
        model: model.map(Into::into),
        ..CachedEntry::new(ts_secs, cost_usd, &split)
    }
}

fn ticks_to_usd(ticks: i64) -> f64 {
    ticks as f64 / USD_TICKS_PER_USD
}

#[cfg(test)]
#[path = "tests/spend.rs"]
mod tests;
