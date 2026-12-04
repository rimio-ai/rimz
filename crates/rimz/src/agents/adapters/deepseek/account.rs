//! Read-only DeepSeek account login probe and platform wallet balance query.
//!
//! DeepSeek (`dsh` / `dsh-tui`) stores platform sign-in grants under
//! `$DSH_HOME/.credentials.yaml` at record `deepseek-account-platform/default`
//! (`kind: grant`, `payload: { version: 1, token, issuer }`). Only the official
//! `https://platform.deepseek.com` origin is accepted; API-key-only setups
//! (`DEEPSEEK_API_KEY`) have no platform grant and do not query
//! `api.deepseek.com/user/balance`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::Value;
use serde_saphyr::{DuplicateKeyPolicy, MergeKeyPolicy, NonFiniteFloatPolicy, Options};
use sha2::{Digest, Sha256};

use crate::agents::account::{AccountProbe, AccountProbeError, file_mtime_ms};
use crate::agents::capabilities::LaunchCapability;
use crate::agents::credits::{
    AccountUsageFault, AccountUsageReportable, map_account_usage_probe, oauth_http_get,
    trusted_usage_url,
};
use crate::agents::yaml_splice::comments_and_blank_lines_only;
use crate::agents::{
    AccountUsageIdentity, AccountUsageProbe, AccountUsageSnapshot, AgentAccount, HttpErrKind,
    ProviderAccountScope, WalletBalance,
};

use super::DeepSeekAdapter;

const OFFICIAL_HOST: &str = "platform.deepseek.com";
const USER_SUMMARY_URL: &str = "https://platform.deepseek.com/api/v0/users/get_user_summary";
const ACCOUNT_KEY_DOMAIN: &[u8] = b"rimz:deepseek-account:v1\0grant-token\0";
const INPUTS_STAMP_DOMAIN: &[u8] = b"rimz:deepseek-account-inputs:v1";
/// Top-level JSON envelope code `dsh-deepseek-account` treats as expired or
/// invalid sign-in token (`AccountUnauthorizedError`), alongside HTTP 401.
const UNAUTHORIZED_ENVELOPE_CODE: i64 = 40003;

struct StoredGrant {
    token: String,
    mtime_ms: Option<u64>,
}

impl fmt::Debug for StoredGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredGrant")
            .field("token", &"<redacted>")
            .field("mtime_ms", &self.mtime_ms)
            .finish()
    }
}

enum LoadError {
    Io,
    Parse,
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("deepseek platform credentials not found")]
    NoCredentials,
    #[error("deepseek platform credentials unauthorized")]
    Unauthorized,
    #[error("refusing untrusted deepseek usage URL")]
    UntrustedUsageUrl,
    #[error("reading deepseek credentials failed")]
    CredentialsIo,
    #[error("parsing deepseek credentials failed")]
    CredentialsParse,
    #[error("parsing deepseek user summary JSON failed")]
    ResponseParse,
    #[error("deepseek user summary envelope error (code {code})")]
    Envelope { code: i64 },
    #[error("deepseek user summary schema drift ({shape})")]
    Schema { shape: &'static str },
    #[error("deepseek account balance HTTP {kind} (host {host})")]
    Http { kind: HttpErrKind, host: String },
}

impl AccountUsageReportable for Error {
    fn fault(&self) -> AccountUsageFault {
        match self {
            Self::NoCredentials | Self::Unauthorized | Self::UntrustedUsageUrl => {
                AccountUsageFault::NoCredentials
            }
            Self::CredentialsIo
            | Self::CredentialsParse
            | Self::ResponseParse
            | Self::Envelope { .. }
            | Self::Schema { .. }
            | Self::Http { .. } => AccountUsageFault::Transient,
        }
    }
}

#[derive(Deserialize)]
struct CredentialsFile {
    version: Option<u64>,
    #[serde(default)]
    records: Option<RecordsMap>,
}

#[derive(Deserialize)]
struct RecordsMap {
    #[serde(rename = "deepseek-account-platform/default")]
    default_grant: Option<DefaultRecord>,
}

#[derive(Deserialize)]
struct DefaultRecord {
    kind: String,
    payload: GrantPayload,
}

#[derive(Deserialize)]
struct GrantPayload {
    version: u64,
    token: String,
    issuer: String,
}

