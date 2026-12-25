use std::path::Path;

use jiff::Timestamp;
use serde_json::Value;

use crate::agents::account::{WindowSpan, file_mtime_ms};
use crate::agents::context::{
    AgentRateLimits, RateLimitWindow, RateLimitWindowScope, WindowSource,
};
use crate::agents::credits::{AccountUsageFault, OAuthHttpErr, oauth_http_get};
use crate::agents::{AccountUsageSnapshot, ExtraCredits, HttpErrKind, non_empty_trimmed};

const MAINLAND_USAGE_URL: &str = "https://api.kimi.com/coding/v1/usages";
const GLOBAL_USAGE_URL: &str = "https://api.kimi.ai/coding/v1/usages";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("kimi OAuth credentials not found")]
    NoCredentials,
    #[error("reading kimi OAuth credentials: {0}")]
    Io(#[from] std::io::Error),
    #[error("parsing kimi OAuth credentials failed")]
    CredentialsParse,
    #[error("parsing kimi OAuth usage response: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("kimi OAuth usage unavailable")]
    Unavailable,
    #[error("kimi OAuth usage schema drift ({shape})")]
    Schema { shape: &'static str },
    #[error("kimi OAuth usage HTTP {kind} (host {host})")]
    Http { kind: HttpErrKind, host: String },
}

impl crate::agents::credits::AccountUsageReportable for Error {
    fn fault(&self) -> AccountUsageFault {
        if matches!(self, Self::NoCredentials | Self::Unavailable)
            || matches!(self, Self::Http { kind, .. } if kind.is_auth_rejected())
        {
            AccountUsageFault::NoCredentials
        } else {
            AccountUsageFault::Transient
        }
    }
}

pub(super) fn probe() -> crate::agents::AccountUsageProbe {
    let provider = super::account::managed_provider();
    let path = super::account::credentials_path_for(provider.as_ref());
    let identity = crate::agents::AccountUsageIdentity {
        credentials_stamp: file_mtime_ms(&path),
        ..Default::default()
    };
    let result = official_usage_url(provider.as_ref()).and_then(|url| {
        let token = load_token(&path)?;
        fetch_with(url, &token, oauth_http_get)
    });
    crate::agents::credits::map_account_usage_probe(result, identity, "kimi")
}

fn official_usage_url(
    provider: Option<&super::account::ManagedProvider>,
) -> Result<&'static str, Error> {
    let env_base = crate::utils::env::var("KIMI_CODE_BASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let configured = env_base.as_deref().or_else(|| {
        provider?
            .base_url
            .as_deref()
            .filter(|value| !value.trim().is_empty())
    });
    match configured {
        None => Ok(MAINLAND_USAGE_URL),
        Some(base) => official_usage_url_for(base).ok_or(Error::Unavailable),
    }
}

fn official_usage_url_for(base: &str) -> Option<&'static str> {
    match base.trim().trim_end_matches('/') {
        "https://api.kimi.com/coding/v1" => Some(MAINLAND_USAGE_URL),
        "https://api.kimi.ai/coding/v1" => Some(GLOBAL_USAGE_URL),
        _ => None,
    }
}

fn load_token(path: &Path) -> Result<String, Error> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NoCredentials);
        }
        Err(error) => return Err(Error::Io(error)),
    };
    let credentials = serde_json::from_slice::<super::account::Credentials>(&bytes)
        .map_err(|_| Error::CredentialsParse)?;
    let expires_at = credentials.expires_at.ok_or(Error::NoCredentials)?;
    if !expires_at.is_finite()
        || expires_at <= (Timestamp::now().as_second().saturating_add(60)) as f64
    {
        return Err(Error::NoCredentials);
    }
    credentials
        .access_token
        .filter(|token| !token.trim().is_empty())
        .ok_or(Error::NoCredentials)
}

fn fetch_with(
    url: &str,
    token: &str,
    get: impl FnOnce(&str, &[(&str, String)], &str) -> Result<String, OAuthHttpErr>,
) -> Result<AccountUsageSnapshot, Error> {
    let headers = usage_headers(token);
    let observed_at = Timestamp::now();
    let body = get(url, &headers, "Kimi OAuth usage fetch").map_err(|error| {
        if matches!(error.kind, HttpErrKind::Status(404)) {
            Error::Unavailable
        } else {
            Error::Http {
                kind: error.kind,
                host: error.host,
            }
        }
    })?;
    parse_response(&body, observed_at)
}

