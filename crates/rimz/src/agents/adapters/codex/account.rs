//! Codex's out-of-band account probe: `auth.json`, then `codex login status`.
//!
//! The file path keeps the common case cheap and distinguishes a metered
//! ChatGPT subscription from an unmetered API key. Codex can instead keep
//! credentials in the OS keyring; when no file exists, the CLI status command
//! supplies the same distinction. Best-effort and producer-only — see
//! [`crate::agents::account`] for the probe contract.
//!
//! [`AgentDefinition::probe_account`]: crate::agents::AgentDefinition::probe_account

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;
use serde_json::Value;

use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::capabilities::LaunchCapability;
use crate::agents::context::{
    AgentAccount, AgentRateLimits, RateLimitWindow, RateLimitWindowScope, WindowSource,
};
use crate::agents::payload::non_empty_trimmed;
use crate::agents::{AccountUsageSnapshot, ExtraCredits};

const FIVE_HOUR_MINS: u32 = 5 * 60;

/// Transport-neutral input for one Codex/OpenAI rate-limit row.
#[derive(Debug)]
pub(crate) struct UsageWindow {
    pub(crate) used_percentage: Option<f64>,
    pub(crate) resets_at: Option<jiff::Timestamp>,
    pub(crate) duration_mins: Option<u32>,
    pub(crate) scope: Option<RateLimitWindowScope>,
    pub(crate) source: WindowSource,
}

/// Transport-neutral input for Codex paid credits.
#[derive(Debug)]
pub(crate) struct UsageCredits {
    pub(crate) has_credits: Option<bool>,
    pub(crate) unlimited: Option<bool>,
    pub(crate) overage_limit_reached: Option<bool>,
    pub(crate) balance: Option<f64>,
}

/// Normalize Codex/OpenAI account usage after transport-specific parsing.
pub(crate) fn normalize_usage(
    plan: Option<String>,
    windows: impl IntoIterator<Item = UsageWindow>,
    credits: Option<UsageCredits>,
) -> AccountUsageSnapshot {
    let mut windows: Vec<RateLimitWindow> = windows
        .into_iter()
        .map(|window| RateLimitWindow {
            used_percentage: window
                .used_percentage
                .map(|value| value.round().clamp(0.0, 100.0) as u8),
            resets_at: window.resets_at,
            duration_mins: window.duration_mins,
            scope: window.scope,
            source: window.source,
            ..Default::default()
        })
        .filter(|window| {
            window.used_percentage.is_some()
                || window.resets_at.is_some()
                || window.duration_mins.is_some()
                || window.scope.is_some()
        })
        .collect();
    let completes_five_hour = windows.iter().any(|window| {
        window.scope.is_none() && window.duration_mins.is_some() && window.source.is_authoritative()
    });
    if completes_five_hour
        && !windows
            .iter()
            .any(|window| window.scope.is_none() && window.duration_mins == Some(FIVE_HOUR_MINS))
    {
        windows.push(RateLimitWindow {
            duration_mins: Some(FIVE_HOUR_MINS),
            source: WindowSource::Authoritative,
            lifted: true,
            ..Default::default()
        });
    }
    windows.sort_by_key(|window| window.duration_mins.unwrap_or(u32::MAX));
    AccountUsageSnapshot {
        rate_limits: (!windows.is_empty()).then_some(AgentRateLimits { windows }),
        extra_credits: credits.and_then(normalize_credits),
        plan: plan.as_deref().and_then(non_empty_trimmed),
        ..Default::default()
    }
}

/// Codex reports `credits.balance` in credits, not dollars. The rate is read
/// off user-reported account data (62,500 credits against a $2,500 balance),
/// not an upstream protocol guarantee.
const CREDITS_PER_USD: f64 = 25.0;

pub(crate) fn normalize_credits(credits: UsageCredits) -> Option<ExtraCredits> {
    if credits.overage_limit_reached == Some(true) {
        return Some(ExtraCredits::known(None, Some(0.0), None));
    }
    if credits.unlimited == Some(true) {
        return Some(ExtraCredits::Unlimited);
    }
    if let Some(balance) = credits.balance {
        return Some(ExtraCredits::known(
            None,
            Some(balance / CREDITS_PER_USD),
            None,
        ));
    }
    (credits.has_credits == Some(false)).then_some(ExtraCredits::Disabled)
}

pub(crate) fn parse_balance(value: &Value) -> Option<f64> {
    match value {
        Value::Number(value) => value.as_f64().filter(|value| value.is_finite()),
        Value::String(value) => value.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite())
    .map(|value| value.max(0.0))
}