pub(super) fn probe(login_env: &BTreeMap<String, String>) -> AccountProbe {
    let Some(path) = credentials_path(login_env) else {
        return AccountProbe::LoggedOut;
    };
    match load_grant(&path) {
        Ok(Some(grant)) => AccountProbe::Found(AgentAccount {
            scope: ProviderAccountScope::KindWide,
            account_key: Some(account_key(&grant.token)),
            metered: Some(false),
            credentials_updated_at_ms: grant.mtime_ms,
            ..AgentAccount::default()
        }),
        Ok(None) => AccountProbe::LoggedOut,
        Err(LoadError::Io) => AccountProbe::Unavailable(AccountProbeError::ReadFailed),
        Err(LoadError::Parse) => AccountProbe::Unavailable(AccountProbeError::UnparseableOutput),
    }
}

pub(super) fn inputs_stamp(login_env: &BTreeMap<String, String>) -> Option<u64> {
    let path = credentials_path(login_env);
    let mut hasher = Sha256::new();
    hasher.update(INPUTS_STAMP_DOMAIN);
    match path.as_deref() {
        Some(path) => {
            hasher.update([1]);
            let bytes = path.as_os_str().as_encoded_bytes();
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
            match std::fs::metadata(path) {
                Ok(meta) => {
                    hasher.update([1, u8::from(meta.is_file())]);
                    hasher.update(meta.len().to_le_bytes());
                    let mtime_nanos = meta
                        .modified()
                        .ok()
                        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map_or(0, |since| since.as_nanos());
                    hasher.update(mtime_nanos.to_le_bytes());
                }
                Err(_) => hasher.update([0]),
            }
        }
        None => hasher.update([0]),
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    Some(u64::from_le_bytes(bytes))
}

pub(super) fn probe_usage(login_env: &BTreeMap<String, String>) -> AccountUsageProbe {
    let Some(path) = credentials_path(login_env) else {
        return map_account_usage_probe(
            Err(Error::NoCredentials),
            AccountUsageIdentity::default(),
            "deepseek",
        );
    };
    let mtime_ms = file_mtime_ms(&path);
    let mut identity = AccountUsageIdentity {
        scope: ProviderAccountScope::KindWide,
        account_key: None,
        credentials_stamp: mtime_ms,
    };
    let result = match load_grant(&path) {
        Ok(Some(grant)) => {
            identity.account_key = Some(account_key(&grant.token));
            identity.credentials_stamp = grant.mtime_ms.or(mtime_ms);
            fetch_balance_with_url(USER_SUMMARY_URL, &grant.token)
        }
        Ok(None) => Err(Error::NoCredentials),
        Err(LoadError::Io) => Err(Error::CredentialsIo),
        Err(LoadError::Parse) => Err(Error::CredentialsParse),
    };
    map_account_usage_probe(result, identity, "deepseek")
}

fn credentials_path(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    DeepSeekAdapter
        .config_home(login_env)
        .map(|home| home.join(".credentials.yaml"))
}

fn yaml_options() -> Options {
    let mut opts = Options::default();
    opts.duplicate_keys = DuplicateKeyPolicy::Error;
    opts.merge_keys = MergeKeyPolicy::AsOrdinary;
    opts.strict_booleans = true;
    opts.ignore_binary_tag_for_string = true;
    opts.non_finite_float_policy = NonFiniteFloatPolicy::AsString;
    opts
}

fn load_grant(path: &Path) -> Result<Option<StoredGrant>, LoadError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => return Err(LoadError::Parse),
        Err(_) => return Err(LoadError::Io),
    };
    if comments_and_blank_lines_only(&text) {
        return Ok(None);
    }
    let parsed: CredentialsFile =
        serde_saphyr::from_str_with_options(&text, yaml_options()).map_err(|_| LoadError::Parse)?;
    if parsed.version.is_some_and(|version| version != 1) {
        return Err(LoadError::Parse);
    }
    let Some(record) = parsed.records.and_then(|records| records.default_grant) else {
        return Ok(None);
    };
    if record.kind != "grant" || record.payload.version != 1 {
        return Err(LoadError::Parse);
    }
    if record.payload.token.trim().is_empty() {
        return Ok(None);
    }
    if !record
        .payload
        .token
        .bytes()
        .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(LoadError::Parse);
    }
    if !is_official_issuer(&record.payload.issuer) {
        return Ok(None);
    }
    Ok(Some(StoredGrant {
        token: record.payload.token,
        mtime_ms: file_mtime_ms(path),
    }))
}