fn usage_headers(token: &str) -> [(&'static str, String); 2] {
    [
        ("Accept", "application/json".to_owned()),
        ("Authorization", format!("Bearer {token}")),
    ]
}

fn parse_response(body: &str, observed_at: Timestamp) -> Result<AccountUsageSnapshot, Error> {
    let root: Value = serde_json::from_str(body)?;
    let usages = root.get("usages").and_then(Value::as_object);
    if usages.is_none() {
        tracing::debug!("Kimi quota response has no usages block");
    }
    let windows = [
        ("limit_5h", Some(WindowSpan::FiveHour.minutes()), None),
        ("limit_7d", Some(WindowSpan::SevenDay.minutes()), None),
        ("limit_month_total", None, Some(("month_total", "mo"))),
        ("limit_month_code", None, Some(("month_code", "mcd"))),
    ]
    .into_iter()
    .filter_map(|(key, duration, scope)| {
        parse_window(usages?.get(key)?, observed_at, duration, scope)
    })
    .collect::<Vec<_>>();
    let extra_credits = root.get("boosterWallet").and_then(parse_booster_wallet);
    let reported_plan = ["plan", "planName"].into_iter().find_map(|key| {
        root.get(key)
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
    });
    if usages.is_none() && extra_credits.is_none() {
        return Err(Error::Schema {
            shape: "no-known-usage-fields",
        });
    }
    Ok(AccountUsageSnapshot {
        rate_limits: (!windows.is_empty()).then_some(AgentRateLimits { windows }),
        extra_credits,
        plan: reported_plan.or_else(|| Some("Code".to_owned())),
        ..AccountUsageSnapshot::default()
    })
}

fn parse_window(
    row: &Value,
    observed_at: Timestamp,
    duration_mins: Option<u32>,
    scope: Option<(&str, &str)>,
) -> Option<RateLimitWindow> {
    let ratio = number(row.get("used_ratio")?)?;
    Some(RateLimitWindow {
        used_percentage: Some((ratio.clamp(0.0, 1.0) * 100.0).round() as u8),
        resets_at: row.get("reset_time").and_then(timestamp),
        duration_mins,
        scope: scope.map(|(id, label)| RateLimitWindowScope {
            id: id.to_owned(),
            label: label.to_owned(),
        }),
        observed_at: Some(observed_at),
        source: WindowSource::Authoritative,
        ..Default::default()
    })
}

fn parse_booster_wallet(wallet: &Value) -> Option<ExtraCredits> {
    let balance = wallet.get("balance")?;
    if balance.get("type").and_then(Value::as_str) != Some("BOOSTER") {
        return None;
    }
    let total = integer(balance.get("amount")?)?;
    if total <= 0 {
        return None;
    }
    let remaining_usd = balance
        .get("amountLeft")
        .and_then(integer)
        .map(fixed_point_cents)
        .map(|cents| cents as f64 / 100.0);
    let limit_value = wallet.get("monthlyChargeLimit");
    let used_value = wallet.get("monthlyUsed");
    if [limit_value, used_value]
        .into_iter()
        .flatten()
        .filter_map(|value| {
            value
                .get("currency")
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed)
        })
        .any(|currency| !currency.eq_ignore_ascii_case("USD"))
    {
        return None;
    }
    let monthly_limit = parse_money(limit_value);
    let monthly_used = parse_money(used_value);
    let enabled = wallet
        .get("monthlyChargeLimitEnabled")
        .and_then(Value::as_bool)
        == Some(true);
    let (limit_usd, used_usd) = if enabled {
        (
            monthly_limit
                .map(|cents| cents as f64 / 100.0)
                .filter(|limit| *limit > 0.0),
            monthly_used.map(|cents| cents as f64 / 100.0),
        )
    } else {
        (None, None)
    };
    Some(ExtraCredits::known(used_usd, remaining_usd, limit_usd))
}

fn parse_money(value: Option<&Value>) -> Option<i64> {
    integer(value?.get("priceInCents")?)
}

fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse::<i64>().ok())
}

fn fixed_point_cents(value: i64) -> i64 {
    let cents = value as f64 / 1_000_000.0;
    if cents > 0.0 && cents < 1.0 {
        1
    } else {
        cents.round() as i64
    }
}

fn number(value: &Value) -> Option<f64> {
    let number = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    number.is_finite().then_some(number)
}

