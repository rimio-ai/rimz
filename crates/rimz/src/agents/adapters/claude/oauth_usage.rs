use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Stdio;
#[cfg(target_os = "macos")]
use std::time::Duration;

use jiff::Timestamp;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::utils::time::{format_local_timestamp, unix_now_ms};

use crate::agents::account::{
    ProviderCapacity, RedeemHold, RedemptionCode, ResetCreditAction, ResetCreditOffer,
    ResetCreditResult, WindowSpan, file_mtime_ms,
};
use crate::agents::capabilities::{AccountProfileProbe, LaunchCapability};
use crate::agents::context::{
    AgentRateLimits, RateLimitWindow, RateLimitWindowScope, WindowSource,
};
use crate::agents::credits::{
    AccountUsageFault, OAuthHttpErr, RedeemRefusal, oauth_http_get, oauth_http_get_once,
    oauth_http_post_json_once, trusted_usage_url, url_host,
};
use crate::agents::payload::non_empty_trimmed;
use crate::agents::{AccountUsageSnapshot, ExtraCredits, HttpErrKind};

const DEFAULT_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OFFICIAL_HOST: &str = "api.anthropic.com";
const URL_ENV: &str = "RIMZ_CLAUDE_OAUTH_USAGE_URL";
const USER_AGENT_FALLBACK_VERSION: &str = "2.1.283";
const ACCOUNT_KEY_DOMAIN: &[u8] = b"rimz/claude-oauth-account-key/v1";
#[cfg(target_os = "macos")]
const KEYCHAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Debug, thiserror::Error)]
pub(in crate::agents) enum ClaudeOauthUsageErr {
    #[error("claude OAuth credentials not found")]
    NoCredentials,
    #[error("claude OAuth token is expired")]
    TokenExpired,
    #[error("claude OAuth token is missing user:profile scope")]
    MissingScope,
    #[error("reading claude OAuth credentials: {0}")]
    Io(#[from] std::io::Error),
    #[error("parsing claude OAuth credentials or usage response: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("claude OAuth usage URL override refused (host {host})")]
    UntrustedUsageUrl { host: String },
    #[error("claude OAuth usage HTTP {kind} (host {host})")]
    Http { kind: HttpErrKind, host: String },
    #[error("claude OAuth usage oauth_not_allowed_for_organization (host {host})")]
    NotEntitled { host: String },
    #[error("claude OAuth profile HTTP {kind} (host {host})")]
    ProfileHttp { kind: HttpErrKind, host: String },
    #[error("claude OAuth profile organization.uuid is empty")]
    EmptyOrganization,
}

impl crate::agents::credits::AccountUsageReportable for ClaudeOauthUsageErr {
    fn fault(&self) -> AccountUsageFault {
        if matches!(self, Self::NotEntitled { .. }) {
            return AccountUsageFault::NotEntitled;
        }
        if matches!(
            self,
            Self::NoCredentials
                | Self::TokenExpired
                | Self::MissingScope
                | Self::UntrustedUsageUrl { .. }
        ) || matches!(self, Self::Http { kind, .. } if kind.is_auth_rejected())
        {
            AccountUsageFault::NoCredentials
        } else {
            AccountUsageFault::Transient
        }
    }
}

type Result<T> = std::result::Result<T, ClaudeOauthUsageErr>;

pub(super) fn probe_profile(
    login_env: &BTreeMap<String, String>,
    account: &crate::agents::AgentAccount,
) -> AccountProfileProbe {
    let Some(owner) = account.profile_fingerprint.as_deref() else {
        return AccountProfileProbe::NotAttempted;
    };
    let read = || {
        let url = endpoint_url(&usage_url().ok()?, &["api", "oauth", "profile"]).ok()?;
        let credentials = load_credentials(login_env).ok()?;
        oauth_http_get_once(
            &url,
            &oauth_headers(&credentials.access_token),
            "claude: fetching OAuth account profile",
        )
        .ok()
    };
    read().map_or(AccountProfileProbe::Failed, |body| {
        parse_profile_plan(&body, owner)
    })
}

fn parse_profile_plan(body: &str, owner: &str) -> AccountProfileProbe {
    let Ok(profile) = serde_json::from_str::<ProfileWire>(body) else {
        return AccountProfileProbe::Failed;
    };
    let fingerprint = profile.account.as_ref().and_then(|account| {
        super::account::profile_fingerprint(account.email.as_deref()?, &profile.organization.uuid)
    });
    let Some(fingerprint) = fingerprint else {
        return AccountProfileProbe::Failed;
    };
    if fingerprint != owner {
        return AccountProfileProbe::Answered {
            plan: None,
            display_name: None,
        };
    }
    let plan = match (
        profile.organization.organization_type.as_deref(),
        profile.organization.rate_limit_tier.as_deref(),
    ) {
        (Some("claude_pro"), _) => Some("pro".to_owned()),
        (Some("claude_max"), tier) => super::account::max_plan_for_tier(tier).map(str::to_owned),
        (Some("claude_team"), _) => profile
            .organization
            .seat_tier
            .as_deref()
            .and_then(crate::agents::single_line_description),
        _ => None,
    };
    AccountProfileProbe::Answered {
        plan,
        display_name: profile
            .organization
            .plan_display_name
            .as_deref()
            .and_then(crate::agents::single_line_description),
    }
}

fn redemption_hold(usage: &UsageWire, now: Timestamp) -> Option<RedeemHold> {
    let held = |code, reason| Some(RedeemHold { code, reason });
    let Some(resets) = usage.cedar_ember.as_ref().filter(|resets| resets.eligible) else {
        let reason = usage
            .cedar_ember
            .as_ref()
            .and_then(|resets| resets.ineligible_reason.as_deref());
        return held(
            RedemptionCode::NoCredit,
            reason.map_or_else(
                || "not eligible for limit resets".to_owned(),
                |reason| format!("not eligible for limit resets: {reason}"),
            ),
        );
    };
    let selected = resets.next_grant_id.as_deref().and_then(|id| {
        resets
            .grants
            .iter()
            .find(|grant| grant.id.as_deref() == Some(id))
    });
    let reason = match RedeemRefusal::of(
        parse_reset(resets.cooldown_until.as_deref()),
        selected.map(ResetGrantWire::to_grant).as_ref(),
        resets.at_limit,
        now,
    )? {
        RedeemRefusal::Cooldown(until) => {
            return held(
                RedemptionCode::Cooldown,
                format!("cooldown until {}", format_local_timestamp(until)),
            );
        }
        RedeemRefusal::NoGrantSelected => "no grant selected",
        RedeemRefusal::Paused => "selected grant is paused",
        RedeemRefusal::Empty => "selected grant has no resets left",
        RedeemRefusal::NotStarted => "selected grant has not started",
        RedeemRefusal::Expired => "selected grant has expired",
        RedeemRefusal::LimitOnly => "usable only while at the limit",
        RedeemRefusal::NotUsable => "selected grant is not usable now",
    };
    held(RedemptionCode::NoCredit, reason.to_owned())
}

fn endpoint_url(usage_url: &str, segments: &[&str]) -> Result<String> {
    let refused = || ClaudeOauthUsageErr::UntrustedUsageUrl {
        host: url_host(usage_url).to_owned(),
    };
    if !trusted_usage_url(usage_url, OFFICIAL_HOST) {
        return Err(refused());
    }
    let usage = url::Url::parse(usage_url).map_err(|_| refused())?;
    let mut url = url::Url::parse(&usage.origin().ascii_serialization()).map_err(|_| refused())?;
    url.path_segments_mut()
        .map_err(|_| refused())?
        .extend(segments);
    Ok(url.into())
}

struct ClaudeOauthCredentials {
    access_token: String,
    account_key: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CredentialsFile {
    claude_ai_oauth: Option<ClaudeAiOauth>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ClaudeAiOauth {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
    scopes: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UsageWire {
    five_hour: Option<WindowWire>,
    seven_day: Option<WindowWire>,
    #[serde(deserialize_with = "deserialize_extra_usage")]
    extra_usage: Option<ExtraUsageWire>,
    limits: Vec<LimitWire>,
    #[serde(deserialize_with = "deserialize_cedar_ember")]
    cedar_ember: Option<LimitResetsWire>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LimitResetsWire {
    #[serde(deserialize_with = "lenient")]
    eligible: bool,
    #[serde(deserialize_with = "lenient")]
    ineligible_reason: Option<String>,
    #[serde(deserialize_with = "lenient")]
    at_limit: bool,
    #[serde(deserialize_with = "lenient")]
    next_grant_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    cooldown_until: Option<String>,
    #[serde(deserialize_with = "lenient_grants")]
    grants: Vec<ResetGrantWire>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ResetGrantWire {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    resets_left: u32,
    #[serde(deserialize_with = "lenient")]
    starts_at: Option<String>,
    #[serde(deserialize_with = "lenient")]
    ends_at: Option<String>,
    #[serde(deserialize_with = "lenient")]
    paused: bool,
    #[serde(deserialize_with = "lenient")]
    usable_now: bool,
    #[serde(deserialize_with = "lenient")]
    use_requires_limit: bool,
    #[serde(deserialize_with = "lenient")]
    label: Option<String>,
    #[serde(deserialize_with = "lenient")]
    clears: Vec<String>,
}

impl ResetGrantWire {
    fn to_grant(&self) -> crate::agents::ResetGrant {
        crate::agents::ResetGrant {
            count: self.resets_left,
            expiry: parse_reset(self.ends_at.as_deref()),
            label: self.label.clone(),
            clears: self.clears.clone(),
            paused: self.paused,
            starts_at: parse_reset(self.starts_at.as_deref()),
            usable_now: self.usable_now,
            use_requires_limit: self.use_requires_limit,
            ..Default::default()
        }
    }
}

fn lenient<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

fn deserialize_extra_usage<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<ExtraUsageWire>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let serde_json::Value::Object(obj) = serde_json::Value::deserialize(deserializer)? else {
        return Ok(None);
    };
    if obj
        .get("is_enabled")
        .is_some_and(|value| !value.is_null() && !value.is_boolean())
    {
        return Ok(None);
    }
    Ok(serde_json::from_value(serde_json::Value::Object(obj)).ok())
}

fn deserialize_cedar_ember<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<LimitResetsWire>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let serde_json::Value::Object(obj) = serde_json::Value::deserialize(deserializer)? else {
        return Ok(None);
    };
    if obj
        .get("cooldown_until")
        .is_some_and(|value| !value.is_null() && !value.is_string())
    {
        return Ok(None);
    }
    Ok(serde_json::from_value(serde_json::Value::Object(obj)).ok())
}

fn lenient_grants<'de, D>(deserializer: D) -> std::result::Result<Vec<ResetGrantWire>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let serde_json::Value::Array(items) = serde_json::Value::deserialize(deserializer)? else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let serde_json::Value::Object(obj) = item else {
                return None;
            };
            let mistyped_gate = |key: &str, valid: fn(&serde_json::Value) -> bool| {
                obj.get(key)
                    .is_some_and(|value| !value.is_null() && !valid(value))
            };
            let hold = mistyped_gate("ends_at", serde_json::Value::is_string)
                || mistyped_gate("starts_at", serde_json::Value::is_string)
                || mistyped_gate("paused", serde_json::Value::is_boolean)
                || mistyped_gate("use_requires_limit", serde_json::Value::is_boolean);
            let mut grant =
                serde_json::from_value::<ResetGrantWire>(serde_json::Value::Object(obj)).ok()?;
            if hold {
                grant.usable_now = false;
            }
            Some(grant)
        })
        .collect())
}

