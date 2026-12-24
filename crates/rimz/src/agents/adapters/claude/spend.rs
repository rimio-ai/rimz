use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::context::{CacheWriteRetention, TurnErrorClass};
use crate::agents::pricing::{PriceBook, TokenSplit};
use crate::agents::spending::{
    CachedEntry, SpendCursor, SpendParse, SpendUpdate, iso_to_unix_ms, iso_to_unix_secs,
    origin_path, price_split, response_timing,
};

use crate::agents::transcript_fs::{bytes_contains, try_read_anchored_transcript};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ClaudeEntry {
    timestamp: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "costUSD", default, deserialize_with = "reject_null")]
    pub(super) cost_usd: Option<f64>,
    #[serde(default)]
    pub(super) message: ClaudeMessage,
    #[serde(default, deserialize_with = "reject_null")]
    pub(super) request_id: Option<String>,
    #[serde(default, deserialize_with = "reject_null")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "reject_null")]
    version: Option<String>,
    is_sidechain: Option<bool>,
    pub(super) agent_id: Option<String>,
    #[serde(
        rename = "isApiErrorMessage",
        default,
        deserialize_with = "reject_null"
    )]
    _is_api_error_message: Option<serde::de::IgnoredAny>,
}

#[derive(Default, Deserialize)]
pub(super) struct ClaudeMessage {
    #[serde(default, deserialize_with = "reject_null")]
    pub(super) id: Option<String>,
    #[serde(default, deserialize_with = "reject_null")]
    pub(super) model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_claude_content")]
    content: Vec<ClaudeContentBlock>,
    #[serde(default, deserialize_with = "deserialize_message_usage")]
    pub(super) usage: ClaudeUsage,
}

#[derive(Deserialize)]
struct ClaudeContentBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
}

fn deserialize_claude_content<'de, D>(deserializer: D) -> Result<Vec<ClaudeContentBlock>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let Some(blocks) = value.as_array() else {
        return Ok(Vec::new());
    };
    Ok(blocks
        .iter()
        .filter_map(|block| Deserialize::deserialize(block).ok())
        .collect())
}

fn deserialize_message_usage<'de, D>(deserializer: D) -> Result<ClaudeUsage, D::Error>
where
    D: serde::Deserializer<'de>,
{
    const NON_NULLABLE: &[&str] = &[
        "speed",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ];
    let usage = serde_json::Value::deserialize(deserializer)?;
    if NON_NULLABLE
        .iter()
        .any(|field| usage.get(field).is_some_and(serde_json::Value::is_null))
    {
        return Err(serde::de::Error::custom("unsupported null usage field"));
    }
    ClaudeUsage::deserialize(usage).map_err(serde::de::Error::custom)
}

#[derive(Default, Deserialize)]
pub(super) struct ClaudeUsage {
    #[serde(default, deserialize_with = "lenient_opt_u64")]
    input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "lenient_opt_u64")]
    output_tokens: Option<u64>,
    #[serde(default, deserialize_with = "lenient_opt_u64")]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "lenient_opt_u64")]
    cache_read_input_tokens: Option<u64>,
    pub(super) speed: Option<String>,
    #[serde(default)]
    cache_creation: Option<CacheCreation>,
    #[serde(default)]
    pub(super) iterations: Vec<ClaudeUsageIteration>,
}

#[derive(Deserialize)]
pub(super) struct ClaudeUsageIteration {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) model: Option<String>,
    #[serde(flatten)]
    pub(super) usage: ClaudeUsage,
}

#[derive(Deserialize)]
struct CacheCreation {
    #[serde(default, deserialize_with = "lenient_opt_u64")]
    ephemeral_5m_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "lenient_opt_u64")]
    ephemeral_1h_input_tokens: Option<u64>,
}

fn reject_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)?
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("unsupported null field"))
}

fn lenient_opt_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.as_ref().and_then(serde_json::Value::as_u64))
}

pub(super) fn claude_config_dirs_from(login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    claude_config_roots(login_env)
        .into_iter()
        .filter(|path| path.join("projects").is_dir())
        .collect()
}

pub(super) fn claude_config_roots(login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    if super::remote_consent::configured_dir(login_env.get("CLAUDE_CONFIG_DIR").map(String::as_str))
        .is_none()
    {
        return default_config_roots(login_env);
    }
    env_config_roots(login_env)
}

fn env_config_roots(login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    login_env
        .get("CLAUDE_CONFIG_DIR")
        .into_iter()
        .flat_map(|env_val| env_val.split(','))
        .filter_map(|raw| env_config_dir(raw, login_env))
        .collect()
}