fn timestamp(value: &Value) -> Option<Timestamp> {
    if let Some(seconds) = value.as_i64() {
        return Timestamp::from_second(seconds).ok();
    }
    value.as_str()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_windows_are_stamped_before_the_request() {
        let mut sent_at = None;
        let snapshot = fetch_with("https://example.com", "test-token", |_, _, _| {
            sent_at = Some(Timestamp::now());
            Ok(
                r#"{"usages":{"limit_5h":{"used_ratio":0.5},"limit_7d":{"used_ratio":0.3}}}"#
                    .into(),
            )
        })
        .unwrap();
        let windows = snapshot.rate_limits.unwrap().windows;
        assert_eq!(windows.len(), 2);
        let stamp = windows[0].observed_at.unwrap();
        assert!(
            stamp <= sent_at.unwrap(),
            "{stamp} is after request {sent_at:?}"
        );
        assert_eq!(windows[1].observed_at, Some(stamp));
    }

    #[test]
    fn quota_usages_map_ratios_durations_and_month_scopes() {
        let snapshot = parse_response(
            &json!({
                "usages": {
                    "limit_5h": {"used_ratio":0.754,"reset_time":"2030-01-01T00:00:00Z"},
                    "limit_7d": {"used_ratio":"1.2","reset_time":"not-a-time"},
                    "limit_month_total": {"used_ratio":-0.1},
                    "limit_month_code": {"used_ratio":"0.345"}
                }
            })
            .to_string(),
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        let windows = snapshot.rate_limits.unwrap().windows;
        assert_eq!(windows.len(), 4);
        assert_eq!(
            windows
                .iter()
                .map(|w| w.used_percentage)
                .collect::<Vec<_>>(),
            vec![Some(75), Some(100), Some(0), Some(35)]
        );
        assert_eq!(
            windows.iter().map(|w| w.duration_mins).collect::<Vec<_>>(),
            vec![Some(300), Some(10_080), None, None]
        );
        assert_eq!(
            windows[0].resets_at,
            Some("2030-01-01T00:00:00Z".parse().unwrap())
        );
        assert_eq!(windows[1].resets_at, None);
        assert_eq!(windows[2].scope.as_ref().unwrap().id, "month_total");
        assert_eq!(windows[3].scope.as_ref().unwrap().id, "month_code");
        assert!(
            windows[2..]
                .iter()
                .all(|w| w.scope.as_ref().unwrap().label.chars().count() <= 3)
        );
    }

    #[test]
    fn token_requires_more_than_sixty_seconds_of_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        for (offset, accepted) in [(3_600, true), (60, false), (-1, false)] {
            std::fs::write(
                &path,
                json!({
                    "access_token":"sentinel-secret",
                    "refresh_token":"refresh-secret",
                    "expires_at":Timestamp::now().as_second() + offset
                })
                .to_string(),
            )
            .unwrap();
            let result = load_token(&path);
            assert_eq!(result.is_ok(), accepted);
            if let Err(error) = result {
                assert!(!error.to_string().contains("sentinel-secret"));
                assert!(!error.to_string().contains("refresh-secret"));
            }
        }
    }

    #[test]
    fn managed_oauth_host_and_headers_are_fixed() {
        assert_eq!(
            official_usage_url_for("https://api.kimi.com/coding/v1/"),
            Some(MAINLAND_USAGE_URL)
        );
        assert_eq!(
            official_usage_url_for("https://api.kimi.ai/coding/v1"),
            Some(GLOBAL_USAGE_URL)
        );
        assert_eq!(official_usage_url_for(MAINLAND_USAGE_URL), None);
        assert_eq!(
            official_usage_url_for("https://proxy.invalid/coding/v1"),
            None
        );
        let headers = usage_headers("sentinel-secret");
        assert_eq!(headers[0], ("Accept", "application/json".to_owned()));
        assert_eq!(
            headers[1],
            ("Authorization", "Bearer sentinel-secret".to_owned())
        );
    }

    #[test]
    fn quota_usages_drop_absent_and_invalid_ratios() {
        for ratio in [
            Value::Null,
            json!("NaN"),
            json!("infinity"),
            json!(""),
            json!({}),
        ] {
            let snapshot = parse_response(
                &json!({"usages":{
                    "limit_5h":{"used_ratio":ratio},
                    "limit_7d":{"reset_time":"2030-01-01T00:00:00Z"},
                    "limit_month_code":{"used_ratio":0.5}
                }})
                .to_string(),
                Timestamp::UNIX_EPOCH,
            )
            .unwrap();
            let windows = snapshot.rate_limits.unwrap().windows;
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0].scope.as_ref().unwrap().id, "month_code");
        }
    }

    #[test]
    fn quota_rejects_legacy_only_and_keeps_booster_only() {
        assert!(matches!(
            parse_response(
                r#"{"usage":{"limit":100,"used":25},"limits":[]}"#,
                Timestamp::UNIX_EPOCH
            ),
            Err(Error::Schema { .. })
        ));
        assert!(matches!(
            parse_response(r#"{"plan":"Code"}"#, Timestamp::UNIX_EPOCH),
            Err(Error::Schema { .. })
        ));
        let snapshot = parse_response(
            &json!({"boosterWallet":{
                "balance":{"type":"BOOSTER","amount":500000000,"amountLeft":125000000},
                "monthlyChargeLimitEnabled":true,
                "monthlyChargeLimit":{"priceInCents":500,"currency":"USD"},
                "monthlyUsed":{"priceInCents":125,"currency":"USD"}
            }})
            .to_string(),
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        assert!(snapshot.rate_limits.is_none());
        assert_eq!(
            snapshot.extra_credits,
            Some(ExtraCredits::known(Some(1.25), Some(1.25), Some(5.0)))
        );
        assert_eq!(snapshot.plan.as_deref(), Some("Code"));
    }

    #[test]
    fn non_usd_booster_and_empty_success_are_rejected() {
        let body = json!({
            "boosterWallet":{
                "balance":{"type":"BOOSTER","amount":1,"amountLeft":1},
                "monthlyChargeLimitEnabled":true,
                "monthlyChargeLimit":{"priceInCents":100,"currency":"EUR"}
            }
        });
        assert!(matches!(
            parse_response(&body.to_string(), Timestamp::UNIX_EPOCH),
            Err(Error::Schema { .. })
        ));
        assert!(matches!(
            parse_response("{}", Timestamp::UNIX_EPOCH),
            Err(Error::Schema { .. })
        ));
    }

    #[test]
    fn quota_probe_rejects_non_string_refresh_token_uses_named_slot_and_guards_custom_base() {
        use std::collections::BTreeMap;

        use crate::agents::AccountUsageProbe;
        use crate::agents::capabilities::AccountCapability;

        let dir = tempfile::tempdir().unwrap();
        let now = Timestamp::now().as_second();

        let kimi_home = dir.path().join("kimi-home");
        let creds_dir = kimi_home.join("credentials");
        std::fs::create_dir_all(&creds_dir).unwrap();
        let config = kimi_home.join("config.toml");
        let named_slot = creds_dir.join("kimi-code-env-slot1.json");
        let default_slot = creds_dir.join("kimi-code.json");

        std::fs::write(
            &config,
            concat!(
                "[providers.\"managed:kimi-code\"]\n",
                "base_url = \"https://api.kimi.ai/coding/v1\"\n",
                "oauth = { key = \"oauth/kimi-code-env-slot1\" }\n",
            ),
        )
        .unwrap();
        std::fs::write(
            &named_slot,
            json!({
                "access_token": "tok",
                "refresh_token": 123,
                "expires_at": now - 10
            })
            .to_string(),
        )
        .unwrap();
        let named_stamp = file_mtime_ms(&named_slot);
        assert!(named_stamp.is_some());

        let base_frame = BTreeMap::from([
            (
                "KIMI_CODE_HOME".to_owned(),
                kimi_home.to_string_lossy().into_owned(),
            ),
            (
                "RIMZ_KIMI_CONFIG".to_owned(),
                config.to_string_lossy().into_owned(),
            ),
        ]);
        let empty = BTreeMap::new();

        let slot_parse_err =
            crate::utils::env::with_frame(base_frame.clone(), dir.path().to_path_buf(), || {
                super::super::KimiAdapter.probe_account_usage(&empty)
            });
        match slot_parse_err {
            AccountUsageProbe::Failed(identity) => {
                assert_eq!(identity.credentials_stamp, named_stamp);
            }
            other => panic!("expected Failed on malformed named slot, got {other:?}"),
        }

        std::fs::write(
            &named_slot,
            json!({
                "access_token": "expired",
                "refresh_token": "ok",
                "expires_at": now - 10
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(&default_slot, "{malformed").unwrap();
        let expired_slot_stamp = file_mtime_ms(&named_slot);
        let slot_expired =
            crate::utils::env::with_frame(base_frame.clone(), dir.path().to_path_buf(), || {
                super::super::KimiAdapter.probe_account_usage(&empty)
            });
        match slot_expired {
            AccountUsageProbe::NoCredentials(identity) => {
                assert_eq!(identity.credentials_stamp, expired_slot_stamp);
            }
            other => panic!("expected NoCredentials on expired named slot, got {other:?}"),
        }

        std::fs::write(
            &config,
            concat!(
                "[providers.\"managed:kimi-code\"]\n",
                "base_url = \"https://proxy.invalid/coding/v1\"\n",
            ),
        )
        .unwrap();
        let custom_config_base =
            crate::utils::env::with_frame(base_frame.clone(), dir.path().to_path_buf(), || {
                super::super::KimiAdapter.probe_account_usage(&empty)
            });
        assert!(
            matches!(custom_config_base, AccountUsageProbe::NoCredentials(_)),
            "custom config base must refuse before reading malformed token, got {custom_config_base:?}"
        );

        std::fs::write(
            &config,
            concat!(
                "[providers.\"managed:kimi-code\"]\n",
                "base_url = \"https://api.kimi.ai/coding/v1\"\n",
            ),
        )
        .unwrap();
        let mut env_override_frame = base_frame;
        env_override_frame.insert(
            "KIMI_CODE_BASE_URL".to_owned(),
            "https://proxy.invalid/coding/v1".to_owned(),
        );
        let custom_env_base =
            crate::utils::env::with_frame(env_override_frame, dir.path().to_path_buf(), || {
                super::super::KimiAdapter.probe_account_usage(&empty)
            });
        assert!(
            matches!(custom_env_base, AccountUsageProbe::NoCredentials(_)),
            "custom env base must refuse before reading malformed token, got {custom_env_base:?}"
        );
    }

    #[test]
    fn blank_plan_falls_back_to_plan_name() {
        for blank in ["", "   "] {
            let body = json!({
                "usages": {"limit_5h": {"used_ratio": 0.25}},
                "plan": blank,
                "planName": "  Pro  ",
            })
            .to_string();
            let snapshot = parse_response(&body, Timestamp::UNIX_EPOCH).unwrap();
            assert_eq!(snapshot.plan.as_deref(), Some("Pro"), "plan={blank:?}");
        }
    }

    #[test]
    fn booster_wallet_rejects_non_usd_currency_even_without_price_in_cents() {
        for wallet in [
            json!({
                "balance": {"type": "BOOSTER", "amount": 500_000_000, "amountLeft": 250_000_000},
                "monthlyChargeLimitEnabled": false,
                "monthlyChargeLimit": {"currency": "CNY"}
            }),
            json!({
                "balance": {"type": "BOOSTER", "amount": 500_000_000, "amountLeft": 250_000_000},
                "monthlyChargeLimitEnabled": false,
                "monthlyUsed": {"currency": "EUR"}
            }),
        ] {
            let body = json!({
                "usages": {"limit_5h": {"used_ratio": 0.1}},
                "boosterWallet": wallet,
            })
            .to_string();
            let snapshot = parse_response(&body, Timestamp::UNIX_EPOCH).unwrap();
            assert!(
                snapshot.extra_credits.is_none(),
                "non-USD currency without priceInCents must drop extra_credits: {body}"
            );
        }

        let usd_without_cents = json!({
            "usages": {"limit_5h": {"used_ratio": 0.1}},
            "boosterWallet": {
                "balance": {"type": "BOOSTER", "amount": 500_000_000, "amountLeft": 250_000_000},
                "monthlyChargeLimitEnabled": false,
                "monthlyChargeLimit": {"currency": "USD"}
            }
        })
        .to_string();
        let snapshot = parse_response(&usd_without_cents, Timestamp::UNIX_EPOCH).unwrap();
        assert!(snapshot.extra_credits.is_some());
    }

    #[test]
    fn load_token_redacts_credential_parse_errors() {
        use crate::agents::credits::AccountUsageReportable as _;

        let dir = tempfile::tempdir().unwrap();
        for (name, body, secret) in [
            (
                "bad-expires.json",
                r#"{"access_token":"tok","expires_at":"opaque-expires-marker"}"#,
                "opaque-expires-marker",
            ),
            (
                "bare-string.json",
                r#""opaque-token-marker""#,
                "opaque-token-marker",
            ),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            let err = load_token(&path).unwrap_err();
            assert_eq!(err.fault(), AccountUsageFault::Transient);
            let message = err.to_string();
            assert!(
                !message.contains(secret),
                "parse error must not leak credential bytes: {message}"
            );
        }
    }
}
