use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::AccountUsageIdentity;
use crate::agents::account::{AccountUsageKey, WindowSpan};
use crate::agents::context::{AgentRateLimits, ProviderAccountScope};
use crate::ids::LoginKey;

pub(crate) const CREDITS_DISPLAY_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct CreditsCache {
    pub refreshed_at_ms: u64,
    pub logins: BTreeMap<LoginKey, ProviderCreditsEntry>,
    #[serde(
        default,
        deserialize_with = "AccountUsageKey::deserialize_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub scoped: BTreeMap<AccountUsageKey, ProviderCreditsEntry>,
}

impl CreditsCache {
    pub(crate) fn get(&self, key: &AccountUsageKey) -> Option<&ProviderCreditsEntry> {
        if key.scope.is_kind_wide() {
            return self.logins.get(&key.login);
        }
        self.scoped.get(key).or_else(|| {
            self.logins
                .get(&key.login)
                .filter(|entry| entry.scope == key.scope)
        })
    }

    pub(crate) fn current(&self, key: &LoginKey, now: Timestamp) -> Option<&ProviderCreditsEntry> {
        self.logins.get(key).filter(|entry| {
            entry_is_displayable(entry, now.as_millisecond().max(0) as u64)
                && entry.scope.is_kind_wide()
                && !matches!(entry.entitlement, Entitlement::Lapsed { .. })
        })
    }

    pub(crate) fn paid_usage_carries(&self, key: &LoginKey, now: Timestamp) -> bool {
        self.current(key, now)
            .and_then(|entry| entry.extra_credits.as_ref())
            .is_some_and(ExtraCredits::is_usable)
    }

    #[cfg(test)]
    pub(crate) fn with_extra_credits(
        key: LoginKey,
        extra_credits: ExtraCredits,
        entitlement: Entitlement,
        now: Timestamp,
    ) -> Self {
        let observed_at_ms = now.as_millisecond().max(0) as u64;
        Self {
            refreshed_at_ms: observed_at_ms,
            logins: BTreeMap::from([(
                key,
                ProviderCreditsEntry {
                    entitlement,
                    observed_at_ms,
                    ok: true,
                    extra_credits: Some(extra_credits),
                    ..Default::default()
                },
            )]),
            scoped: BTreeMap::new(),
        }
    }

