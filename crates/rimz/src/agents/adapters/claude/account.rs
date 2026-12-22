//! Claude's out-of-band account probe: `claude auth status`.
//!
//! The subscription tier never rides the statusline, so the sidebar producer
//! probes it here ([`AgentDefinition::probe_account`]). Best-effort and
//! producer-only — see [`crate::agents::account`] for the probe contract.
//!
//! [`AgentDefinition::probe_account`]: crate::agents::AgentDefinition::probe_account

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::context::{AgentAccount, RateLimitWindow, RateLimitWindowScope, WindowSource};
use crate::agents::payload::non_empty_trimmed;

/// Claude's named subscription budget durations.
pub(crate) const FIVE_HOUR_MINS: u32 = 5 * 60;
pub(crate) const SEVEN_DAY_MINS: u32 = 7 * 24 * 60;

/// Normalize one already-parsed Claude subscription window.
pub(crate) fn budget_window(
    utilization: Option<f64>,
    resets_at: Option<jiff::Timestamp>,
    duration_mins: u32,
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
        duration_mins: Some(duration_mins),
        source,
        ..Default::default()
    })
}

/// Normalize a model-scoped window using the same rounding and omission rules as the parent budget.
pub(crate) fn model_sub_cap_window(
    display_name: &str,
    utilization: Option<f64>,
    resets_at: Option<jiff::Timestamp>,
    duration_mins: u32,
    source: WindowSource,
) -> Option<RateLimitWindow> {
    Some(RateLimitWindow {
        scope: Some(RateLimitWindowScope {
            id: format!("model:{}", display_name.to_ascii_lowercase()),
            label: display_name.to_owned(),
        }),
        ..budget_window(utilization, resets_at, duration_mins, source)?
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

/// Probe Claude's account via `claude auth status` (JSON on stdout). Captures
/// stdout only — never inherits stdio — so it stays quiet in a TUI. A spawn
/// failure or timeout is `Unavailable` (transient), not a logged-out account,
/// so a missing-then-installed binary recovers on the short retry TTL.
pub(crate) fn probe(login_env: &BTreeMap<String, String>) -> AccountProbe {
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
    // The usage identity's owner, so a usage read of this login matches it.
    account.account_key = super::oauth_usage::parse_account_key(bytes).ok();
    if account.plan.as_deref() == Some("max") {
        let tier = super::oauth_usage::parse_max_rate_limit_tier(bytes);
        refine_max_plan(account, tier.as_deref());
    }
}

pub(super) fn max_plan_for_tier(rate_limit_tier: Option<&str>) -> Option<&'static str> {
    match rate_limit_tier {
        Some("default_claude_max_5x") => Some("max_5x"),
        Some("default_claude_max_20x") => Some("max_20x"),
        _ => None,
    }
}

fn refine_max_plan(account: &mut AgentAccount, rate_limit_tier: Option<&str>) {
    if account.plan.as_deref() == Some("max")
        && let Some(plan) = max_plan_for_tier(rate_limit_tier)
    {
        account.plan = Some(plan.to_owned());
    }
}

pub(super) fn profile_fingerprint(email: &str, organization: &str) -> Option<String> {
    let email = non_empty_trimmed(email)?.to_lowercase();
    let organization = non_empty_trimmed(organization)?;
    let mut hasher = Sha256::new();
    hasher.update(b"rimz/claude-profile-owner/v1");
    hasher.update([0]);
    hasher.update(email.as_bytes());
    hasher.update([0]);
    hasher.update(organization.as_bytes());
    Some(hex::encode(hasher.finalize()))
}

/// What one finished `claude auth status` run says. The CLI exits non-zero
/// when logged out while still printing `"loggedIn": false`, so a failed exit
/// is a logout only when its stdout says exactly that; any other failed exit,
/// an error object included, is `Unavailable`.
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

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ClaudeAuthStatus {
    logged_in: Option<bool>,
    auth_method: Option<String>,
    subscription_type: Option<String>,
    email: Option<String>,
    org_id: Option<String>,
}

/// Map a `claude auth status` JSON payload onto a probe outcome. The auth method
/// and Console profile evidence determine metering; the subscription tier is
/// an independent display label.
/// Unparseable output is `Unavailable` (the CLI misbehaved — retry), not a
/// confident logout.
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
    let metered = auth_method.map(|method| match method.as_str() {
        "apiKey" | "api_key" | "api_key_helper" => false,
        "oauth_token" => !is_console_login(login_env),
        _ => true,
    });
    let profile_fingerprint = (status.auth_method.as_deref() == Some("claude.ai"))
        .then(|| profile_fingerprint(status.email.as_deref()?, status.org_id.as_deref()?))
        .flatten();
    AccountProbe::Found(AgentAccount {
        plan,
        metered,
        profile_fingerprint,
        ..Default::default()
    })
}

/// Whether an `oauth_token` login is a Claude Console profile. Auth status
/// reports `oauth_token` for every token source, so the login counts as
/// Console only when no higher-ranked source (an environment, settings, or FD
/// token) is configured and the shared Anthropic profile store resolves to a
/// usable profile. Any missing evidence leaves the login metered.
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
    let Ok(settings) = super::install::claude_settings_path(login_env)
        .and_then(|path| super::install::read_existing_json(&path))
    else {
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
            std::fs::metadata(credentials).is_ok_and(|meta| meta.is_file() && meta.len() != 0)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console_env(home: &std::path::Path) -> BTreeMap<String, String> {
        let store = home.join(".config/anthropic");
        std::fs::create_dir_all(store.join("configs")).unwrap();
        std::fs::create_dir_all(store.join("credentials")).unwrap();
        std::fs::write(
            store.join("configs/default.json"),
            r#"{"authentication":{"type":"user_oauth"}}"#,
        )
        .unwrap();
        std::fs::write(store.join("credentials/default.json"), "synthetic").unwrap();
        BTreeMap::from([
            ("HOME".to_owned(), home.to_str().unwrap().to_owned()),
            (
                "CLAUDE_CONFIG_DIR".to_owned(),
                home.to_str().unwrap().to_owned(),
            ),
        ])
    }

    fn metered(method: &str, env: &BTreeMap<String, String>) -> Option<bool> {
        let body = serde_json::json!({"loggedIn":true,"authMethod":method});
        let account = found(parse_claude_auth(body.to_string().as_bytes(), env), method);
        assert_eq!(account.plan, None);
        assert_eq!(account.profile_fingerprint, None);
        account.metered
    }

    #[test]
    fn oauth_token_requires_an_unblocked_usable_console_profile() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("console", false),
            ("ANTHROPIC_AUTH_TOKEN", true),
            ("CLAUDE_CODE_OAUTH_TOKEN", true),
            ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", true),
            ("settings-token", true),
            ("invalid-settings", true),
            ("missing-store", true),
            ("unknown-type", true),
            ("empty-credentials", true),
            ("oidc-federation", false),
            ("api-key-env", false),
            ("subscription", true),
            ("custom-credentials", false),
        ];
        let actual: Vec<_> = cases
            .iter()
            .map(|(case, _)| {
                let home = dir.path().join(case);
                let mut env = console_env(&home);
                let store = home.join(".config/anthropic");
                let config = store.join("configs/default.json");
                let credentials = store.join("credentials/default.json");
                match *case {
                    "settings-token" => std::fs::write(
                        home.join("settings.json"),
                        r#"{"env":{"CLAUDE_CODE_OAUTH_TOKEN":"synthetic"}}"#,
                    )
                    .unwrap(),
                    "invalid-settings" => {
                        std::fs::write(home.join("settings.json"), "not json").unwrap();
                    }
                    "missing-store" => std::fs::remove_dir_all(&store).unwrap(),
                    "unknown-type" => {
                        std::fs::write(&config, r#"{"authentication":{"type":"future"}}"#).unwrap()
                    }
                    "empty-credentials" => std::fs::write(&credentials, "").unwrap(),
                    "oidc-federation" => {
                        std::fs::write(&config, r#"{"authentication":{"type":"oidc_federation"}}"#)
                            .unwrap();
                        std::fs::remove_file(credentials).unwrap();
                    }
                    "api-key-env" => {
                        env.insert("ANTHROPIC_API_KEY".to_owned(), "synthetic".to_owned());
                    }
                    "custom-credentials" => {
                        std::fs::rename(&credentials, home.join("custom-credentials")).unwrap();
                        std::fs::write(
                            &config,
                            serde_json::json!({"authentication":{
                                "type":"user_oauth",
                                "credentials_path":home.join("custom-credentials")
                            }})
                            .to_string(),
                        )
                        .unwrap();
                    }
                    "console" | "subscription" => {}
                    blocker => {
                        env.insert(blocker.to_owned(), "synthetic".to_owned());
                    }
                }
                let method = if *case == "subscription" {
                    "claude.ai"
                } else {
                    "oauth_token"
                };
                (*case, metered(method, &env))
            })
            .collect();
        assert_eq!(actual, cases.map(|(case, expected)| (case, Some(expected))));
    }

    #[test]
    fn console_store_root_uses_config_dir_then_xdg_then_home() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = console_env(dir.path());
        env.insert("ANTHROPIC_CONFIG_DIR".to_owned(), " ".to_owned());
        env.insert("XDG_CONFIG_HOME".to_owned(), " ".to_owned());
        let mut actual = vec![metered("oauth_token", &env)];
        let xdg = dir.path().join("xdg");
        env.insert("XDG_CONFIG_HOME".to_owned(), format!(" {} ", xdg.display()));
        actual.push(metered("oauth_token", &env));
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::rename(dir.path().join(".config/anthropic"), xdg.join("anthropic")).unwrap();
        actual.push(metered("oauth_token", &env));
        let config = dir.path().join("explicit");
        env.insert(
            "ANTHROPIC_CONFIG_DIR".to_owned(),
            format!(" {} ", config.display()),
        );
        actual.push(metered("oauth_token", &env));
        std::fs::rename(xdg.join("anthropic"), &config).unwrap();
        actual.push(metered("oauth_token", &env));
        assert_eq!(actual, [false, true, false, true, false].map(Some));
    }

    #[test]
    fn console_profile_uses_env_then_active_config_then_default() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = console_env(dir.path());
        let store = dir.path().join(".config/anthropic");
        env.insert("ANTHROPIC_PROFILE".to_owned(), " ".to_owned());
        let mut actual = vec![metered("oauth_token", &env)];
        std::fs::write(store.join("active_config"), " active\n").unwrap();
        actual.push(metered("oauth_token", &env));
        std::fs::rename(
            store.join("configs/default.json"),
            store.join("configs/active.json"),
        )
        .unwrap();
        std::fs::rename(
            store.join("credentials/default.json"),
            store.join("credentials/active.json"),
        )
        .unwrap();
        actual.push(metered("oauth_token", &env));
        env.insert("ANTHROPIC_PROFILE".to_owned(), " chosen ".to_owned());
        actual.push(metered("oauth_token", &env));
        std::fs::rename(
            store.join("configs/active.json"),
            store.join("configs/chosen.json"),
        )
        .unwrap();
        std::fs::rename(
            store.join("credentials/active.json"),
            store.join("credentials/chosen.json"),
        )
        .unwrap();
        actual.push(metered("oauth_token", &env));
        assert_eq!(actual, [false, true, false, true, false].map(Some));
    }

    #[test]
    fn profile_binding_requires_subscription_identity_and_redacts_debug() {
        let accounts: Vec<_> = [
            serde_json::json!({
                "loggedIn":true,"authMethod":"claude.ai","email":"Work@example.test",
                "orgId":"00000000-0000-0000-0000-000000000001"
            }),
            serde_json::json!({
                "loggedIn":true,"authMethod":"claude.ai","email":"work@example.test",
                "orgId":"00000000-0000-0000-0000-000000000001"
            }),
            serde_json::json!({
                "loggedIn":true,"authMethod":"claude.ai","email":"work@example.test",
                "orgId":"00000000-0000-0000-0000-000000000002"
            }),
            serde_json::json!({
                "loggedIn":true,"authMethod":"claude.ai","email":"work@example.test"
            }),
            serde_json::json!({
                "loggedIn":true,"authMethod":"claude.ai","email":" ",
                "orgId":"00000000-0000-0000-0000-000000000001"
            }),
            serde_json::json!({
                "loggedIn":true,"authMethod":"api_key","email":"work@example.test",
                "orgId":"00000000-0000-0000-0000-000000000001"
            }),
            serde_json::json!({
                "loggedIn":true,"authMethod":"third_party","apiProvider":"gateway","email":"work@example.test",
                "orgId":"00000000-0000-0000-0000-000000000001"
            }),
        ]
        .iter()
        .map(|body| {
            found(
                parse_claude_auth(body.to_string().as_bytes(), &BTreeMap::new()),
                "identity",
            )
        })
        .collect();
        assert_eq!(
            accounts
                .iter()
                .map(|account| account.profile_fingerprint.is_some())
                .collect::<Vec<_>>(),
            vec![true, true, true, false, false, false, false]
        );
        assert_eq!(
            accounts[0].profile_fingerprint,
            accounts[1].profile_fingerprint
        );
        assert_ne!(
            accounts[0].profile_fingerprint,
            accounts[2].profile_fingerprint
        );
        let fingerprint = accounts[0].profile_fingerprint.as_ref().unwrap();
        assert!(!format!("{:?}", accounts[0]).contains(fingerprint));
        let value = serde_json::to_string(&accounts[0]).unwrap();
        assert!(
            !value.contains("example.test")
                && !value.contains("00000000-0000-0000-0000-000000000001")
        );
    }

    #[test]
    fn refines_only_max_plans_with_known_credential_tiers() {
        for (plan, tier, expected) in [
            (Some("max"), Some("default_claude_max_5x"), Some("max_5x")),
            (Some("max"), Some("default_claude_max_20x"), Some("max_20x")),
            (Some("max"), None, Some("max")),
            (Some("max"), Some("future_tier"), Some("max")),
            (Some("pro"), Some("default_claude_max_20x"), Some("pro")),
            (Some("team"), Some("default_claude_max_5x"), Some("team")),
            (None, Some("default_claude_max_20x"), None),
        ] {
            let mut account = AgentAccount {
                plan: plan.map(str::to_owned),
                metered: Some(true),
                ..Default::default()
            };
            refine_max_plan(&mut account, tier);
            assert_eq!(account.plan.as_deref(), expected, "{plan:?}: {tier:?}");
            assert_eq!(account.metered, Some(true));
        }
    }

    #[test]
    fn credentials_metadata_and_auth_status_env_contract() {
        let bytes = br#"{"claudeAiOauth":{"refreshToken":"rt-1","subscriptionType":"max","rateLimitTier":"default_claude_max_20x"}}"#;
        let mut keys = Vec::new();
        for (plan, expected) in [("max", "max_20x"), ("pro", "pro")] {
            let mut account = AgentAccount {
                plan: Some(plan.to_owned()),
                ..Default::default()
            };
            apply_credentials_metadata(&mut account, bytes);
            assert_eq!(account.plan.as_deref(), Some(expected));
            keys.push(account.account_key.expect("account_key"));
        }
        assert_eq!(keys[0], keys[1]);
        for contradictory in [
            br#"{"claudeAiOauth":{"subscriptionType":42,"rateLimitTier":"default_claude_max_20x"}}"#.as_slice(),
            br#"{"claudeAiOauth":{"subscriptionType":"pro","rateLimitTier":"default_claude_max_20x"}}"#,
            br#"{"claudeAiOauth":42}"#,
        ] {
            let mut account = AgentAccount {
                plan: Some("max".to_owned()),
                ..Default::default()
            };
            apply_credentials_metadata(&mut account, contradictory);
            assert_eq!(
                account.plan.as_deref(),
                Some("max"),
                "{}",
                String::from_utf8_lossy(contradictory)
            );
        }

        let env = BTreeMap::from([
            ("HOME".to_owned(), "/tmp/login-home".to_owned()),
            ("CLAUDE_CONFIG_DIR".to_owned(), "/tmp/claude-cfg".to_owned()),
        ]);
        let command = auth_status_command(&env);
        let envs: BTreeMap<_, _> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(envs.get("HOME"), Some(&Some("/tmp/login-home".to_owned())));
        assert_eq!(
            envs.get("CLAUDE_CONFIG_DIR"),
            Some(&Some("/tmp/claude-cfg".to_owned()))
        );
        for cleared in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ] {
            assert_eq!(envs.get(cleared), Some(&None), "{cleared}");
        }
        assert!(!envs.contains_key("PATH"));
    }

    /// Pull the account out of a `Found` outcome, or fail the test with `label`.
    fn found(probe: AccountProbe, label: &str) -> AgentAccount {
        match probe {
            AccountProbe::Found(account) => account,
            other => panic!("expected {label}, got {other:?}"),
        }
    }

    #[test]
    fn parses_metered_subscription_unmetered_api_key_and_failure_states() {
        let env = BTreeMap::new();
        let json = br#"{
            "loggedIn": true,
            "authMethod": "claude.ai",
            "apiProvider": "firstParty",
            "email": "user@example.com",
            "subscriptionType": "max"
        }"#;
        let account = found(parse_claude_auth(json, &env), "metered account");
        assert_eq!(account.plan.as_deref(), Some("max"));
        assert_eq!(account.metered, Some(true));

        let json = br#"{ "loggedIn": true, "authMethod": "claude.ai" }"#;
        let account = found(
            parse_claude_auth(json, &env),
            "metered account without tier",
        );
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(true));

        let json = br#"{ "loggedIn": true, "authMethod": "apiKey" }"#;
        let account = found(parse_claude_auth(json, &env), "api-key account");
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(false));

        let json = br#"{ "loggedIn": true, "authMethod": "api_key" }"#;
        let account = found(
            parse_claude_auth(json, &env),
            "api-key account (2.1.286 spelling)",
        );
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(false));

        let json = br#"{ "loggedIn": true, "authMethod": "api_key_helper" }"#;
        let account = found(
            parse_claude_auth(json, &env),
            "helper-issued api-key account",
        );
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, Some(false));

        let json = br#"{
            "loggedIn": true,
            "authMethod": " ",
            "subscriptionType": " "
        }"#;
        let account = found(
            parse_claude_auth(json, &env),
            "login without method or tier",
        );
        assert_eq!(account.plan, None);
        assert_eq!(account.metered, None);

        let json = br#"{ "loggedIn": true, "subscriptionType": " max " }"#;
        let account = found(parse_claude_auth(json, &env), "tier without method");
        assert_eq!(account.plan.as_deref(), Some("max"));
        assert_eq!(account.metered, None);

        let json = br#"{ "loggedIn": false }"#;
        assert!(matches!(
            parse_claude_auth(json, &env),
            AccountProbe::LoggedOut
        ));

        assert!(matches!(
            parse_claude_auth(b"not json", &env),
            AccountProbe::Unavailable(AccountProbeError::UnparseableOutput)
        ));
    }

    #[test]
    fn a_failed_exit_is_logged_out_only_on_a_confident_logout() {
        let env = BTreeMap::new();
        let logged_out = br#"{ "loggedIn": false, "authMethod": "none" }"#;
        assert!(matches!(
            exit_outcome(Some(1), logged_out, &env),
            AccountProbe::LoggedOut
        ));
        assert!(matches!(
            exit_outcome(Some(0), logged_out, &env),
            AccountProbe::LoggedOut
        ));
        for stdout in [
            &b"not json"[..],
            b"",
            b"{}",
            br#"{ "error": "auth service unreachable" }"#,
            br#"{ "loggedIn": true, "authMethod": "claude.ai" }"#,
        ] {
            assert!(
                matches!(
                    exit_outcome(Some(1), stdout, &env),
                    AccountProbe::Unavailable(AccountProbeError::ExitNonZero(Some(1)))
                ),
                "{}",
                String::from_utf8_lossy(stdout)
            );
        }
        let json = br#"{ "loggedIn": true, "authMethod": "claude.ai" }"#;
        found(
            exit_outcome(Some(0), json, &env),
            "a zero exit parses as before",
        );
        assert!(
            matches!(exit_outcome(Some(0), b"{}", &env), AccountProbe::LoggedOut),
            "a zero exit parses as before"
        );
    }

    #[test]
    fn budget_window_owns_clamping_omission_and_source() {
        assert!(budget_window(None, None, FIVE_HOUR_MINS, WindowSource::BestEffort).is_none());
        assert!(
            model_sub_cap_window(
                "Fable",
                None,
                None,
                SEVEN_DAY_MINS,
                WindowSource::Authoritative
            )
            .is_none()
        );

        for utilization in [
            None,
            Some(-1.0),
            Some(0.0),
            Some(58.0),
            Some(99.5),
            Some(100.0),
            Some(101.0),
        ] {
            for source in [WindowSource::BestEffort, WindowSource::Authoritative] {
                let reset = Some("2026-07-06T12:00:00Z".parse().unwrap());
                let parent = budget_window(utilization, reset, SEVEN_DAY_MINS, source).unwrap();
                let sub_cap =
                    model_sub_cap_window("Fable", utilization, reset, SEVEN_DAY_MINS, source)
                        .unwrap();
                assert_eq!(sub_cap.used_percentage, parent.used_percentage);
                assert_eq!(sub_cap.resets_at, parent.resets_at);
                assert_eq!(sub_cap.source, parent.source);
                assert!(sub_cap.sub_cap_of(&parent));
            }
        }

        let reset = "2026-07-06T12:00:00Z".parse().unwrap();
        let window = budget_window(
            Some(99.5),
            Some(reset),
            SEVEN_DAY_MINS,
            WindowSource::Authoritative,
        )
        .unwrap();
        assert_eq!(window.used_percentage, Some(99));
        assert_eq!(window.resets_at, Some(reset));
        assert_eq!(window.duration_mins, Some(10_080));
        assert!(window.source.is_authoritative());
        assert_eq!(
            budget_window(Some(100.0), None, FIVE_HOUR_MINS, WindowSource::BestEffort)
                .unwrap()
                .used_percentage,
            Some(100)
        );
    }
}
