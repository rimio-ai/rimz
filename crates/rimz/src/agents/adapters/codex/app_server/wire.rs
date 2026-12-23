use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::agents::adapters::codex::account::{
    UsageCredits, UsageWindow, normalize_credits, normalize_usage, parse_balance,
};
use crate::agents::{AccountUsageSnapshot, RedeemEffect, ResetCredits, non_empty_trimmed};

use super::transport::AppServerErr;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RateLimitsResponse {
    #[serde(default)]
    rate_limits: RateLimitSnapshot,
    #[serde(default)]
    credits: Option<CreditsWire>,
    #[serde(default)]
    rate_limit_reset_credits: Option<ResetCreditsWire>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimitSnapshot {
    #[serde(default)]
    primary: Option<RawWindow>,
    #[serde(default)]
    secondary: Option<RawWindow>,
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    credits: Option<CreditsWire>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreditsWire {
    #[serde(default)]
    balance: Option<Value>,
    #[serde(default, alias = "has_credits")]
    has_credits: Option<bool>,
    #[serde(default)]
    unlimited: Option<bool>,
    #[serde(default, alias = "overage_limit_reached")]
    overage_limit_reached: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWindow {
    #[serde(default)]
    used_percent: Option<i64>,
    #[serde(default)]
    resets_at: Option<i64>,
    #[serde(default)]
    window_duration_mins: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetCreditsWire {
    #[serde(default)]
    available_count: Option<u64>,
    #[serde(default)]
    credits: Option<Vec<ResetCreditWire>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetCreditWire {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    expires_at: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelListResponse {
    #[serde(default)]
    pub(super) data: Vec<RawModel>,
    #[serde(default)]
    pub(super) next_cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawModel {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) model: String,
    #[serde(default)]
    pub(super) display_name: String,
    #[serde(default)]
    pub(super) hidden: bool,
    #[serde(default)]
    pub(super) upgrade: Option<String>,
    #[serde(default)]
    pub(super) supported_reasoning_efforts: Vec<ReasoningEffort>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReasoningEffort {
    pub(super) reasoning_effort: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MatchedModel {
    pub(super) id: String,
    pub(super) display_name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadReadResponse {
    #[serde(default)]
    pub(super) thread: Option<RawThreadSummary>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadListResponse {
    #[serde(default)]
    pub(super) data: Vec<RawThreadSummary>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawThreadSummary {
    #[serde(default)]
    id: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    preview: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ThreadSummary {
    pub(super) preview: Option<String>,
    pub(super) name: Option<String>,
}

pub(super) fn parse_loaded_threads(
    result: &Value,
) -> Result<(Vec<String>, Option<String>), AppServerErr> {
    const ID_LIST_KEYS: [&str; 5] = ["data", "threadIds", "threads", "loadedThreadIds", "ids"];
    for key in ID_LIST_KEYS {
        if let Some(array) = result.get(key).and_then(Value::as_array) {
            return Ok((ids_from_array(array)?, next_cursor(result)?));
        }
    }
    if let Some(array) = result.as_array() {
        return Ok((ids_from_array(array)?, None));
    }
    Err(AppServerErr::Protocol(
        "thread/loaded/list: no recognized thread-id field".to_owned(),
    ))
}

fn next_cursor(result: &Value) -> Result<Option<String>, AppServerErr> {
    match result.get("nextCursor") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(cursor)) if !cursor.is_empty() => Ok(Some(cursor.clone())),
        Some(_) => Err(AppServerErr::Protocol(
            "thread/loaded/list: malformed nextCursor".to_owned(),
        )),
    }
}

fn ids_from_array(array: &[Value]) -> Result<Vec<String>, AppServerErr> {
    array
        .iter()
        .map(|value| {
            extract_thread_id(value).ok_or_else(|| {
                AppServerErr::Protocol(
                    "thread/loaded/list: array entry carries no recognized thread id".to_owned(),
                )
            })
        })
        .collect()
}

fn extract_thread_id(value: &Value) -> Option<String> {
    if let Some(id) = value.as_str() {
        return (!id.is_empty()).then(|| id.to_owned());
    }
    for key in ["id", "threadId", "thread_id"] {
        if let Some(id) = value
            .get(key)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return Some(id.to_owned());
        }
    }
    None
}

pub(super) fn thread_matches_session(thread: &RawThreadSummary, session_id: &str) -> bool {
    thread.id == session_id || thread.session_id.as_deref() == Some(session_id)
}

pub(super) fn thread_summary_from_raw(thread: RawThreadSummary) -> Option<ThreadSummary> {
    let preview = thread.preview.as_deref().and_then(non_empty_trimmed);
    let name = thread.name.as_deref().and_then(non_empty_trimmed);
    (preview.is_some() || name.is_some()).then_some(ThreadSummary { preview, name })
}

pub(super) fn collect_usage(parsed: RateLimitsResponse) -> AccountUsageSnapshot {
    let extra_credits = parsed
        .credits
        .as_ref()
        .and_then(|credits| normalize_credits(credits_input(credits)))
        .or_else(|| {
            parsed
                .rate_limits
                .credits
                .as_ref()
                .and_then(|credits| normalize_credits(credits_input(credits)))
        });
    let reset_credits = collect_reset_credits(&parsed);
    let mut usage = normalize_usage(
        parsed.rate_limits.plan_type,
        [parsed.rate_limits.primary, parsed.rate_limits.secondary]
            .into_iter()
            .flatten()
            .map(|window| UsageWindow {
                used_percentage: window.used_percent.map(|value| value as f64),
                resets_at: window
                    .resets_at
                    .and_then(|secs| Timestamp::from_second(secs).ok()),
                duration_mins: window
                    .window_duration_mins
                    .and_then(|mins| u32::try_from(mins).ok()),
            }),
        None,
    );
    usage.extra_credits = extra_credits;
    usage.reset_credits = reset_credits;
    usage
}

fn credits_input(credits: &CreditsWire) -> UsageCredits {
    UsageCredits {
        has_credits: credits.has_credits,
        unlimited: credits.unlimited,
        overage_limit_reached: credits.overage_limit_reached,
        balance: credits.balance.as_ref().and_then(parse_balance),
    }
}

fn collect_reset_credits(parsed: &RateLimitsResponse) -> Option<ResetCredits> {
    let reset = parsed.rate_limit_reset_credits.as_ref()?;
    let count = reset
        .available_count
        .and_then(|count| u32::try_from(count).ok())?;
    let expiries = reset
        .credits
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|credit| credit.status.as_deref() == Some("available"))
        .filter_map(|credit| credit.expires_at)
        .filter_map(|seconds| Timestamp::from_second(seconds).ok())
        .collect();
    Some(ResetCredits::normalized(
        count,
        expiries,
        RedeemEffect::RestartsWindow,
    ))
}

pub(super) fn codex_version_from_user_agent(user_agent: &str) -> Option<String> {
    user_agent
        .split_whitespace()
        .next()
        .and_then(|token| token.split('/').nth(1))
        .filter(|version| !version.is_empty())
        .map(ToOwned::to_owned)
}