fn is_official_issuer(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && matches!(
            parsed.host(),
            Some(url::Host::Domain(domain)) if domain.eq_ignore_ascii_case(OFFICIAL_HOST)
        )
        && matches!(parsed.path(), "" | "/")
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

fn account_key(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ACCOUNT_KEY_DOMAIN);
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

fn fetch_balance_with_url(url: &str, token: &str) -> Result<AccountUsageSnapshot, Error> {
    if !trusted_usage_url(url, OFFICIAL_HOST) {
        return Err(Error::UntrustedUsageUrl);
    }
    let headers = [
        ("Accept", "application/json".to_owned()),
        ("x-dsh-auth-token", token.to_owned()),
    ];
    let body = oauth_http_get(url, &headers, "DeepSeek account balance fetch").map_err(|err| {
        if err.kind == HttpErrKind::Status(401) {
            Error::Unauthorized
        } else {
            Error::Http {
                kind: err.kind,
                host: err.host,
            }
        }
    })?;
    parse_summary(&body)
}

fn parse_summary(body: &str) -> Result<AccountUsageSnapshot, Error> {
    let root: Value = serde_json::from_str(body).map_err(|_| Error::ResponseParse)?;
    let code = root
        .get("code")
        .and_then(Value::as_i64)
        .ok_or(Error::Schema { shape: "code" })?;
    if code == UNAUTHORIZED_ENVELOPE_CODE {
        return Err(Error::Unauthorized);
    }
    if code != 0 {
        return Err(Error::Envelope { code });
    }
    let data = root
        .get("data")
        .and_then(Value::as_object)
        .ok_or(Error::Schema { shape: "data" })?;
    let biz_code = data
        .get("biz_code")
        .and_then(Value::as_i64)
        .ok_or(Error::Schema { shape: "biz_code" })?;
    if biz_code != 0 {
        return Err(Error::Envelope { code: biz_code });
    }
    let biz_data = data
        .get("biz_data")
        .and_then(Value::as_object)
        .ok_or(Error::Schema { shape: "biz_data" })?;
    let normal = biz_data
        .get("normal_wallets")
        .and_then(Value::as_array)
        .ok_or(Error::Schema {
            shape: "normal_wallets",
        })?;
    let bonus = biz_data
        .get("bonus_wallets")
        .and_then(Value::as_array)
        .ok_or(Error::Schema {
            shape: "bonus_wallets",
        })?;
    let mut wallets: Vec<WalletBalance> = Vec::new();
    for entry in normal {
        let (currency, amount) = parse_wallet_entry(entry, "normal_wallets")?;
        if let Some(existing) = wallets.iter_mut().find(|w| w.currency == currency) {
            let sum = existing.amount + amount;
            if !sum.is_finite() {
                return Err(Error::Schema { shape: "balance" });
            }
            existing.amount = sum;
        } else {
            wallets.push(WalletBalance {
                currency: currency.to_owned(),
                amount,
                bonus: None,
            });
        }
    }
    for entry in bonus {
        let (currency, amount) = parse_wallet_entry(entry, "bonus_wallets")?;
        if amount <= 0.0 {
            continue;
        }
        if let Some(existing) = wallets.iter_mut().find(|w| w.currency == currency) {
            let sum = existing.bonus.unwrap_or(0.0) + amount;
            if !sum.is_finite() {
                return Err(Error::Schema { shape: "balance" });
            }
            existing.bonus = Some(sum);
        } else {
            wallets.push(WalletBalance {
                currency: currency.to_owned(),
                amount: 0.0,
                bonus: Some(amount),
            });
        }
    }
    if wallets.is_empty() {
        return Err(Error::Schema {
            shape: "empty-wallets",
        });
    }
    if wallets.iter().any(|w| w.amount != 0.0 || w.bonus.is_some()) {
        wallets.retain(|w| w.amount != 0.0 || w.bonus.is_some());
    } else {
        wallets.truncate(1);
    }

    Ok(AccountUsageSnapshot {
        balance: Some(wallets),
        ..AccountUsageSnapshot::default()
    })
}

fn parse_wallet_entry<'a>(entry: &'a Value, shape: &'static str) -> Result<(&'a str, f64), Error> {
    let obj = entry.as_object().ok_or(Error::Schema { shape })?;
    let currency = obj
        .get("currency")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .ok_or(Error::Schema { shape: "currency" })?;
    let balance = obj
        .get("balance")
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .ok_or(Error::Schema { shape: "balance" })?;
    Ok((currency, balance))
}

#[cfg(test)]
mod tests;