    pub(crate) fn entry_mut(&mut self, key: &AccountUsageKey) -> &mut ProviderCreditsEntry {
        if self.logins.get(&key.login).is_some_and(|entry| {
            !entry.scope.is_kind_wide() && (key.scope.is_kind_wide() || entry.scope == key.scope)
        }) && let Some(legacy) = self.logins.remove(&key.login)
        {
            self.scoped
                .entry(AccountUsageKey::new(
                    key.login.clone(),
                    legacy.scope.clone(),
                ))
                .or_insert(legacy);
        }
        if key.scope.is_kind_wide() {
            return self.logins.entry(key.login.clone()).or_default();
        }
        self.scoped
            .entry(key.clone())
            .or_insert_with(|| ProviderCreditsEntry {
                scope: key.scope.clone(),
                ..Default::default()
            })
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ProviderCreditsEntry {
    #[serde(default)]
    pub scope: ProviderAccountScope,
    #[serde(default)]
    pub entitlement: Entitlement,
    pub observed_at_ms: u64,
    #[serde(default)]
    pub oauth_read_at_ms: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub oauth_floor_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_read_hint: Option<AccountUsageIdentity>,
    #[serde(default)]
    pub auth_settled: bool,
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_stamp: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_credits: Option<ExtraCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Vec<WalletBalance>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_query_claim: Option<DirectQueryClaim>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DirectQueryClaim {
    pub nonce: Uuid,
    pub claimed_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<AccountUsageIdentity>,
    pub requested_scope: ProviderAccountScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_stamp: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_account_key: Option<String>,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

pub(crate) fn read_credits_cache(path: &Path) -> CreditsCache {
    crate::disk::atomic::read_json_cache(path)
}

pub(crate) fn entry_is_displayable(entry: &ProviderCreditsEntry, now_ms: u64) -> bool {
    entry.ok
        && now_ms.saturating_sub(entry.observed_at_ms) <= CREDITS_DISPLAY_MAX_AGE.as_millis() as u64
}

pub(crate) fn oauth_usage_offline() -> bool {
    #[cfg(test)]
    if http_replay::is_active() || crate::proc::replay::is_active() {
        return false;
    }
    crate::utils::env::flag_enabled("RIMZ_OAUTH_USAGE_OFFLINE")
}

#[cfg(test)]
pub(crate) mod http_replay {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::{HttpErrKind, OAuthHttpErr, http_error, url_host};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct CapturedHttp {
        pub status: u16,
        pub body: String,
    }

    type HttpTable = BTreeMap<String, CapturedHttp>;

    thread_local! {
        static CAPTURE: RefCell<Option<HttpTable>> = const { RefCell::new(None) };
    }

    pub(crate) struct ReplayHttpGuard {
        previous: Option<HttpTable>,
    }

    impl Drop for ReplayHttpGuard {
        fn drop(&mut self) {
            CAPTURE.with(|cell| {
                *cell.borrow_mut() = self.previous.take();
            });
        }
    }

    pub(crate) fn is_active() -> bool {
        CAPTURE.with(|cell| cell.borrow().is_some())
    }

    pub(crate) fn enter(responses: HttpTable) -> ReplayHttpGuard {
        let previous = CAPTURE.with(|cell| cell.borrow_mut().replace(responses));
        ReplayHttpGuard { previous }
    }

    pub(super) fn try_capture(url: &str) -> Option<std::result::Result<String, OAuthHttpErr>> {
        CAPTURE.with(|cell| {
            let borrow = cell.borrow();
            let table = borrow.as_ref()?;
            Some(match table.get(url) {
                Some(captured) if captured.status == 200 => Ok(captured.body.clone()),
                Some(captured) => Err(OAuthHttpErr {
                    kind: HttpErrKind::Status(captured.status),
                    host: url_host(url).to_owned(),
                    body: captured.body.clone(),
                }),
                None => Err(http_error(url, HttpErrKind::Transport)),
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HttpErrKind {
    Status(u16),
    Transport,
    Body,
}

impl std::fmt::Display for HttpErrKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "status {code}"),
            Self::Transport => f.write_str("transport"),
            Self::Body => f.write_str("body"),
        }
    }
}

impl HttpErrKind {
    pub(super) fn is_auth_rejected(&self) -> bool {
        matches!(self, Self::Status(401 | 403))
    }

    fn is_transient(&self) -> bool {
        matches!(self, Self::Transport | Self::Body | Self::Status(500..=599))
    }
}

pub(super) struct OAuthHttpErr {
    pub kind: HttpErrKind,
    pub host: String,
    pub body: String,
}

impl std::fmt::Debug for OAuthHttpErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthHttpErr")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

pub(super) fn url_host(url: &str) -> &str {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

pub(super) fn trusted_usage_url(url: &str, official_host: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) if domain.eq_ignore_ascii_case("localhost") => true,
        Some(url::Host::Domain(domain)) => {
            parsed.scheme() == "https"
                && parsed.port().is_none()
                && domain.eq_ignore_ascii_case(official_host)
        }
        None => false,
    }
}

pub(crate) const OAUTH_HTTP_TIMEOUT_SECS: u64 = 5;
const OAUTH_HTTP_MAX_BYTES: u64 = 512 * 1024;
const OAUTH_HTTP_ATTEMPTS: u32 = 3;
const OAUTH_HTTP_RETRY_BACKOFF_MS: u64 = 300;
const OAUTH_HTTP_RETRY_BACKOFF: Duration = Duration::from_millis(OAUTH_HTTP_RETRY_BACKOFF_MS);
#[cfg(test)]
pub(crate) const OAUTH_HTTP_MAX_DURATION: Duration = Duration::from_millis(
    OAUTH_HTTP_TIMEOUT_SECS * 1_000 * OAUTH_HTTP_ATTEMPTS as u64
        + OAUTH_HTTP_RETRY_BACKOFF_MS
            * OAUTH_HTTP_ATTEMPTS as u64
            * (OAUTH_HTTP_ATTEMPTS as u64 - 1)
            / 2,
);

pub(super) fn oauth_http_get(
    url: &str,
    headers: &[(&str, String)],
    breadcrumb: &str,
) -> std::result::Result<String, OAuthHttpErr> {
    oauth_http_request(url, headers, None, breadcrumb)
}

pub(super) fn oauth_http_post_json<T: Serialize>(
    url: &str,
    headers: &[(&str, String)],
    body: &T,
    breadcrumb: &str,
) -> std::result::Result<String, OAuthHttpErr> {
    let body = serde_json::to_vec(body).map_err(|_| http_error(url, HttpErrKind::Body))?;
    oauth_http_request(url, headers, Some(&body), breadcrumb)
}

fn log_oauth_breadcrumb(url: &str, breadcrumb: &str) {
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        host = %url_host(url),
        "{}",
        breadcrumb,
    );
}

pub(super) fn oauth_http_get_once(
    url: &str,
    headers: &[(&str, String)],
    breadcrumb: &str,
) -> std::result::Result<String, OAuthHttpErr> {
    log_oauth_breadcrumb(url, breadcrumb);
    oauth_http_request_once(url, headers, None)
}

pub(super) fn oauth_http_post_json_once<T: Serialize>(
    url: &str,
    headers: &[(&str, String)],
    body: &T,
    breadcrumb: &str,
) -> std::result::Result<String, OAuthHttpErr> {
    log_oauth_breadcrumb(url, breadcrumb);
    let body = serde_json::to_vec(body).map_err(|_| http_error(url, HttpErrKind::Body))?;
    oauth_http_request_once(url, headers, Some(&body))
}

fn oauth_http_request(
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    breadcrumb: &str,
) -> std::result::Result<String, OAuthHttpErr> {
    log_oauth_breadcrumb(url, breadcrumb);

    let mut result = oauth_http_request_once(url, headers, body);
    #[cfg(test)]
    if http_replay::is_active() {
        return result;
    }
    for attempt in 1..OAUTH_HTTP_ATTEMPTS {
        match &result {
            Err(error) if error.kind.is_transient() => {
                tracing::debug!(host = %error.host, attempt, kind = %error.kind, "OAuth usage HTTP retry");
                std::thread::sleep(OAUTH_HTTP_RETRY_BACKOFF * attempt);
                result = oauth_http_request_once(url, headers, body);
            }
            _ => break,
        }
    }
    result
}

fn oauth_http_request_once(
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
) -> std::result::Result<String, OAuthHttpErr> {
    #[cfg(test)]
    if let Some(captured) = http_replay::try_capture(url) {
        return captured;
    }
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(OAUTH_HTTP_TIMEOUT_SECS)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut request = ureq::http::Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(url);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    if body.is_some() {
        request = request.header("Content-Type", "application/json");
    }
    fn send(
        agent: &ureq::Agent,
        request: std::result::Result<ureq::http::Request<impl ureq::AsSendBody>, ureq::http::Error>,
    ) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        agent.run(request?)
    }
    let mut response = match body {
        Some(body) => send(&agent, request.body(body)),
        None => send(&agent, request.body(())),
    }
    .map_err(|_| http_error(url, HttpErrKind::Transport))?;
    let status = response.status().as_u16();
    let response_body = response
        .body_mut()
        .with_config()
        .limit(OAUTH_HTTP_MAX_BYTES)
        .read_to_string()
        .map_err(|_| http_error(url, HttpErrKind::Body));
    if status != 200 {
        return Err(OAuthHttpErr {
            body: response_body.unwrap_or_default(),
            ..http_error(url, HttpErrKind::Status(status))
        });
    }
    response_body
}

fn http_error(url: &str, kind: HttpErrKind) -> OAuthHttpErr {
    OAuthHttpErr {
        kind,
        host: url_host(url).to_owned(),
        body: String::new(),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountUsageSnapshot {
    pub rate_limits: Option<AgentRateLimits>,
    pub extra_credits: Option<ExtraCredits>,
    pub reset_credits: Option<ResetCredits>,
    pub balance: Option<Vec<WalletBalance>>,
    pub plan: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WalletBalance {
    pub currency: String,
    pub amount: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bonus: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "ExtraCreditsWire", into = "ExtraCreditsWire")]
pub enum ExtraCredits {
    Disabled,
    Unlimited,
    Known {
        used_usd: Option<f64>,
        remaining_usd: Option<f64>,
        limit_usd: Option<f64>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExtraCreditsWire {
    Disabled,
    Known {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        used_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unlimited: Option<bool>,
    },
}

impl From<ExtraCreditsWire> for ExtraCredits {
    fn from(credits: ExtraCreditsWire) -> Self {
        match credits {
            ExtraCreditsWire::Disabled => Self::Disabled,
            ExtraCreditsWire::Known {
                unlimited: Some(true),
                ..
            } => Self::Unlimited,
            ExtraCreditsWire::Known {
                used_usd,
                remaining_usd,
                limit_usd,
                ..
            } => Self::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            },
        }
    }
}

impl From<ExtraCredits> for ExtraCreditsWire {
    fn from(credits: ExtraCredits) -> Self {
        match credits {
            ExtraCredits::Disabled => Self::Disabled,
            ExtraCredits::Unlimited => Self::Known {
                used_usd: None,
                remaining_usd: None,
                limit_usd: None,
                unlimited: Some(true),
            },
            ExtraCredits::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            } => Self::Known {
                used_usd,
                remaining_usd,
                limit_usd,
                unlimited: None,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResetCredits {
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soonest_expiry: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expiries: Vec<Timestamp>,
    #[serde(default = "RedeemEffect::restarts_window")]
    pub effect: RedeemEffect,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<ResetGrant>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetGrant {
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clears: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub usable_now: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_requires_limit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedeemRefusal {
    Cooldown(Timestamp),
    NoGrantSelected,
    Paused,
    Empty,
    NotStarted,
    Expired,
    LimitOnly,
    NotUsable,
}

impl RedeemRefusal {
    pub(super) fn of(
        cooldown_until: Option<Timestamp>,
        selected: Option<&ResetGrant>,
        at_limit: bool,
        now: Timestamp,
    ) -> Option<Self> {
        if let Some(until) = cooldown_until.filter(|until| *until > now) {
            return Some(Self::Cooldown(until));
        }
        let Some(grant) = selected else {
            return Some(Self::NoGrantSelected);
        };
        Some(if grant.paused {
            Self::Paused
        } else if grant.count == 0 {
            Self::Empty
        } else if grant.starts_at.is_some_and(|start| start > now) {
            Self::NotStarted
        } else if grant.expiry.is_some_and(|end| end < now) {
            Self::Expired
        } else if !grant.usable_now {
            if grant.use_requires_limit && !at_limit {
                Self::LimitOnly
            } else {
                Self::NotUsable
            }
        } else {
            return None;
        })
    }
}

impl ResetGrant {
    pub fn clears_window(&self, duration_mins: u32) -> bool {
        let token = if duration_mins == WindowSpan::FiveHour.minutes() {
            "five_hour"
        } else if duration_mins == WindowSpan::SevenDay.minutes() {
            "seven_day"
        } else {
            return false;
        };
        self.clears.iter().any(|clear| clear == token)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedeemEffect {
    RestartsWindow,
    KeepsSchedule,
}

impl RedeemEffect {
    fn restarts_window() -> Self {
        Self::RestartsWindow
    }
}

impl ResetCredits {
    pub(super) fn normalized(
        count: u32,
        mut expiries: Vec<Timestamp>,
        effect: RedeemEffect,
    ) -> Self {
        expiries.sort_unstable();
        Self {
            count,
            soonest_expiry: expiries.first().copied(),
            expiries,
            effect,
            grants: Vec::new(),
        }
    }

    pub(super) fn from_grants(mut grants: Vec<ResetGrant>, effect: RedeemEffect) -> Self {
        grants.retain(|grant| grant.count > 0);
        sort_by_deadline(&mut grants);
        let count = grants
            .iter()
            .fold(0_u32, |sum, grant| sum.saturating_add(grant.count));
        let expiries = grants
            .iter()
            .filter_map(|grant| Some(std::iter::repeat_n(grant.expiry?, grant.count as usize)))
            .flatten()
            .collect();
        Self {
            grants,
            ..Self::normalized(count, expiries, effect)
        }
    }

    pub fn accounted(&self) -> Vec<ResetGrant> {
        let mut grants = if self.grants.is_empty() {
            let mut expiries = if self.expiries.is_empty() {
                self.soonest_expiry.into_iter().collect()
            } else {
                self.expiries.clone()
            };
            expiries.sort_unstable();
            expiries.truncate(self.count as usize);
            expiries
                .into_iter()
                .map(|expiry| ResetGrant {
                    count: 1,
                    expiry: Some(expiry),
                    ..Default::default()
                })
                .collect()
        } else {
            self.grants.clone()
        };
        let listed = grants
            .iter()
            .fold(0_u32, |sum, grant| sum.saturating_add(grant.count));
        if let Some(rest) = self.count.checked_sub(listed).filter(|rest| *rest > 0) {
            grants.push(ResetGrant {
                count: rest,
                ..Default::default()
            });
        }
        sort_by_deadline(&mut grants);
        grants
    }

    pub fn refusal(&self, at_limit: bool, now: Timestamp) -> Option<RedeemRefusal> {
        let selected = self.selected_grant();
        RedeemRefusal::of(
            selected.and_then(|grant| grant.cooldown_until),
            selected,
            at_limit,
            now,
        )
    }

    pub fn selected_grant(&self) -> Option<&ResetGrant> {
        self.grants.iter().find(|grant| grant.selected)
    }
}

fn sort_by_deadline(grants: &mut [ResetGrant]) {
    grants.sort_by_key(|grant| (grant.expiry.is_none(), grant.expiry));
}

impl ExtraCredits {
    pub fn known(
        used_usd: Option<f64>,
        remaining_usd: Option<f64>,
        limit_usd: Option<f64>,
    ) -> Self {
        Self::Known {
            used_usd: clean_usd(used_usd),
            remaining_usd: clean_usd(remaining_usd),
            limit_usd: clean_usd(limit_usd),
        }
    }

    pub(crate) fn with_limit_if_missing(self, fallback_limit_usd: Option<f64>) -> Self {
        match self {
            Self::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            } => Self::Known {
                used_usd,
                remaining_usd,
                limit_usd: limit_usd.or_else(|| clean_usd(fallback_limit_usd)),
            },
            Self::Unlimited => Self::Unlimited,
            Self::Disabled => Self::Disabled,
        }
    }

    pub(crate) fn is_disabled(&self) -> bool {
        matches!(self, Self::Disabled)
    }

    fn is_exhausted(&self) -> bool {
        match self {
            Self::Unlimited => false,
            Self::Disabled => true,
            Self::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            } => {
                remaining_usd.is_some_and(|remaining| remaining <= 0.0)
                    || used_usd
                        .zip(*limit_usd)
                        .is_some_and(|(used, limit)| limit > 0.0 && used >= limit)
            }
        }
    }

    pub(crate) fn is_usable(&self) -> bool {
        !self.is_disabled() && !self.is_exhausted()
    }

    pub(crate) fn remaining_percentage(&self) -> Option<u8> {
        match self {
            Self::Unlimited => None,
            Self::Disabled => Some(0),
            Self::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            } => {
                let limit = limit_usd.filter(|limit| *limit > 0.0)?;
                let remaining = if let Some(remaining) = remaining_usd {
                    *remaining
                } else {
                    limit - (*used_usd)?
                };
                Some(((remaining.max(0.0).min(limit) / limit) * 100.0).round() as u8)
            }
        }
    }

    pub(crate) fn remaining_usd_left(&self) -> Option<f64> {
        match self {
            Self::Unlimited => None,
            Self::Disabled => Some(0.0),
            Self::Known {
                used_usd,
                remaining_usd,
                limit_usd,
            } => remaining_usd.or_else(|| {
                limit_usd
                    .zip(*used_usd)
                    .map(|(limit, used)| (limit - used).max(0.0))
            }),
        }
    }

    pub(crate) fn limit_usd(&self) -> Option<f64> {
        match self {
            Self::Known { limit_usd, .. } => *limit_usd,
            Self::Unlimited => None,
            Self::Disabled => Some(0.0),
        }
    }
}

fn clean_usd(value: Option<f64>) -> Option<f64> {
    value
        .filter(|value| value.is_finite())
        .map(|value| value.max(0.0))
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccountUsageProbe {
    Found {
        identity: AccountUsageIdentity,
        snapshot: AccountUsageSnapshot,
    },
    NoCredentials(AccountUsageIdentity),
    NotEntitled(AccountUsageIdentity),
    Failed(AccountUsageIdentity),
    Unsupported,
}

pub(super) trait AccountUsageReportable {
    fn fault(&self) -> AccountUsageFault;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AccountUsageFault {
    Transient,
    NoCredentials,
    NotEntitled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entitlement {
    #[default]
    Ok,
    Lapsed {
        since_ms: u64,
    },
}

pub(super) fn map_account_usage_probe<E>(
    result: std::result::Result<AccountUsageSnapshot, E>,
    identity: AccountUsageIdentity,
    provider: &'static str,
) -> AccountUsageProbe
where
    E: AccountUsageReportable + std::error::Error + 'static,
{
    match result {
        Ok(snapshot) => AccountUsageProbe::Found { identity, snapshot },
        Err(err) => match err.fault() {
            AccountUsageFault::Transient => {
                tracing::warn!(
                    tags.operation = "oauth_usage",
                    tags.provider = provider,
                    error = &err as &dyn std::error::Error,
                    "OAuth account usage fetch failed",
                );
                AccountUsageProbe::Failed(identity)
            }
            AccountUsageFault::NoCredentials => {
                tracing::debug!(error = %err, provider, "OAuth account usage unavailable");
                AccountUsageProbe::NoCredentials(identity)
            }
            AccountUsageFault::NotEntitled => {
                tracing::debug!(error = %err, provider, "OAuth account usage unavailable");
                AccountUsageProbe::NotEntitled(identity)
            }
        },
    }
}

#[cfg(test)]
mod tests;
