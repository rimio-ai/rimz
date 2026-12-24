use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::Deserialize;
use serde_json::Value;

use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::context::{AgentAccount, RateLimitWindow, WindowSource};
use crate::agents::payload::non_empty_trimmed;

pub(super) fn budget_window(
    utilization: Option<f64>,
    resets_at: Option<jiff::Timestamp>,
    duration_mins: Option<u32>,
    source: WindowSource,
) -> Option<RateLimitWindow> {
    let used_percentage = utilization.map(|value| {
        let clamped = value.clamp(0.0, 100.0);
        if clamped > 0.0 && clamped < 100.0 {
            clamped.round().min(99.0) as u8
        } else {
            clamped.round() as u8
        }
    });
    (used_percentage.is_some() || resets_at.is_some()).then_some(RateLimitWindow {
        used_percentage,
        resets_at,
        duration_mins,
        source,
        ..Default::default()
    })
}

fn auth_status_command(login_env: &BTreeMap<String, String>) -> Command {
    let mut command = crate::child_process::command("claude");
    command.args(["auth", "status"]).stdin(Stdio::null());
    for key in [
        "CLAUDE_CONFIG_DIR",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    ] {
        command.env_remove(key);
    }
    command.envs(login_env);
    command
}

pub(super) fn probe(login_env: &BTreeMap<String, String>) -> AccountProbe {
    let mut command = auth_status_command(login_env);
    let Ok(output) = crate::proc::run_bounded_output(
        &mut command,
        crate::agents::account::INFORMATIONAL_PROBE_TIMEOUT,
    ) else {
        return AccountProbe::Unavailable(AccountProbeError::SpawnFailed);
    };
    if output.timed_out {
        return AccountProbe::Unavailable(AccountProbeError::TimedOut);
    }
    let mut probe = exit_outcome(output.status.code(), &output.stdout, login_env);
    if let AccountProbe::Found(account) = &mut probe {
        account.credentials_updated_at_ms = super::oauth_usage::credentials_stamp(login_env);
        if let Ok(bytes) = super::oauth_usage::read_credentials_bytes(login_env) {
            apply_credentials_metadata(account, &bytes);
        }
    }
    probe
}

fn apply_credentials_metadata(account: &mut AgentAccount, bytes: &[u8]) {
    account.account_key = super::oauth_usage::parse_account_key(bytes).ok();
    if account.plan.as_deref() == Some("max")
        && let Some(plan) =
            max_plan_for_tier(super::oauth_usage::parse_max_rate_limit_tier(bytes).as_deref())
    {
        account.plan = Some(plan.to_owned());
    }
}

pub(super) fn max_plan_for_tier(rate_limit_tier: Option<&str>) -> Option<&'static str> {
    match rate_limit_tier {
        Some("default_claude_max_5x") => Some("max_5x"),
        Some("default_claude_max_20x") => Some("max_20x"),
        _ => None,
    }
}

pub(super) fn profile_fingerprint(email: &str, organization: &str) -> Option<String> {
    let email = non_empty_trimmed(email)?.to_lowercase();
    let organization = non_empty_trimmed(organization)?;
    Some(super::oauth_usage::hashed_pair(
        b"rimz/claude-profile-owner/v1",
        &email,
        &organization,
    ))
}

fn exit_outcome(
    code: Option<i32>,
    stdout: &[u8],
    login_env: &BTreeMap<String, String>,
) -> AccountProbe {
    if code == Some(0) {
        return parse_claude_auth(stdout, login_env);
    }
    match serde_json::from_slice::<ClaudeAuthStatus>(stdout) {
        Ok(status) if status.logged_in == Some(false) => AccountProbe::LoggedOut,
        _ => AccountProbe::Unavailable(AccountProbeError::ExitNonZero(code)),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ClaudeAuthStatus {
    logged_in: Option<bool>,
    auth_method: Option<String>,
    subscription_type: Option<String>,
    email: Option<String>,
    org_id: Option<String>,
}

fn parse_claude_auth(stdout: &[u8], login_env: &BTreeMap<String, String>) -> AccountProbe {
    let Ok(status) = serde_json::from_slice::<ClaudeAuthStatus>(stdout) else {
        return AccountProbe::Unavailable(AccountProbeError::UnparseableOutput);
    };
    if status.logged_in == Some(false) {
        return AccountProbe::LoggedOut;
    }
    let auth_method = status.auth_method.as_deref().and_then(non_empty_trimmed);
    let plan = status
        .subscription_type
        .as_deref()
        .and_then(non_empty_trimmed);
    if status.logged_in != Some(true) && plan.is_none() && auth_method.is_none() {
        return AccountProbe::LoggedOut;
    }
    let metered = auth_method.as_deref().map(|method| match method {
        "apiKey" | "api_key" | "api_key_helper" => false,
        "oauth_token" => !is_console_login(login_env),
        _ => true,
    });
    let profile_fingerprint = (auth_method.as_deref() == Some("claude.ai"))
        .then(|| profile_fingerprint(status.email.as_deref()?, status.org_id.as_deref()?))
        .flatten();
    AccountProbe::Found(AgentAccount {
        plan,
        metered,
        profile_fingerprint,
        ..Default::default()
    })
}

fn is_console_login(login_env: &BTreeMap<String, String>) -> bool {
    const TOKEN_SOURCES: [&str; 3] = [
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    ];
    if TOKEN_SOURCES
        .iter()
        .any(|key| login_env.get(*key).is_some_and(|value| !value.is_empty()))
    {
        return false;
    }
    if let Ok(path) = super::install::claude_settings_path(login_env) {
        let Ok(settings) = crate::agents::settings_json::read_json_object("claude", &path) else {
            return false;
        };
        if settings
            .get("env")
            .and_then(Value::as_object)
            .is_some_and(|env| {
                TOKEN_SOURCES.iter().any(|key| {
                    env.get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                })
            })
        {
            return false;
        }
    }
    let env_value = |key: &str| {
        login_env
            .get(key)
            .and_then(|value| non_empty_trimmed(value))
    };
    let Some(root) = env_value("ANTHROPIC_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| env_value("XDG_CONFIG_HOME").map(|home| PathBuf::from(home).join("anthropic")))
        .or_else(|| env_value("HOME").map(|home| PathBuf::from(home).join(".config/anthropic")))
    else {
        return false;
    };
    let profile = env_value("ANTHROPIC_PROFILE")
        .or_else(|| {
            std::fs::read_to_string(root.join("active_config"))
                .ok()
                .and_then(|text| non_empty_trimmed(&text))
        })
        .unwrap_or_else(|| "default".to_owned());
    let Some(config) = std::fs::read(root.join("configs").join(format!("{profile}.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    let Some(auth) = config.get("authentication") else {
        return false;
    };
    match auth.get("type").and_then(Value::as_str) {
        Some("oidc_federation") => true,
        Some("user_oauth") => {
            let credentials = match auth.get("credentials_path") {
                None | Some(Value::Null) => {
                    root.join("credentials").join(format!("{profile}.json"))
                }
                Some(Value::String(path)) => PathBuf::from(path),
                _ => return false,
            };
            std::fs::metadata(&credentials).is_ok_and(|meta| meta.is_file() && meta.len() != 0)
                && std::fs::read(&credentials)
                    .is_ok_and(|bytes| !bytes.iter().all(u8::is_ascii_whitespace))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