fn default_config_roots(login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let home = login_env
        .get("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let xdg = login_env
        .get("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".config")));
    let mut roots = Vec::new();
    if let Some(xdg) = xdg {
        roots.push(xdg.join("claude"));
    }
    if let Some(home) = home {
        roots.push(home.join(".claude"));
    }
    roots
}

fn env_config_dir(raw: &str, login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let home = || {
        login_env
            .get("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let path = if raw == "~" {
        home()?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home()?.join(rest)
    } else {
        PathBuf::from(raw)
    };
    Some(if path.file_name().is_some_and(|name| name == "projects") {
        path.parent().map(Path::to_path_buf).unwrap_or(path)
    } else {
        path
    })
}

fn is_valid_claude_entry(entry: &ClaudeEntry) -> bool {
    entry.version.as_deref().is_none_or(is_semver_prefix)
        && [
            entry.session_id.as_deref(),
            entry.request_id.as_deref(),
            entry.message.id.as_deref(),
            entry.message.model.as_deref(),
        ]
        .into_iter()
        .flatten()
        .all(|value| !value.is_empty())
}

fn is_semver_prefix(value: &str) -> bool {
    let mut segments = value.splitn(3, '.');
    let is_digits =
        |segment: &str| !segment.is_empty() && segment.as_bytes().iter().all(u8::is_ascii_digit);
    segments.next().is_some_and(is_digits)
        && segments.next().is_some_and(is_digits)
        && segments
            .next()
            .and_then(|segment| segment.as_bytes().first())
            .is_some_and(u8::is_ascii_digit)
}

pub(super) fn priced_entry(line: &[u8]) -> Option<ClaudeEntry> {
    const USAGE_MARKER: &[u8] = br#""usage":{"#;

    if !bytes_contains(line, USAGE_MARKER) {
        return None;
    }
    serde_json::from_slice(line)
        .ok()
        .filter(is_valid_claude_entry)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ClaudeSpendState {
    pricing_fingerprint: Option<String>,
    latest_user_ms: Option<u64>,
    current_message: Option<ClaudeResponseStart>,
    #[serde(skip_serializing_if = "MainRequests::is_empty")]
    main_requests: MainRequests,
}

#[derive(Deserialize)]
struct BorrowedStr<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);

#[derive(Deserialize)]
struct ClaudePricingFingerprint<'a> {
    #[serde(borrow)]
    pricing_fingerprint: Option<BorrowedStr<'a>>,
}

pub(super) fn cursor_pricing_fingerprint(
    cursor: &SpendCursor,
) -> Option<std::borrow::Cow<'_, str>> {
    let raw = cursor.state()?;
    serde_json::from_str::<ClaudePricingFingerprint<'_>>(raw.get())
        .ok()?
        .pricing_fingerprint
        .map(|BorrowedStr(fp)| fp)
}

#[derive(Default, Serialize, Deserialize)]
struct MainRequests {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ran: Option<jiff::Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<jiff::Timestamp>,
}

impl MainRequests {
    fn is_empty(&self) -> bool {
        self.ran.is_none() && self.pending.is_none()
    }

    fn latest(&self) -> Option<jiff::Timestamp> {
        self.ran.max(self.pending)
    }

    fn open(&mut self, at: jiff::Timestamp) {
        self.settle();
        self.pending = Some(at);
    }

    fn settle(&mut self) {
        self.ran = self.ran.max(self.pending.take());
    }

    fn answer(&mut self, at: Option<&str>) {
        let answered_at = at.and_then(|at| at.parse::<jiff::Timestamp>().ok());
        if answered_at.is_none_or(|answered_at| self.pending <= Some(answered_at)) {
            self.settle();
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ClaudeResponseStart {
    message_id: String,
    start_ms: Option<u64>,
}

#[derive(Deserialize)]
struct ClaudeInput {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    #[serde(rename = "isSidechain")]
    is_sidechain: Option<bool>,
}

#[derive(Default)]
pub(super) struct MainCacheTail {
    pub(super) last_cache_write: Option<CacheWriteRetention>,
    pub(super) last_request_at: Option<Option<jiff::Timestamp>>,
}

#[derive(Deserialize)]
struct ClaudeApiRequest {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<jiff::Timestamp>,
    #[serde(rename = "querySource")]
    query_source: Option<String>,
}

fn main_request_at(line: &[u8]) -> Option<jiff::Timestamp> {
    if !bytes_contains(line, br#""api-request""#) {
        return None;
    }
    let record = serde_json::from_slice::<ClaudeApiRequest>(line).ok()?;
    (record.kind == "api-request" && record.query_source.as_deref() == Some("repl_main_thread"))
        .then_some(record.timestamp)
        .flatten()
}

fn main_api_error_class(line: &[u8]) -> Option<TurnErrorClass> {
    if !bytes_contains(line, br#""isApiErrorMessage":true"#) {
        return None;
    }
    let entry = serde_json::from_slice::<Value>(line).ok()?;
    let main = entry.get("type").and_then(Value::as_str) == Some("assistant")
        && entry.get("isSidechain").and_then(Value::as_bool) != Some(true);
    main.then(|| {
        let label = super::statusline::turn_error_label(&entry);
        TurnErrorClass::of_provider_error(
            super::statusline::api_error_verdict(
                entry.get("error").and_then(Value::as_str),
                entry.get("apiErrorStatus").and_then(Value::as_u64),
                label.as_deref(),
            ),
            label.as_deref(),
        )
    })
}

pub(super) fn parse(
    path: &Path,
    resume: Option<&SpendCursor>,
    prices: &PriceBook,
    pricing_fingerprint: Option<String>,
    read_requests: bool,
) -> (SpendParse, MainCacheTail) {
    let from_offset = resume.map_or(0, |cursor| cursor.offset);
    let read = match try_read_anchored_transcript(
        path,
        from_offset,
        resume.and_then(|cursor| cursor.anchor),
    ) {
        Ok(read) => read,
        Err(error) => {
            return (
                SpendParse {
                    read_error: Some(error.kind()),
                    ..SpendParse::stalled(resume)
                },
                MainCacheTail::default(),
            );
        }
    };
    if read.content.is_empty() && !read.rewritten && resume.is_some() {
        return (SpendParse::stalled(resume), MainCacheTail::default());
    }
    let mut state: ClaudeSpendState = resume
        .filter(|_| !read.rewritten)
        .map(SpendCursor::state_as)
        .unwrap_or_default();
    state.pricing_fingerprint = pricing_fingerprint;
    let mut entries: Vec<CachedEntry> = Vec::new();
    let mut origin = None;
    let mut unknown_models = BTreeMap::new();
    let mut tail = MainCacheTail::default();

    for line in read.content.split(|&b| b == b'\n') {
        if read_requests && let Some(request_at) = main_request_at(line) {
            state.main_requests.open(request_at);
            tail.last_request_at = Some(state.main_requests.latest());
            continue;
        }
        if read_requests && let Some(class) = main_api_error_class(line) {
            if class.is_limit() && state.main_requests.pending.take().is_some() {
                tail.last_request_at = Some(state.main_requests.latest());
            }
            state.main_requests.settle();
        }
        if bytes_contains(line, br#""user""#)
            && let Ok(input) = serde_json::from_slice::<ClaudeInput>(line)
            && input.kind == "user"
        {
            if input.is_sidechain == Some(true) {
                continue;
            }
            let at = input.timestamp.as_deref().and_then(iso_to_unix_ms);
            state.latest_user_ms = state.latest_user_ms.max(at);
            continue;
        }
        let Some(entry) = priced_entry(line) else {
            continue;
        };
        if read_requests && entry.is_sidechain != Some(true) {
            state.main_requests.answer(entry.timestamp.as_deref());
        }
        let Some(ts) = entry.timestamp.as_deref() else {
            continue;
        };
        let Some(ts_secs) = iso_to_unix_secs(ts) else {
            continue;
        };
        match entry.message.id.as_ref() {
            Some(message_id)
                if state
                    .current_message
                    .as_ref()
                    .is_none_or(|current| current.message_id != *message_id) =>
            {
                state.current_message = Some(ClaudeResponseStart {
                    message_id: message_id.clone(),
                    start_ms: state.latest_user_ms,
                });
            }
            None => state.current_message = None,
            _ => {}
        }
        let usage = &entry.message.usage;
        if let Some(mut main_entry) = usage_entry(
            usage,
            entry.message.model.as_deref(),
            entry.cost_usd,
            UsageEntryMeta {
                ts_secs,
                message_id: entry.message.id.clone(),
                request_id: entry.request_id.clone(),
                is_sidechain: entry.is_sidechain == Some(true),
            },
            prices,
            &mut unknown_models,
        ) {
            if entry.is_sidechain != Some(true)
                && let Some(retention) = cache_write_retention(usage)
            {
                tail.last_cache_write = Some(retention);
            }
            main_entry.timing = state
                .current_message
                .as_ref()
                .and_then(|current| current.start_ms)
                .and_then(|start| iso_to_unix_ms(ts)?.checked_sub(start))
                .and_then(|ms| response_timing(main_entry.output, ms));
            for name in entry
                .message
                .content
                .iter()
                .filter(|block| block.kind.as_deref() == Some("tool_use"))
                .filter_map(|block| block.name.as_deref())
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                main_entry.tool_calls.increment(name);
            }
            if origin.is_none() {
                origin = origin_path(entry.cwd.as_deref());
            }
            entries.push(main_entry);
        }

        for (index, iteration) in usage
            .iterations
            .iter()
            .enumerate()
            .filter(|(_, iteration)| iteration.kind == "advisor_message")
        {
            let Some(model) = iteration
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
            else {
                continue;
            };
            if let Some(advisor_entry) = usage_entry(
                &iteration.usage,
                Some(model),
                None,
                UsageEntryMeta {
                    ts_secs,
                    message_id: entry
                        .message
                        .id
                        .as_ref()
                        .map(|message_id| format!("{message_id}:advisor:{index}")),
                    request_id: entry.request_id.clone(),
                    is_sidechain: entry.is_sidechain == Some(true),
                },
                prices,
                &mut unknown_models,
            ) {
                if origin.is_none() {
                    origin = origin_path(entry.cwd.as_deref());
                }
                entries.push(advisor_entry);
            }
        }
    }

    let mut cursor = SpendCursor::with_state(read.offset, &state);
    cursor.anchor = read.anchor;
    (
        SpendParse {
            entries,
            origin,
            cursor,
            unknown_models,
            update: if read.rewritten {
                SpendUpdate::Rewritten
            } else {
                SpendUpdate::Extend
            },
            read_error: None,
        },
        tail,
    )
}

fn cache_write_retention(usage: &ClaudeUsage) -> Option<CacheWriteRetention> {
    if let Some(split) = &usage.cache_creation {
        if split.ephemeral_5m_input_tokens.unwrap_or(0) > 0 {
            return Some(CacheWriteRetention::FiveMinutes);
        }
        if split.ephemeral_1h_input_tokens.unwrap_or(0) > 0 {
            return Some(CacheWriteRetention::OneHour);
        }
    }
    (usage.cache_creation_input_tokens.unwrap_or(0) > 0).then_some(CacheWriteRetention::Unsplit)
}

struct UsageEntryMeta {
    ts_secs: u64,
    message_id: Option<String>,
    request_id: Option<String>,
    is_sidechain: bool,
}

fn usage_entry(
    usage: &ClaudeUsage,
    model: Option<&str>,
    logged_cost: Option<f64>,
    meta: UsageEntryMeta,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Option<CachedEntry> {
    let split = request_split(usage);
    if split.is_empty() {
        return None;
    }

    let cost_usd = match logged_cost {
        Some(cost) if cost > 0.0 => cost,
        _ => price_split(prices, model?, split, meta.ts_secs, unknown_models)?,
    };

    Some(CachedEntry {
        message_id: meta.message_id.map(String::into_boxed_str),
        request_id: meta.request_id.map(String::into_boxed_str),
        is_sidechain: meta.is_sidechain,
        has_speed: usage.speed.is_some(),
        model: model.map(Into::into),
        ..CachedEntry::new(meta.ts_secs, cost_usd, &split)
    })
}

pub(super) fn request_split(usage: &ClaudeUsage) -> TokenSplit {
    let (cache_5m, cache_1h) = usage
        .cache_creation
        .as_ref()
        .map(|breakdown| {
            (
                breakdown.ephemeral_5m_input_tokens.unwrap_or(0),
                breakdown.ephemeral_1h_input_tokens.unwrap_or(0),
            )
        })
        .filter(|(c5, c1)| *c5 > 0 || *c1 > 0)
        .unwrap_or((usage.cache_creation_input_tokens.unwrap_or(0), 0));
    TokenSplit {
        input: usage.input_tokens.unwrap_or(0),
        output: usage.output_tokens.unwrap_or(0),
        cache_write: cache_5m,
        cache_write_1h: cache_1h,
        cache_read: usage.cache_read_input_tokens.unwrap_or(0),
        fast: usage.speed.as_deref() == Some("fast"),
    }
}

#[cfg(test)]
mod tests;
