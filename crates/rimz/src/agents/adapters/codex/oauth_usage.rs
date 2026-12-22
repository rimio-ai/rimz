//! Direct Codex OAuth account-usage probe.
//!
//! Codex's app-server is the low-latency realtime account source. This module
//! supplies the credential-file OAuth account-usage probe: read
//! `~/.codex/auth.json` (honoring `CODEX_HOME`), call the ChatGPT usage
//! endpoint, and normalize the response into RimZ's account-window and
//! paid-usage types. It never writes auth files or refreshes tokens.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

use crate::agents::account::file_mtime_ms;
use crate::agents::context::WindowSource;
use crate::agents::credits::{AccountUsageFault, oauth_http_get, trusted_usage_url, url_host};
use crate::agents::payload::non_empty_trimmed;
use crate::agents::{AccountUsageSnapshot, HttpErrKind, RedeemEffect, ResetCredits};

use super::account::{UsageCredits, UsageWindow, normalize_usage, parse_balance};

use super::CodexAdapter;
use crate::agents::capabilities::LaunchCapability;

const DEFAULT_BASE_URL: &str = "https://chatgpt.com/backend-api";
const OFFICIAL_HOST: &str = "chatgpt.com";

#[derive(Debug, thiserror::Error)]
pub(crate) enum CodexOauthUsageErr {
    #[error("codex OAuth credentials not found")]
    NoCredentials,
    #[error("codex auth file contains only an API key")]
    ApiKeyOnly,
    #[error("reading codex OAuth credentials: {0}")]
    Io(#[from] std::io::Error),
    #[error("parsing codex OAuth credentials, config, or usage response: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("codex chatgpt_base_url refused (host {host})")]
    UntrustedBaseUrl { host: String },
    #[error("codex OAuth usage HTTP {kind} (host {host})")]
    Http { kind: HttpErrKind, host: String },
}

impl crate::agents::credits::AccountUsageReportable for CodexOauthUsageErr {
    /// Which fault this failure is: only a transient one reports off-box. Absent or API-key-only
    /// credentials and a locally refused base URL are settled states, not
    /// faults; provider 401 and 403 responses are settled auth verdicts too.
    /// Parse and other HTTP failures are.
    fn fault(&self) -> AccountUsageFault {
        if matches!(
            self,
            Self::NoCredentials | Self::ApiKeyOnly | Self::UntrustedBaseUrl { .. }
        ) || matches!(
            self,
            Self::Http {
                kind: HttpErrKind::Status(401 | 403),
                ..
            }
        ) {
            AccountUsageFault::NoCredentials
        } else {
            AccountUsageFault::Transient
        }
    }
}

type Result<T> = std::result::Result<T, CodexOauthUsageErr>;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct CodexOauthCredentials {
    access_token: String,
    account_id: Option<String>,
}

impl CodexOauthCredentials {
    pub(super) fn account_usage_identity(&self) -> crate::agents::AccountUsageIdentity {
        crate::agents::AccountUsageIdentity {
            account_key: self.account_id.clone(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct CodexConfig {
    #[serde(default)]
    chatgpt_base_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UsageWire {
    plan_type: Option<String>,
    rate_limit: Option<RateLimitWire>,
    credits: Option<CreditsWire>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RateLimitWire {
    primary_window: Option<WindowWire>,
    secondary_window: Option<WindowWire>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WindowWire {
    used_percent: Option<f64>,
    reset_at: Option<i64>,
    limit_window_seconds: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CreditsWire {
    balance: Option<Value>,
    has_credits: Option<bool>,
    unlimited: Option<bool>,
    overage_limit_reached: Option<bool>,
}

pub(super) fn probe_usage(
    login_env: &BTreeMap<String, String>,
) -> crate::agents::AccountUsageProbe {
    let Some(home) = CodexAdapter.config_home(login_env) else {
        return crate::agents::AccountUsageProbe::NoCredentials(Default::default());
    };
    let auth_path = home.join("auth.json");
    let credentials_stamp = file_mtime_ms(&auth_path);
    let (identity, result) = match configured_base_url(&home).and_then(|base_url| {
        load_credentials_from(&auth_path).map(|credentials| (base_url, credentials))
    }) {
        Ok((base_url, credentials)) => (
            crate::agents::AccountUsageIdentity {
                credentials_stamp,
                ..credentials.account_usage_identity()
            },
            fetch_usage_with_url(&usage_url(base_url.as_deref()), &credentials).map(
                |mut snapshot| {
                    snapshot.reset_credits =
                        fetch_reset_credits(&reset_credits_url(base_url.as_deref()), &credentials)
                            .ok();
                    snapshot
                },
            ),
        ),
        Err(err) => (
            crate::agents::AccountUsageIdentity {
                credentials_stamp,
                ..Default::default()
            },
            Err(err),
        ),
    };
    crate::agents::credits::map_account_usage_probe(result, identity, "codex")
}

fn load_oauth_credentials(login_env: &BTreeMap<String, String>) -> Option<CodexOauthCredentials> {
    let home = CodexAdapter.config_home(login_env)?;
    load_credentials_from(&home.join("auth.json")).ok()
}

/// The identity `probe_usage` reports for `login_env`'s credentials, from the
/// local `auth.json` alone: the account id it names and its mtime.
pub(super) fn credentials_identity(
    login_env: &BTreeMap<String, String>,
) -> crate::agents::AccountUsageIdentity {
    let credentials_stamp = credentials_stamp(login_env);
    let account_key = load_oauth_credentials(login_env).and_then(|c| c.account_id);
    crate::agents::AccountUsageIdentity {
        account_key,
        credentials_stamp,
        ..Default::default()
    }
}

/// Whether `login_env`'s `auth.json` selects a ChatGPT OAuth login whose
/// `account/rateLimits/read` is expected to succeed. Mirrors upstream
/// `AuthDotJson::resolved_mode` / `parse_codex_auth` precedence so a file
/// holding both an API key and tokens is not misread as OAuth when API-key mode
/// is active.
pub(super) fn has_oauth_credentials(login_env: &BTreeMap<String, String>) -> bool {
    let Some(home) = CodexAdapter.config_home(login_env) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(home.join("auth.json")) else {
        return false;
    };
    let Ok(auth) = serde_json::from_slice::<super::account::CodexAuth>(&bytes) else {
        return false;
    };
    let has_token = auth
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.access_token.as_deref())
        .and_then(non_empty_trimmed)
        .is_some();
    match auth.auth_mode.as_deref() {
        Some("chatgpt" | "chatgptAuthTokens") => has_token,
        Some(_) => false,
        None => {
            let has_api_key = auth
                .openai_api_key
                .as_deref()
                .is_some_and(|key| !key.is_empty());
            !has_api_key && has_token
        }
    }
}

pub(super) fn credentials_stamp(login_env: &BTreeMap<String, String>) -> Option<u64> {
    file_mtime_ms(&CodexAdapter.config_home(login_env)?.join("auth.json"))
}

/// Run `read` under the identity of `login_env`'s credentials, taken before it.
/// The reading is dropped when `auth.json` moved during the read, since the
/// identity then no longer says whose it is.
pub(super) fn read_under_identity<T>(
    login_env: &BTreeMap<String, String>,
    read: impl FnOnce() -> Option<T>,
) -> Option<(crate::agents::AccountUsageIdentity, T)> {
    let identity = credentials_identity(login_env);
    let reading = read()?;
    (credentials_stamp(login_env) == identity.credentials_stamp).then_some((identity, reading))
}

pub(super) fn load_configured_credentials(
    login_env: &BTreeMap<String, String>,
) -> Result<(CodexOauthCredentials, Option<String>)> {
    let home = CodexAdapter
        .config_home(login_env)
        .ok_or(CodexOauthUsageErr::NoCredentials)?;
    let base_url = configured_base_url(&home)?;
    let credentials = load_credentials_from(&home.join("auth.json"))?;
    Ok((credentials, base_url))
}

pub(in crate::agents) fn fetch_usage_with_token(
    access_token: &str,
    account_id: Option<&str>,
) -> Result<AccountUsageSnapshot> {
    fetch_usage_with_url(
        &usage_url(None),
        &CodexOauthCredentials {
            access_token: access_token.to_owned(),
            account_id: account_id.map(ToOwned::to_owned),
        },
    )
}

fn load_credentials_from(path: &Path) -> Result<CodexOauthCredentials> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(CodexOauthUsageErr::NoCredentials);
        }
        Err(err) => return Err(CodexOauthUsageErr::Io(err)),
    };
    parse_credentials(&bytes)
}

fn parse_credentials(bytes: &[u8]) -> Result<CodexOauthCredentials> {
    let auth = serde_json::from_slice::<super::account::CodexAuth>(bytes)?;
    if auth
        .openai_api_key
        .as_deref()
        .is_some_and(|key| !key.is_empty())
        && auth.tokens.is_none()
    {
        return Err(CodexOauthUsageErr::ApiKeyOnly);
    }
    let Some(tokens) = auth.tokens else {
        return Err(CodexOauthUsageErr::NoCredentials);
    };
    let Some(access_token) = tokens.access_token.as_deref().and_then(non_empty_trimmed) else {
        return Err(CodexOauthUsageErr::NoCredentials);
    };
    Ok(CodexOauthCredentials {
        access_token,
        account_id: tokens.account_id.as_deref().and_then(non_empty_trimmed),
    })
}

fn configured_base_url(home: &Path) -> Result<Option<String>> {
    let path = home.join("config.toml");
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let config: CodexConfig = toml::from_str(&text)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
            let base_url = config.chatgpt_base_url.filter(|url| !url.trim().is_empty());
            if let Some(base_url) = base_url.as_deref()
                && !trusted_usage_url(base_url, OFFICIAL_HOST)
            {
                return Err(CodexOauthUsageErr::UntrustedBaseUrl {
                    host: url_host(base_url).to_owned(),
                });
            }
            Ok(base_url)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CodexOauthUsageErr::Io(err)),
    }
}

pub(super) fn usage_url(chatgpt_base_url: Option<&str>) -> String {
    endpoint_url(chatgpt_base_url, "usage")
}

pub(super) fn reset_credits_url(chatgpt_base_url: Option<&str>) -> String {
    endpoint_url(chatgpt_base_url, "rate-limit-reset-credits")
}

fn consume_url(chatgpt_base_url: Option<&str>) -> String {
    endpoint_url(chatgpt_base_url, "rate-limit-reset-credits/consume")
}

fn endpoint_url(chatgpt_base_url: Option<&str>, endpoint: &str) -> String {
    let base = chatgpt_base_url
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/');
    if base.ends_with("/backend-api") || base.contains("/backend-api/") {
        format!("{base}/wham/{endpoint}")
    } else {
        format!("{base}/api/codex/{endpoint}")
    }
}

pub(super) fn fetch_usage_with_url(
    url: &str,
    credentials: &CodexOauthCredentials,
) -> Result<AccountUsageSnapshot> {
    let observed_at = crate::agents::account::probe_now();
    let body = http_get(url, credentials)?;
    let mut snapshot = parse_usage_response(&body)?;
    snapshot.rate_limits = snapshot
        .rate_limits
        .map(|limits| limits.stamped_at(observed_at));
    Ok(snapshot)
}

fn http_get(url: &str, credentials: &CodexOauthCredentials) -> Result<String> {
    let headers = http_headers(credentials);
    oauth_http_get(url, &headers, "codex: fetching OAuth account usage").map_err(|error| {
        CodexOauthUsageErr::Http {
            kind: error.kind,
            host: error.host,
        }
    })
}

fn http_headers(credentials: &CodexOauthCredentials) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        (
            "Authorization",
            format!("Bearer {}", credentials.access_token),
        ),
        ("Accept", "application/json".to_owned()),
    ];
    if let Some(account_id) = &credentials.account_id {
        headers.push(("ChatGPT-Account-Id", account_id.clone()));
    }
    headers
}

fn parse_usage_response(body: &str) -> Result<AccountUsageSnapshot> {
    Ok(serde_json::from_str::<UsageWire>(body)?.into_account_usage())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ResetCreditsWire {
    credits: Vec<ResetCreditWire>,
    available_count: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ResetCreditWire {
    id: Option<String>,
    status: Option<String>,
    expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResetCreditDetail {
    id: Option<String>,
    expires_at: Option<Timestamp>,
}

fn parse_reset_credit_response(body: &str) -> Result<(Option<u32>, Vec<ResetCreditDetail>)> {
    let wire = serde_json::from_str::<ResetCreditsWire>(body)?;
    let details = wire
        .credits
        .into_iter()
        .filter(|credit| credit.status.as_deref() == Some("available"))
        .map(|credit| ResetCreditDetail {
            id: credit.id,
            expires_at: credit
                .expires_at
                .as_deref()
                .and_then(|expires_at| expires_at.parse::<Timestamp>().ok()),
        })
        .collect();
    Ok((wire.available_count, details))
}

fn parse_reset_credits(body: &str) -> Result<ResetCredits> {
    let (available_count, details) = parse_reset_credit_response(body)?;
    Ok(summarize_reset_credits(available_count, &details))
}

fn summarize_reset_credits(
    available_count: Option<u32>,
    details: &[ResetCreditDetail],
) -> ResetCredits {
    let fallback_count = details.len().min(u32::MAX as usize) as u32;
    ResetCredits::normalized(
        available_count.unwrap_or(fallback_count),
        details
            .iter()
            .filter_map(|credit| credit.expires_at)
            .collect(),
        RedeemEffect::RestartsWindow,
    )
}

pub(super) fn select_reset_credit_id(details: &[ResetCreditDetail]) -> Option<&str> {
    details
        .iter()
        .filter_map(|detail| detail.expires_at.map(|expiry| (expiry, detail)))
        .min_by_key(|(expiry, _)| *expiry)
        .map(|(_, detail)| detail)
        .or_else(|| details.first())
        .and_then(|detail| detail.id.as_deref())
}

fn fetch_reset_credits(url: &str, credentials: &CodexOauthCredentials) -> Result<ResetCredits> {
    let body = http_get(url, credentials)?;
    parse_reset_credits(&body)
}

pub(super) fn fetch_reset_credit_state(
    url: &str,
    credentials: &CodexOauthCredentials,
) -> Result<(ResetCredits, Vec<ResetCreditDetail>)> {
    let body = http_get(url, credentials)?;
    let (available_count, details) = parse_reset_credit_response(&body)?;
    let summary = summarize_reset_credits(available_count, &details);
    Ok((summary, details))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConsumeCode {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(super) struct ConsumeOutcome {
    pub(super) code: ConsumeCode,
    #[serde(default)]
    pub(super) windows_reset: i64,
}

#[derive(Serialize)]
struct ConsumeRequest<'a> {
    redeem_request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    credit_id: Option<&'a str>,
}

pub(super) fn consume_reset_credit(
    credentials: &CodexOauthCredentials,
    base_url: Option<&str>,
    redeem_request_id: &str,
    credit_id: Option<&str>,
) -> Result<ConsumeOutcome> {
    let url = consume_url(base_url);
    let headers = http_headers(credentials);
    let body = crate::agents::credits::oauth_http_post_json(
        &url,
        &headers,
        &ConsumeRequest {
            redeem_request_id,
            credit_id,
        },
        "codex: consuming rate-limit reset credit",
    )
    .map_err(|error| CodexOauthUsageErr::Http {
        kind: error.kind,
        host: error.host,
    })?;
    Ok(serde_json::from_str(&body)?)
}

impl UsageWire {
    fn into_account_usage(self) -> AccountUsageSnapshot {
        let rate_limit = self.rate_limit.unwrap_or_default();
        let windows = [rate_limit.primary_window, rate_limit.secondary_window]
            .into_iter()
            .flatten()
            .map(|window| UsageWindow {
                used_percentage: window.used_percent,
                resets_at: window
                    .reset_at
                    .and_then(|seconds| Timestamp::from_second(seconds).ok()),
                duration_mins: window
                    .limit_window_seconds
                    .and_then(|seconds| u32::try_from(seconds / 60).ok()),
                scope: None,
                source: WindowSource::Authoritative,
            });
        let credits = self.credits.map(|credits| UsageCredits {
            has_credits: credits.has_credits,
            unlimited: credits.unlimited,
            overage_limit_reached: credits.overage_limit_reached,
            balance: credits.balance.as_ref().and_then(parse_balance),
        });
        normalize_usage(self.plan_type, windows, credits)
    }
}

#[cfg(test)]
#[path = "tests/oauth_usage.rs"]
mod tests;