#[derive(Deserialize)]
struct ProfileWire {
    organization: OrganizationWire,
    #[serde(default)]
    account: Option<ProfileAccountWire>,
}

#[derive(Deserialize)]
struct ProfileAccountWire {
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct OrganizationWire {
    uuid: String,
    #[serde(default)]
    organization_type: Option<String>,
    #[serde(default)]
    rate_limit_tier: Option<String>,
    #[serde(default)]
    plan_display_name: Option<String>,
    #[serde(default)]
    seat_tier: Option<String>,
}

#[derive(Deserialize)]
struct ClaimWire {
    result: ClaimCode,
    #[serde(default)]
    cleared: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClaimCode {
    Reset,
    AlreadyUsed,
    NotLimited,
    Ineligible,
    Unavailable,
    Cooldown,
    #[serde(other)]
    Unknown,
}

struct ClaudeResetCreditAction {
    usage_url: String,
    claim_url: Option<String>,
    access_token: String,
    grant_id: Option<String>,
    identity: crate::agents::AccountUsageIdentity,
}

pub(super) fn prepare_reset_credit(
    login_env: &BTreeMap<String, String>,
) -> Result<ResetCreditOffer> {
    prepare_reset_credit_with_url(login_env, usage_url()?)
}

fn prepare_reset_credit_with_url(
    login_env: &BTreeMap<String, String>,
    usage_url: String,
) -> Result<ResetCreditOffer> {
    let credentials_stamp = credentials_stamp(login_env);
    let credentials = load_credentials(login_env)?;
    // usage_url already parsed and validated the resolved URL.
    let mut preview_url = url::Url::parse(&usage_url).expect("resolved usage URL was parsed");
    preview_url.query_pairs_mut().append_pair("skip_spend", "1");
    let usage: UsageWire =
        serde_json::from_str(&http_get(preview_url.as_str(), &credentials.access_token)?)?;
    let hold = redemption_hold(&usage, Timestamp::now());
    let (grant_id, claim_url) = if hold.is_none() {
        let grant_id = usage
            .cedar_ember
            .as_ref()
            .and_then(|resets| resets.next_grant_id.clone());
        let profile_url = endpoint_url(&usage_url, &["api", "oauth", "profile"])?;
        let profile: ProfileWire = serde_json::from_str(
            &oauth_http_get(
                &profile_url,
                &oauth_headers(&credentials.access_token),
                "claude: fetching OAuth account profile",
            )
            .map_err(|error| ClaudeOauthUsageErr::ProfileHttp {
                kind: error.kind,
                host: error.host,
            })?,
        )?;
        let org_uuid = non_empty_trimmed(&profile.organization.uuid)
            .ok_or(ClaudeOauthUsageErr::EmptyOrganization)?;
        let claim_url = endpoint_url(
            &usage_url,
            &["api", "organizations", &org_uuid, "reset_rate_limits"],
        )?;
        (grant_id, Some(claim_url))
    } else {
        (None, None)
    };
    let identity = crate::agents::AccountUsageIdentity {
        account_key: Some(credentials.account_key),
        credentials_stamp,
        ..Default::default()
    };
    let usage = usage.into_account_usage();
    let capacity = usage
        .rate_limits
        .map(|limits| ProviderCapacity::from_windows(limits.windows));
    // Every parsed Claude usage body publishes a reset-credit balance, including zero.
    let credits = usage
        .reset_credits
        .expect("Claude usage always sets reset_credits");
    let mut offer = ResetCreditOffer::new(
        capacity,
        credits,
        usage.extra_credits,
        ClaudeResetCreditAction {
            usage_url,
            claim_url,
            access_token: credentials.access_token,
            grant_id,
            identity,
        },
    );
    offer.hold = hold;
    Ok(offer)
}

impl ResetCreditAction for ClaudeResetCreditAction {
    fn consume(
        self: Box<Self>,
        request_id: &str,
    ) -> std::result::Result<ResetCreditResult, String> {
        let grant_id = self
            .grant_id
            .as_deref()
            .ok_or_else(|| "no grant selected".to_owned())?;
        let claim_url = self
            .claim_url
            .as_deref()
            .ok_or_else(|| "no claim URL prepared".to_owned())?;
        let body = serde_json::json!({"program": "cedar_ember", "grant_id": grant_id, "request_id": request_id});
        let response = oauth_http_post_json_once(
            claim_url,
            &oauth_headers(&self.access_token),
            &body,
            "claude: claiming a limit reset",
        )
        .map_err(|error| {
            format!(
                "claude limit-reset claim outcome is unknown (HTTP {}, host {}); check Claude's Settings > Usage before retrying",
                error.kind, error.host
            )
        })?;
        let claim: ClaimWire = serde_json::from_str(&response).map_err(|error| {
            format!(
                "claude limit-reset claim outcome is unknown (invalid response: {error}); check Claude's Settings > Usage before retrying"
            )
        })?;
        let outcome = match claim.result {
            ClaimCode::Reset => RedemptionCode::Reset,
            ClaimCode::AlreadyUsed => RedemptionCode::AlreadyRedeemed,
            ClaimCode::NotLimited => RedemptionCode::NothingToReset,
            ClaimCode::Ineligible | ClaimCode::Unavailable => RedemptionCode::NoCredit,
            ClaimCode::Cooldown => RedemptionCode::Cooldown,
            ClaimCode::Unknown => RedemptionCode::Unknown,
        };
        let (refreshed, refresh_error) = if outcome == RedemptionCode::Reset {
            match fetch_usage_with_url(&self.usage_url, &self.access_token) {
                Ok(usage) => (Some((self.identity, usage)), None),
                Err(error) => (None, Some(error.to_string())),
            }
        } else {
            (None, None)
        };
        Ok(ResetCreditResult {
            outcome,
            windows_reset: claim.cleared.len() as i64,
            refreshed,
            refresh_error,
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LimitWire {
    kind: Option<String>,
    percent: Option<f64>,
    resets_at: Option<String>,
    scope: Option<serde_json::Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WindowWire {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ExtraUsageWire {
    is_enabled: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    used_credits: Option<f64>,
    #[serde(deserialize_with = "lenient")]
    monthly_limit: Option<f64>,
}

pub(super) fn probe_usage(
    login_env: &BTreeMap<String, String>,
) -> crate::agents::AccountUsageProbe {
    let credentials_stamp = credentials_stamp(login_env);
    let (identity, result) = match usage_url()
        .and_then(|url| load_credentials(login_env).map(|credentials| (url, credentials)))
    {
        Ok((url, credentials)) => (
            crate::agents::AccountUsageIdentity {
                account_key: Some(credentials.account_key),
                credentials_stamp,
                ..Default::default()
            },
            fetch_usage_with_url(&url, &credentials.access_token),
        ),
        Err(err) => (
            crate::agents::AccountUsageIdentity {
                credentials_stamp,
                ..Default::default()
            },
            Err(err),
        ),
    };
    crate::agents::credits::map_account_usage_probe(result, identity, "claude")
}

pub(in crate::agents) fn fetch_usage_with_token(
    access_token: &str,
) -> Result<AccountUsageSnapshot> {
    fetch_usage_with_url(&usage_url()?, access_token.trim())
}

fn load_credentials(login_env: &BTreeMap<String, String>) -> Result<ClaudeOauthCredentials> {
    parse_credentials(&read_credentials_bytes(login_env)?)
}

pub(super) fn load_account_key(login_env: &BTreeMap<String, String>) -> Option<String> {
    parse_account_key(&read_credentials_bytes(login_env).ok()?).ok()
}

pub(super) fn read_credentials_bytes(login_env: &BTreeMap<String, String>) -> Result<Vec<u8>> {
    let path = credentials_path(login_env).ok_or(ClaudeOauthUsageErr::NoCredentials)?;
    match std::fs::read(&path) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            read_keychain_credentials_bytes(&keychain_service_name(login_env))
        }
        Err(err) => Err(ClaudeOauthUsageErr::Io(err)),
    }
}

pub(super) fn parse_max_rate_limit_tier(bytes: &[u8]) -> Option<String> {
    let root: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let oauth = root.get("claudeAiOauth")?.as_object()?;
    match oauth.get("subscriptionType") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(plan)) if plan == "max" => {}
        Some(_) => return None,
    }
    oauth
        .get("rateLimitTier")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

const KEYCHAIN_SERVICE_BASE: &str = "Claude Code-credentials";

fn keychain_service_name(login_env: &BTreeMap<String, String>) -> String {
    let Some(dir) = super::remote_consent::configured_dir(
        login_env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
    ) else {
        return KEYCHAIN_SERVICE_BASE.to_owned();
    };
    let digest = hex::encode(Sha256::digest(dir.as_os_str().as_encoded_bytes()));
    format!("{KEYCHAIN_SERVICE_BASE}-{}", &digest[..8])
}

fn read_keychain_credentials_bytes(service: &str) -> Result<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        let mut command = crate::child_process::command("/usr/bin/security");
        command
            .args(["find-generic-password", "-s", service, "-w"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let output = crate::proc::run_bounded_output(&mut command, KEYCHAIN_TIMEOUT)
            .map_err(ClaudeOauthUsageErr::Io)?;
        if output.timed_out || !output.status.success() {
            return Err(ClaudeOauthUsageErr::NoCredentials);
        }
        Ok(output.stdout)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = service;
        Err(ClaudeOauthUsageErr::NoCredentials)
    }
}

fn credentials_path(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    super::ClaudeAdapter
        .config_home(login_env)
        .map(|home| home.join(".credentials.json"))
}

pub(super) fn credentials_stamp(login_env: &BTreeMap<String, String>) -> Option<u64> {
    file_mtime_ms(&credentials_path(login_env)?)
}

fn parse_credentials(bytes: &[u8]) -> Result<ClaudeOauthCredentials> {
    let parsed: CredentialsFile = serde_json::from_slice(bytes)?;
    let Some(oauth) = parsed.claude_ai_oauth else {
        return Err(ClaudeOauthUsageErr::NoCredentials);
    };
    let Some(access_token) = oauth.access_token.as_deref().and_then(non_empty_trimmed) else {
        return Err(ClaudeOauthUsageErr::NoCredentials);
    };
    let scopes = oauth.scopes.as_deref().unwrap_or_default();
    if !scopes.iter().any(|scope| scope == "user:profile") {
        return Err(ClaudeOauthUsageErr::MissingScope);
    }
    let Some(expires_at) = oauth.expires_at else {
        return Err(ClaudeOauthUsageErr::TokenExpired);
    };
    if expires_at <= unix_now_ms() as i64 {
        return Err(ClaudeOauthUsageErr::TokenExpired);
    }
    Ok(ClaudeOauthCredentials {
        access_token,
        account_key: oauth_account_key(&oauth).ok_or(ClaudeOauthUsageErr::NoCredentials)?,
    })
}

pub(super) fn parse_account_key(bytes: &[u8]) -> Result<String> {
    let parsed: CredentialsFile = serde_json::from_slice(bytes)?;
    let Some(oauth) = parsed.claude_ai_oauth else {
        return Err(ClaudeOauthUsageErr::NoCredentials);
    };
    oauth_account_key(&oauth).ok_or(ClaudeOauthUsageErr::NoCredentials)
}

fn oauth_account_key(oauth: &ClaudeAiOauth) -> Option<String> {
    let (kind, token) = match oauth.refresh_token.as_deref().and_then(non_empty_trimmed) {
        Some(token) => ("refresh-token", token),
        None => (
            "access-token",
            oauth.access_token.as_deref().and_then(non_empty_trimmed)?,
        ),
    };
    Some(hashed_pair(ACCOUNT_KEY_DOMAIN, kind, &token))
}

fn fetch_usage_with_url(url: &str, access_token: &str) -> Result<AccountUsageSnapshot> {
    let observed_at = crate::agents::account::probe_now();
    let body = http_get(url, access_token)?;
    let mut snapshot = parse_usage_response(&body)?;
    snapshot.rate_limits = snapshot
        .rate_limits
        .map(|limits| limits.stamped_at(observed_at));
    Ok(snapshot)
}

pub(super) fn hashed_pair(domain: &[u8], first: &str, second: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update([0]);
    hasher.update(first.as_bytes());
    hasher.update([0]);
    hasher.update(second.as_bytes());
    hex::encode(hasher.finalize())
}

fn usage_url() -> Result<String> {
    #[cfg(test)]
    if crate::agents::credits::http_replay::is_active() {
        return resolve_usage_url(None);
    }
    resolve_usage_url(crate::utils::env::var(URL_ENV).ok().as_deref())
}

fn resolve_usage_url(override_url: Option<&str>) -> Result<String> {
    let candidate = override_url
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_USAGE_URL);
    if !trusted_usage_url(candidate, OFFICIAL_HOST) {
        return Err(ClaudeOauthUsageErr::UntrustedUsageUrl {
            host: url_host(candidate).to_owned(),
        });
    }
    let mut url =
        url::Url::parse(candidate).map_err(|_| ClaudeOauthUsageErr::UntrustedUsageUrl {
            host: url_host(candidate).to_owned(),
        })?;
    url.query_pairs_mut().append_pair("cedar_ember", "1");
    Ok(url.into())
}

fn http_get(url: &str, token: &str) -> Result<String> {
    oauth_http_get(
        url,
        &oauth_headers(token),
        "claude: fetching OAuth account usage",
    )
    .map_err(classify_usage_http_error)
}

fn classify_usage_http_error(error: OAuthHttpErr) -> ClaudeOauthUsageErr {
    let not_entitled = error.kind == HttpErrKind::Status(403)
        && serde_json::from_str::<serde_json::Value>(&error.body)
            .ok()
            .and_then(|body| {
                body.pointer("/error/details/error_code")?
                    .as_str()
                    .map(|code| code == "oauth_not_allowed_for_organization")
            })
            .unwrap_or(false);
    if not_entitled {
        return ClaudeOauthUsageErr::NotEntitled { host: error.host };
    }
    ClaudeOauthUsageErr::Http {
        kind: error.kind,
        host: error.host,
    }
}

fn oauth_headers(token: &str) -> [(&'static str, String); 4] {
    let version = crate::agents::version::probe_cli_version_with(
        "claude",
        crate::agents::version::conventional_cli_version,
    );
    [
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/json".to_owned()),
        ("anthropic-beta", "oauth-2025-04-20".to_owned()),
        ("User-Agent", user_agent(version.as_deref())),
    ]
}

fn user_agent(version: Option<&str>) -> String {
    let version = version.unwrap_or(USER_AGENT_FALLBACK_VERSION);
    format!("claude-cli/{version} (external, cli)")
}

fn parse_usage_response(body: &str) -> Result<AccountUsageSnapshot> {
    Ok(serde_json::from_str::<UsageWire>(body)?.into_account_usage())
}

impl UsageWire {
    fn into_account_usage(self) -> AccountUsageSnapshot {
        let resets = self.cedar_ember.filter(|resets| resets.eligible);
        let grants = resets.iter().flat_map(|resets| {
            resets.grants.iter().map(|grant| {
                let selected = grant.id.is_some() && grant.id == resets.next_grant_id;
                crate::agents::ResetGrant {
                    selected,
                    cooldown_until: parse_reset(resets.cooldown_until.as_deref())
                        .filter(|_| selected),
                    ..grant.to_grant()
                }
            })
        });
        AccountUsageSnapshot {
            rate_limits: collect_rate_limits(self.five_hour, self.seven_day, self.limits),
            extra_credits: collect_extra_usage(self.extra_usage),
            reset_credits: Some(crate::agents::ResetCredits::from_grants(
                grants.collect(),
                crate::agents::RedeemEffect::KeepsSchedule,
            )),
            ..Default::default()
        }
    }
}

fn collect_rate_limits(
    five_hour: Option<WindowWire>,
    seven_day: Option<WindowWire>,
    limits: Vec<LimitWire>,
) -> Option<AgentRateLimits> {
    let seven_day = window(seven_day, WindowSpan::SevenDay);
    let five_hour = match five_hour {
        None if seven_day.is_some() => Some(RateLimitWindow {
            duration_mins: Some(WindowSpan::FiveHour.minutes()),
            source: WindowSource::Authoritative,
            lifted: true,
            ..Default::default()
        }),
        field => window(field, WindowSpan::FiveHour),
    };
    let mut windows: Vec<RateLimitWindow> = [five_hour, seven_day].into_iter().flatten().collect();
    windows.extend(limits.into_iter().filter_map(|limit| {
        if limit.kind.as_deref() != Some("weekly_scoped") {
            return None;
        }
        let scope = limit.scope?;
        let display_name = scope.pointer("/model/display_name")?.as_str()?.trim();
        if display_name.is_empty() {
            return None;
        }
        Some(RateLimitWindow {
            scope: Some(RateLimitWindowScope {
                id: format!("model:{}", display_name.to_ascii_lowercase()),
                label: display_name.to_owned(),
            }),
            ..super::account::budget_window(
                limit.percent,
                parse_reset(limit.resets_at.as_deref()),
                Some(WindowSpan::SevenDay.minutes()),
                WindowSource::Authoritative,
            )?
        })
    }));
    (!windows.is_empty()).then_some(AgentRateLimits { windows })
}

fn window(field: Option<WindowWire>, span: WindowSpan) -> Option<crate::agents::RateLimitWindow> {
    let field = field?;
    let resets_at = parse_reset(field.resets_at.as_deref());
    super::account::budget_window(
        field.utilization,
        resets_at,
        Some(span.minutes()),
        WindowSource::Authoritative,
    )
}

fn parse_reset(raw: Option<&str>) -> Option<Timestamp> {
    raw.and_then(|raw| raw.parse().ok())
}

fn collect_extra_usage(field: Option<ExtraUsageWire>) -> Option<ExtraCredits> {
    let field = field?;
    if field.is_enabled == Some(false) {
        return Some(ExtraCredits::Disabled);
    }
    let credits = ExtraCredits::known(
        field.used_credits.map(|v| v / 100.0),
        None,
        field.monthly_limit.map(|v| v / 100.0),
    );
    if field.is_enabled != Some(true)
        && matches!(
            credits,
            ExtraCredits::Known {
                used_usd: None,
                remaining_usd: None,
                limit_usd: None,
            }
        )
    {
        return None;
    }
    Some(credits)
}

#[cfg(test)]
#[path = "tests/oauth_usage.rs"]
mod tests;