/// Probe Codex's login from `~/.codex/auth.json` (honoring `CODEX_HOME`), then
/// fall back to `codex login status` when credentials live in the OS keyring.
/// A readable file remains authoritative; an unexpected file IO error is the
/// transient `Unavailable` arm.
pub(crate) fn probe(login_env: &BTreeMap<String, String>) -> AccountProbe {
    let Some(home) = super::CodexAdapter.config_home(login_env) else {
        return AccountProbe::LoggedOut;
    };
    let path = home.join("auth.json");
    match std::fs::read(&path) {
        Ok(bytes) => with_credentials_mtime(parse_codex_auth(&bytes), &path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => probe_login_status(login_env),
        Err(_) => AccountProbe::Unavailable(AccountProbeError::ReadFailed),
    }
}

fn with_credentials_mtime(probe: AccountProbe, path: &std::path::Path) -> AccountProbe {
    match probe {
        AccountProbe::Found(mut account) => {
            account.credentials_updated_at_ms = crate::agents::account::file_mtime_ms(path);
            AccountProbe::Found(account)
        }
        other => other,
    }
}

fn probe_login_status(login_env: &BTreeMap<String, String>) -> AccountProbe {
    probe_login_status_with(&mut login_status_command(
        &super::app_server::codex_bin(),
        login_env,
    ))
}

fn login_status_command(bin: &Path, login_env: &BTreeMap<String, String>) -> Command {
    let mut command = crate::child_process::command(bin);
    command.args(["login", "status"]).stdin(Stdio::null());
    super::forward_login_env(&mut command, login_env);
    command
}

fn probe_login_status_with(command: &mut Command) -> AccountProbe {
    let Ok(output) = crate::proc::run_bounded_output(
        command,
        crate::agents::account::INFORMATIONAL_PROBE_TIMEOUT,
    ) else {
        return AccountProbe::Unavailable(AccountProbeError::SpawnFailed);
    };
    if output.timed_out {
        return AccountProbe::Unavailable(AccountProbeError::TimedOut);
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let probe = parse_login_status(&text);
    if matches!(probe, AccountProbe::Unavailable(_)) && !output.status.success() {
        return AccountProbe::Unavailable(AccountProbeError::ExitNonZero(output.status.code()));
    }
    probe
}

fn parse_login_status(text: &str) -> AccountProbe {
    let normalized = text.trim().to_ascii_lowercase();
    let mut metered = None;
    for line in normalized.lines() {
        let line = line.trim();
        if line == "not logged in" {
            return AccountProbe::LoggedOut;
        }
        if line.starts_with("api key configured - ") {
            metered = Some(Some(false));
            continue;
        }
        let Some(mode) = line.strip_prefix("logged in using ") else {
            continue;
        };
        metered = Some(if mode == "chatgpt" {
            Some(true)
        } else if mode.starts_with("an api key")
            || mode.starts_with("amazon bedrock api key")
            || mode.starts_with("amazon bedrock aws access keys")
        {
            Some(false)
        } else {
            None
        });
    }
    let Some(metered) = metered else {
        return AccountProbe::Unavailable(AccountProbeError::UnparseableOutput);
    };
    AccountProbe::Found(AgentAccount {
        metered,
        ..Default::default()
    })
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CodexAuth {
    #[serde(default)]
    pub(super) auth_mode: Option<String>,
    #[serde(default, rename = "OPENAI_API_KEY")]
    pub(super) openai_api_key: Option<String>,
    #[serde(default)]
    pub(super) tokens: Option<CodexTokens>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CodexTokens {
    #[serde(default)]
    pub(super) access_token: Option<String>,
    #[serde(default)]
    pub(super) account_id: Option<String>,
}

/// Map a `~/.codex/auth.json` payload onto a probe outcome by login shape: a
/// non-empty `OPENAI_API_KEY` is an unmetered API-key login (the dashboard's `∞`
/// bar) unless `auth_mode` selects ChatGPT, and a `tokens` block is a metered
/// ChatGPT subscription login. The plan
/// tier and budget windows ride the live app-server context, so an idle login
/// carries no plan label here. `LoggedOut` when neither login is present, or the
/// file is unparseable — a corrupt auth file is rewritten on the next login, and
/// the read is cheap, so there is nothing a short retry would recover.
fn parse_codex_auth(auth_json: &[u8]) -> AccountProbe {
    let Ok(auth) = serde_json::from_slice::<CodexAuth>(auth_json) else {
        return AccountProbe::LoggedOut;
    };
    let chatgpt_selected = matches!(
        auth.auth_mode.as_deref(),
        Some("chatgpt" | "chatgptAuthTokens")
    );
    if !chatgpt_selected
        && auth
            .openai_api_key
            .as_deref()
            .is_some_and(|key| !key.is_empty())
    {
        return AccountProbe::Found(AgentAccount {
            metered: Some(false),
            ..Default::default()
        });
    }
    if let Some(tokens) = auth.tokens
        && tokens.access_token.is_some_and(|token| !token.is_empty())
    {
        let account_id = tokens.account_id.as_deref().and_then(non_empty_trimmed);
        // The usage read names its owner by the same account id.
        return AccountProbe::Found(AgentAccount {
            account_key: account_id.clone(),
            account_id,
            metered: Some(true),
            ..Default::default()
        });
    }
    AccountProbe::LoggedOut
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pull the account out of a `Found` outcome, or fail the test with `label`.
    fn found(probe: AccountProbe, label: &str) -> AgentAccount {
        match probe {
            AccountProbe::Found(account) => account,
            other => panic!("expected {label}, got {other:?}"),
        }
    }

    fn command_envs(command: &Command) -> Vec<(&str, Option<&str>)> {
        command
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.and_then(|v| v.to_str())))
            .collect()
    }

    #[test]
    fn the_login_status_probe_runs_under_the_account_and_its_database_home() {
        let login_env = BTreeMap::from([
            ("CODEX_HOME".to_owned(), "/srv/work".to_owned()),
            ("CODEX_SQLITE_HOME".to_owned(), "/home/u/.codex".to_owned()),
            ("HOME".to_owned(), "/home/u".to_owned()),
        ]);
        let command = login_status_command(Path::new("/opt/override/codex"), &login_env);
        assert_eq!(command.get_program(), "/opt/override/codex");
        assert_eq!(
            command_envs(&command),
            [
                ("CODEX_HOME", Some("/srv/work")),
                ("CODEX_SQLITE_HOME", Some("/home/u/.codex")),
                ("HOME", Some("/home/u")),
            ]
        );
    }

    #[test]
    fn the_native_login_status_probe_does_not_inherit_an_exported_home() {
        let env = BTreeMap::from([
            ("CODEX_HOME".to_owned(), String::new()),
            ("HOME".to_owned(), "/home/u".to_owned()),
        ]);
        let command = login_status_command(Path::new("codex"), &env);
        assert_eq!(
            command_envs(&command),
            [
                ("CODEX_HOME", None),
                ("CODEX_SQLITE_HOME", None),
                ("HOME", Some("/home/u")),
            ]
        );
    }

    #[test]
    fn parses_codex_auth_metering_and_logged_out_states() {
        let json = br#"{ "OPENAI_API_KEY": "sk-abc", "tokens": null }"#;
        let account = found(parse_codex_auth(json), "api-key login");
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(false));

        let json = br#"{
            "OPENAI_API_KEY": "sk-abc",
            "tokens": { "access_token": "ya29-token", "account_id": "acc_1" }
        }"#;
        let account = found(parse_codex_auth(json), "mixed API-key and ChatGPT login");
        assert_eq!(account.account_id, None);
        assert_eq!(account.metered, Some(false));

        for (mode, metered, account_id) in [
            ("chatgpt", true, Some("acc_1")),
            ("chatgptAuthTokens", true, Some("acc_1")),
            ("apikey", false, None),
        ] {
            let mut auth: serde_json::Value = serde_json::from_slice(json).unwrap();
            auth["auth_mode"] = mode.into();
            let account = found(parse_codex_auth(auth.to_string().as_bytes()), mode);
            assert_eq!(account.metered, Some(metered), "{mode}");
            assert_eq!(account.account_id.as_deref(), account_id, "{mode}");
        }

        let json = br#"{
            "OPENAI_API_KEY": null,
            "tokens": { "access_token": "ya29-token", "account_id": "acc_1" }
        }"#;
        let account = found(parse_codex_auth(json), "chatgpt login");
        // The plan tier and budgets ride the live app-server context, not the file.
        assert_eq!(account.plan, None);
        assert_eq!(account.account_id.as_deref(), Some("acc_1"));
        // The usage read names its owner by the same id.
        assert_eq!(account.account_key.as_deref(), Some("acc_1"));
        assert_eq!(account.metered, Some(true));

        // A readable auth file remains authoritative. The CLI fallback is only
        // for a missing file, which is the keyring-backed credential shape.
        assert!(matches!(
            parse_codex_auth(br#"{ "OPENAI_API_KEY": null }"#),
            AccountProbe::LoggedOut
        ));
        assert!(matches!(
            parse_codex_auth(br#"{ "tokens": { "access_token": "" } }"#),
            AccountProbe::LoggedOut
        ));
        assert!(matches!(
            parse_codex_auth(b"not json"),
            AccountProbe::LoggedOut
        ));
    }

    #[test]
    fn file_probe_carries_credential_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let json = br#"{ "OPENAI_API_KEY": "sk-abc" }"#;
        std::fs::write(&path, json).unwrap();
        let account = found(
            with_credentials_mtime(parse_codex_auth(json), &path),
            "file login",
        );
        assert!(account.credentials_updated_at_ms.is_some());
    }

    #[test]
    fn parses_cli_login_status_for_keyring_credentials() {
        // Strings mirror Codex `run_login_status` output verbatim (0.150.1);
        // `AuthMode::AgentIdentity` prints "access token", not "agent identity".
        for (line, expected) in [
            ("Logged in using ChatGPT\n", Some(true)),
            (
                "Logged in using an API key - sk-proj-***abcd\n",
                Some(false),
            ),
            ("Logged in using Amazon Bedrock API key\n", Some(false)),
            (
                "Logged in using Amazon Bedrock AWS access keys\n",
                Some(false),
            ),
            ("Logged in using workload identity\n", None),
            ("Logged in using access token\n", None),
            ("Logged in using personal access token\n", None),
        ] {
            assert_eq!(found(parse_login_status(line), line).metered, expected);
        }
        assert!(matches!(
            parse_login_status("Not logged in\n"),
            AccountProbe::LoggedOut
        ));
        assert!(matches!(
            parse_login_status("Error checking login status: boom\n"),
            AccountProbe::Unavailable(AccountProbeError::UnparseableOutput)
        ));
    }

    #[test]
    fn parses_codex_0_177_1_api_key_and_signed_out_login_status() {
        for text in [
            "API key configured - sk-dummy***56789\nAuthentication is checked when you send a request.\n",
            "API key configured - ***\nAuthentication is checked when you send a request.\n",
        ] {
            assert_eq!(found(parse_login_status(text), text).metered, Some(false));
        }
        assert!(matches!(
            parse_login_status("Not logged in\n"),
            AccountProbe::LoggedOut
        ));
        for text in [
            "Authentication is checked when you send a request.\n",
            "API key configured\n",
        ] {
            assert!(
                matches!(
                    parse_login_status(text),
                    AccountProbe::Unavailable(AccountProbeError::UnparseableOutput)
                ),
                "{text}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn nonzero_cli_logout_is_authoritative() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'Not logged in\\n' >&2; exit 1"]);

        assert!(matches!(
            probe_login_status_with(&mut command),
            AccountProbe::LoggedOut
        ));

        let mut failed = Command::new("/bin/sh");
        failed.args(["-c", "exit 7"]);
        assert!(matches!(
            probe_login_status_with(&mut failed),
            AccountProbe::Unavailable(AccountProbeError::ExitNonZero(Some(7)))
        ));
        assert!(matches!(
            probe_login_status_with(&mut Command::new("/nonexistent/rimz-account-probe")),
            AccountProbe::Unavailable(AccountProbeError::SpawnFailed)
        ));
    }

    #[test]
    fn usage_normalization_orders_clamps_credits_and_lifts_missing_five_hour() {
        let usage = normalize_usage(
            Some(" pro ".to_owned()),
            [UsageWindow {
                used_percentage: Some(120.0),
                resets_at: None,
                duration_mins: Some(43_800),
                scope: None,
                source: WindowSource::Authoritative,
            }],
            Some(UsageCredits {
                has_credits: Some(false),
                unlimited: None,
                overage_limit_reached: None,
                balance: Some(12.5),
            }),
        );
        assert_eq!(usage.plan.as_deref(), Some("pro"));
        let windows = usage.rate_limits.unwrap().windows;
        assert_eq!(windows[0].duration_mins, Some(300));
        assert!(windows[0].lifted);
        assert_eq!(windows[1].duration_mins, Some(43_800));
        assert_eq!(windows[1].used_percentage, Some(100));
        assert_eq!(
            usage.extra_credits,
            Some(ExtraCredits::known(None, Some(0.5), None))
        );
    }

    #[test]
    fn real_five_hour_and_non_temporal_readings_are_not_lifted() {
        let real = normalize_usage(
            None,
            [UsageWindow {
                used_percentage: Some(42.0),
                resets_at: None,
                duration_mins: Some(300),
                scope: None,
                source: WindowSource::Authoritative,
            }],
            None,
        );
        assert_eq!(real.rate_limits.unwrap().windows.len(), 1);

        for window in [
            UsageWindow {
                used_percentage: Some(42.0),
                resets_at: None,
                duration_mins: Some(10_080),
                scope: None,
                source: WindowSource::BestEffort,
            },
            UsageWindow {
                used_percentage: Some(42.0),
                resets_at: None,
                duration_mins: None,
                scope: Some(RateLimitWindowScope {
                    id: "named".to_owned(),
                    label: "Named".to_owned(),
                }),
                source: WindowSource::Authoritative,
            },
        ] {
            let usage = normalize_usage(None, [window], None);
            assert!(
                usage
                    .rate_limits
                    .unwrap()
                    .windows
                    .iter()
                    .all(|row| !row.lifted)
            );
        }
    }
}
