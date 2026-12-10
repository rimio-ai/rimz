//! Direct account quota probe via `grok usage --json`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use jiff::Timestamp;
use serde::Deserialize;

use crate::agents::context::{
    AgentRateLimits, RateLimitWindow, RateLimitWindowScope, WindowSource, clamp_pct,
};
use crate::agents::credits::{
    AccountUsageFault, AccountUsageReportable, map_account_usage_probe, oauth_usage_offline,
};
use crate::agents::{AccountUsageIdentity, AccountUsageProbe, AccountUsageSnapshot};

use super::account::SessionSelection;

const ARGS: [&str; 2] = ["usage", "--json"];
const DEADLINE: Duration = Duration::from_secs(10);
const QUOTA_SCOPE_ID: &str = "quota";
const QUOTA_SCOPE_LABEL: &str = "lim";
const TEAM_MANAGED_LINE: &str = "Usage limits are managed by your team.";
const NOT_SIGNED_IN_PREFIX: &str = "Error: Not signed in.";
const STRIPPED_AMBIENT_ENV: [&str; 7] = [
    "GROK_HOME",
    "GROK_AUTH_PATH",
    "XAI_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "GROK_DISABLE_API_KEY_AUTH",
    "GROK_AUTH_PROVIDER_COMMAND",
    "GROK_AUTH_PROVIDER_ARGS",
];

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("no Grok session login")]
    NoCredentials,
    #[error("could not read Grok auth store")]
    AuthStoreRead,
    #[error("grok binary not found")]
    BinaryMissing,
    #[error("could not start grok usage")]
    SpawnFailed,
    #[error("grok usage timed out")]
    TimedOut,
    #[error("grok usage exited with status {code:?}")]
    NonZeroExit { code: Option<i32> },
    #[error("grok usage output was not valid JSON")]
    InvalidOutput,
    #[error("grok usage reported non-ok status")]
    NonOkStatus,
}

impl AccountUsageReportable for Error {
    fn fault(&self) -> AccountUsageFault {
        match self {
            Self::NoCredentials => AccountUsageFault::NoCredentials,
            Self::AuthStoreRead
            | Self::BinaryMissing
            | Self::SpawnFailed
            | Self::TimedOut
            | Self::NonZeroExit { .. }
            | Self::InvalidOutput
            | Self::NonOkStatus => AccountUsageFault::Transient,
        }
    }
}

/// `period`, `payAsYouGo`, and `partialFailure` are left unmapped, so any
/// shape they take cannot reject an otherwise valid usage reading.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsagePayload {
    status: String,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    used_percent: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
    #[serde(default)]
    resets_at_ms: Option<i64>,
}

pub(super) fn probe(login_env: &BTreeMap<String, String>) -> AccountUsageProbe {
    if oauth_usage_offline() {
        return AccountUsageProbe::Failed(AccountUsageIdentity::default());
    }
    probe_with_deadline(login_env, DEADLINE, crate::agents::account::probe_now())
}

fn probe_with_deadline(
    login_env: &BTreeMap<String, String>,
    deadline: Duration,
    now: Timestamp,
) -> AccountUsageProbe {
    let identity = match super::account::select_session(login_env, now) {
        SessionSelection::Session(identity) => identity,
        SessionSelection::NoSession => {
            return map_account_usage_probe(
                Err(Error::NoCredentials),
                AccountUsageIdentity::default(),
                "grok",
            );
        }
        SessionSelection::Unreadable => {
            return map_account_usage_probe(
                Err(Error::AuthStoreRead),
                AccountUsageIdentity::default(),
                "grok",
            );
        }
    };
    let Some(binary) = super::paths::locate_binary(login_env) else {
        return map_account_usage_probe(Err(Error::BinaryMissing), identity, "grok");
    };
    let result = run_probe(binary, login_env, deadline);
    map_account_usage_probe(result, identity, "grok")
}

fn run_probe(
    binary: PathBuf,
    login_env: &BTreeMap<String, String>,
    deadline: Duration,
) -> Result<AccountUsageSnapshot, Error> {
    let observed_at = crate::agents::account::probe_now();
    let mut cmd = command(binary, login_env);
    let output =
        crate::proc::run_bounded_output(&mut cmd, deadline).map_err(|_| Error::SpawnFailed)?;
    if output.timed_out {
        return Err(Error::TimedOut);
    }
    classify_output(
        output.status.code(),
        &output.stdout,
        &output.stderr,
        observed_at,
    )
}

fn command(binary: PathBuf, login_env: &BTreeMap<String, String>) -> Command {
    let mut command = crate::child_process::command(binary);
    for key in STRIPPED_AMBIENT_ENV {
        command.env_remove(key);
    }
    command
        .args(ARGS)
        .envs(login_env)
        .env_remove(crate::mcp::launch_env::ENV_SERVE)
        .env_remove(crate::mcp::launch_env::ENV_CWD)
        .stdin(Stdio::null());
    command
}

fn classify_output(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    observed_at: Timestamp,
) -> Result<AccountUsageSnapshot, Error> {
    if exit_code != Some(0) {
        let stderr_text = String::from_utf8_lossy(stderr);
        if stderr_text.trim_start().starts_with(NOT_SIGNED_IN_PREFIX) {
            return Err(Error::NoCredentials);
        }
        return Err(Error::NonZeroExit { code: exit_code });
    }
    let text = std::str::from_utf8(stdout)
        .map_err(|_| Error::InvalidOutput)?
        .trim();
    if text == TEAM_MANAGED_LINE {
        return Ok(AccountUsageSnapshot::default());
    }
    let payload: UsagePayload = serde_json::from_str(text).map_err(|_| Error::InvalidOutput)?;
    if payload.status != "ok" {
        return Err(Error::NonOkStatus);
    }
    let plan = payload
        .plan
        .as_deref()
        .and_then(crate::agents::non_empty_trimmed);
    let resets_at = payload
        .resets_at
        .as_deref()
        .and_then(|raw| raw.trim().parse::<Timestamp>().ok())
        .or_else(|| {
            payload
                .resets_at_ms
                .and_then(|ms| Timestamp::from_millisecond(ms).ok())
        });
    let rate_limits = clamp_pct(payload.used_percent).map(|used_percentage| AgentRateLimits {
        windows: vec![RateLimitWindow {
            scope: Some(RateLimitWindowScope {
                id: QUOTA_SCOPE_ID.to_owned(),
                label: QUOTA_SCOPE_LABEL.to_owned(),
            }),
            used_percentage: Some(used_percentage),
            resets_at,
            duration_mins: None,
            observed_at: Some(observed_at),
            source: WindowSource::Authoritative,
            ..Default::default()
        }],
    });
    if plan.is_none() && rate_limits.is_none() {
        return Err(Error::InvalidOutput);
    }
    Ok(AccountUsageSnapshot {
        plan,
        rate_limits,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::account::AccountProbe;
    use crate::agents::context::{RateLimitWindowScope, WindowSource};
    use crate::agents::{AccountUsageIdentity, ProviderAccountScope};

    const LIVE_2_0_6_FREE: &str = r#"{
        "status": "ok",
        "plan": "Free",
        "period": null,
        "usedPercent": 2.5,
        "resetsAt": "2026-12-03T14:53:24Z",
        "payAsYouGo": { "mode": "disabled" },
        "partialFailure": null
    }"#;

    #[test]
    fn parses_live_free_payload_into_named_authoritative_window() {
        let observed_at: Timestamp = "2026-12-02T12:00:00Z".parse().unwrap();
        let snapshot = classify_output(Some(0), LIVE_2_0_6_FREE.as_bytes(), b"", observed_at)
            .expect("valid Free payload");
        assert_eq!(snapshot.plan.as_deref(), Some("Free"));
        let windows = snapshot.rate_limits.expect("quota window").windows;
        assert_eq!(windows.len(), 1);
        let window = &windows[0];
        assert_eq!(
            window.scope,
            Some(RateLimitWindowScope {
                id: QUOTA_SCOPE_ID.to_owned(),
                label: QUOTA_SCOPE_LABEL.to_owned(),
            })
        );
        assert_eq!(window.used_percentage, Some(3));
        assert_eq!(window.remaining_percentage(observed_at), Some(97));
        assert_eq!(
            window.resets_at,
            Some("2026-12-03T14:53:24Z".parse().unwrap())
        );
        assert_eq!(window.duration_mins, None);
        assert_eq!(window.observed_at, Some(observed_at));
        assert_eq!(window.source, WindowSource::Authoritative);
        assert!(!window.not_started(observed_at));
    }

    #[test]
    fn parses_plan_only_and_tolerates_unmapped_fields() {
        let observed_at: Timestamp = "2026-12-02T12:00:00Z".parse().unwrap();
        let plan_only = r#"{"status":"ok","plan":" Pro ","period":{"kind":"monthly","days":30},"payAsYouGo":{"mode":"enabled","limitUsd":50},"partialFailure":["billing"]}"#;
        let snapshot =
            classify_output(Some(0), plan_only.as_bytes(), b"", observed_at).expect("plan-only ok");
        assert_eq!(snapshot.plan.as_deref(), Some("Pro"));
        assert!(snapshot.rate_limits.is_none());
        assert!(snapshot.extra_credits.is_none());

        let with_non_null_extras = r#"{"status":"ok","plan":"SuperGrok","period":"weekly","usedPercent":40.2,"resetsAtMs":1796309604000,"payAsYouGo":true,"partialFailure":{"code":"x"}}"#;
        let snapshot = classify_output(Some(0), with_non_null_extras.as_bytes(), b"", observed_at)
            .expect("resetsAtMs fallback with non-null extras");
        assert_eq!(snapshot.plan.as_deref(), Some("SuperGrok"));
        let window = &snapshot.rate_limits.expect("window").windows[0];
        assert_eq!(window.used_percentage, Some(40));
        assert_eq!(
            window.resets_at,
            Some(Timestamp::from_millisecond(1_796_309_604_000).unwrap())
        );
    }

    #[test]
    fn clamps_out_of_range_percentages_and_handles_team_managed_text() {
        let observed_at: Timestamp = "2026-12-02T12:00:00Z".parse().unwrap();
        for (raw, expected) in [(-5.0_f64, 0_u8), (0.0, 0), (140.4, 100)] {
            let body = format!(r#"{{"status":"ok","plan":"Free","usedPercent":{raw}}}"#);
            let snapshot = classify_output(Some(0), body.as_bytes(), b"", observed_at).unwrap();
            assert_eq!(
                snapshot.rate_limits.unwrap().windows[0].used_percentage,
                Some(expected),
                "raw={raw}"
            );
        }

        let team = classify_output(
            Some(0),
            b"Usage limits are managed by your team.\n",
            b"",
            observed_at,
        )
        .expect("team-managed output settles cleanly");
        assert_eq!(team, AccountUsageSnapshot::default());
    }

    #[test]
    fn classifies_auth_rejection_schema_and_exit_errors_without_leaking_output() {
        let observed_at: Timestamp = "2026-12-02T12:00:00Z".parse().unwrap();
        let err = classify_output(
            Some(1),
            b"",
            b"Error: Not signed in.\nRun `grok login` or `grok login --device-code`.\n",
            observed_at,
        )
        .unwrap_err();
        assert!(matches!(err, Error::NoCredentials));
        assert_eq!(err.fault(), AccountUsageFault::NoCredentials);

        let err =
            classify_output(Some(0), b"{bad-json SECRET-STDOUT", b"", observed_at).unwrap_err();
        assert!(matches!(err, Error::InvalidOutput));
        assert!(!err.to_string().contains("SECRET-STDOUT"));

        let err = classify_output(
            Some(0),
            br#"{"status":"error","message":"SECRET-MSG"}"#,
            b"",
            observed_at,
        )
        .unwrap_err();
        assert!(matches!(err, Error::NonOkStatus));
        assert!(!err.to_string().contains("SECRET-MSG"));

        let err = classify_output(Some(0), br#"{"status":"ok"}"#, b"", observed_at).unwrap_err();
        assert!(matches!(err, Error::InvalidOutput));

        let err = classify_output(Some(1), b"", b"Error: SECRET-STDERR", observed_at).unwrap_err();
        assert!(matches!(err, Error::NonZeroExit { code: Some(1) }));
        assert!(!err.to_string().contains("SECRET-STDERR"));
    }

    #[cfg(unix)]
    fn write_mock_grok(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("grok");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn write_session_auth(home: &std::path::Path, user_id: &str, token: &str) {
        std::fs::create_dir_all(home).unwrap();
        std::fs::write(
            home.join("auth.json"),
            format!(
                r#"{{
                    "cursor::session": {{
                        "key": "{token}",
                        "refresh_token": "refresh-{token}",
                        "auth_mode": "oidc",
                        "create_time": "2026-07-01T00:00:00Z",
                        "expires_at": "2027-07-01T00:00:00Z",
                        "user_id": "{user_id}",
                        "email": "{user_id}@example.com"
                    }}
                }}"#
            ),
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_probe_runs_mock_binary_stamps_identity_and_strips_mcp_env() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let home = dir.path().join("grok-home");
        let record_file = dir.path().join("invoked.txt");
        write_session_auth(&home, "user-1", "SECRET-TOKEN-1");
        write_mock_grok(
            &bin_dir,
            &format!(
                "printf '%s|%s|%s|%s' \"$*\" \"$GROK_HOME\" \"${{{}:-}}\" \"${{{}:-}}\" > \"{}\"\nprintf '%s' '{}'",
                crate::mcp::launch_env::ENV_SERVE,
                crate::mcp::launch_env::ENV_CWD,
                record_file.display(),
                LIVE_2_0_6_FREE,
            ),
        );

        let env = BTreeMap::from([
            ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
            ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
            (crate::mcp::launch_env::ENV_SERVE.to_owned(), "1".to_owned()),
            (
                crate::mcp::launch_env::ENV_CWD.to_owned(),
                "/leaked".to_owned(),
            ),
        ]);
        let now: Timestamp = "2026-07-20T00:00:00Z".parse().unwrap();
        let AccountProbe::Found(account) = super::super::account::probe(&env) else {
            panic!("session account expected");
        };
        let AccountUsageProbe::Found { identity, snapshot } =
            probe_with_deadline(&env, Duration::from_secs(5), now)
        else {
            panic!("usage reading expected");
        };
        assert_eq!(identity.scope, ProviderAccountScope::KindWide);
        assert_eq!(identity.account_key, account.account_key);
        assert_eq!(
            identity.credentials_stamp,
            account.credentials_updated_at_ms
        );
        assert!(identity.account_key.is_some());
        let key_a = identity.account_key.clone().unwrap();
        assert!(!key_a.contains("SECRET-TOKEN-1"));
        assert_eq!(snapshot.plan.as_deref(), Some("Free"));
        assert_eq!(
            snapshot.rate_limits.unwrap().windows[0].used_percentage,
            Some(3)
        );

        let invoked = std::fs::read_to_string(&record_file).unwrap();
        assert_eq!(invoked, format!("usage --json|{}||", home.display()));

        // Token rotation on the same account preserves account_key; switching users changes it.
        write_session_auth(&home, "user-1", "SECRET-TOKEN-2");
        let AccountUsageProbe::Found {
            identity: rotated, ..
        } = probe_with_deadline(&env, Duration::from_secs(5), now)
        else {
            panic!("rotated reading expected");
        };
        assert_eq!(rotated.account_key.as_deref(), Some(key_a.as_str()));

        write_session_auth(&home, "user-2", "SECRET-TOKEN-2");
        let AccountUsageProbe::Found {
            identity: other_user,
            ..
        } = probe_with_deadline(&env, Duration::from_secs(5), now)
        else {
            panic!("other user reading expected");
        };
        assert_ne!(other_user.account_key.as_deref(), Some(key_a.as_str()));

        // Falls back to `$GROK_HOME/bin/grok` when `PATH` has no `grok`.
        write_mock_grok(
            &home.join("bin"),
            &format!("printf '%s' '{LIVE_2_0_6_FREE}'"),
        );
        let fallback_env = BTreeMap::from([
            ("PATH".to_owned(), String::new()),
            ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
        ]);
        assert!(matches!(
            probe_with_deadline(&fallback_env, Duration::from_secs(5), now),
            AccountUsageProbe::Found { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn deadline_kills_hanging_grok_and_returns_failed() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let home = dir.path().join("grok-home");
        write_session_auth(&home, "user-1", "token");
        write_mock_grok(&bin_dir, "exec /bin/sleep 30");
        let env = BTreeMap::from([
            ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
            ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
        ]);
        let now: Timestamp = "2026-07-20T00:00:00Z".parse().unwrap();
        let deadline = Duration::from_millis(150);
        let started = std::time::Instant::now();
        let outcome = probe_with_deadline(&env, deadline, now);
        let elapsed = started.elapsed();
        assert!(matches!(outcome, AccountUsageProbe::Failed(id) if id.account_key.is_some()));
        // An early exit would also read as `Failed`: only the lower bound proves the kill.
        assert!(
            (deadline..Duration::from_secs(3)).contains(&elapsed),
            "deadline probe took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn logged_out_api_key_only_missing_binary_and_unreadable_store_never_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let home = dir.path().join("grok-home");
        std::fs::create_dir_all(&home).unwrap();
        write_mock_grok(&bin_dir, "exit 0");
        let now: Timestamp = "2026-07-20T00:00:00Z".parse().unwrap();
        let base_env = || {
            BTreeMap::from([
                ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
                ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
            ])
        };

        // Logged out (no auth.json), even with GROK_AUTH_PROVIDER_COMMAND set.
        let mut env = base_env();
        env.insert("GROK_AUTH_PROVIDER_COMMAND".to_owned(), "true".to_owned());
        let before = crate::proc::testkit::spawn_count();
        assert!(matches!(
            probe_with_deadline(&env, Duration::from_secs(5), now),
            AccountUsageProbe::NoCredentials(_)
        ));
        assert_eq!(crate::proc::testkit::spawn_count(), before);

        // Env API key only.
        let mut env = base_env();
        env.insert("XAI_API_KEY".to_owned(), "xai-key".to_owned());
        let before = crate::proc::testkit::spawn_count();
        assert!(matches!(
            probe_with_deadline(&env, Duration::from_secs(5), now),
            AccountUsageProbe::NoCredentials(_)
        ));
        assert_eq!(crate::proc::testkit::spawn_count(), before);

        // Stored API key only.
        std::fs::write(
            home.join("auth.json"),
            r#"{"xai::api_key":{"auth_mode":"api_key","key":"stored-key"}}"#,
        )
        .unwrap();
        let before = crate::proc::testkit::spawn_count();
        assert!(matches!(
            probe_with_deadline(&base_env(), Duration::from_secs(5), now),
            AccountUsageProbe::NoCredentials(_)
        ));
        assert_eq!(crate::proc::testkit::spawn_count(), before);

        // Malformed auth.json -> Failed without spawning.
        std::fs::write(home.join("auth.json"), "{").unwrap();
        let before = crate::proc::testkit::spawn_count();
        assert!(matches!(
            probe_with_deadline(&base_env(), Duration::from_secs(5), now),
            AccountUsageProbe::Failed(_)
        ));
        assert_eq!(crate::proc::testkit::spawn_count(), before);

        // Unreadable auth.json (directory -> EISDIR, root-safe) -> Failed without spawning.
        std::fs::remove_file(home.join("auth.json")).unwrap();
        std::fs::create_dir(home.join("auth.json")).unwrap();
        let before = crate::proc::testkit::spawn_count();
        assert!(matches!(
            probe_with_deadline(&base_env(), Duration::from_secs(5), now),
            AccountUsageProbe::Failed(_)
        ));
        assert_eq!(crate::proc::testkit::spawn_count(), before);

        // Valid session login with missing binary -> Failed without spawning.
        std::fs::remove_dir(home.join("auth.json")).unwrap();
        write_session_auth(&home, "user-1", "token");
        let missing_bin_env = BTreeMap::from([
            ("PATH".to_owned(), String::new()),
            ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
        ]);
        let before = crate::proc::testkit::spawn_count();
        assert!(matches!(
            probe_with_deadline(&missing_bin_env, Duration::from_secs(5), now),
            AccountUsageProbe::Failed(id) if id.account_key.is_some()
        ));
        assert_eq!(crate::proc::testkit::spawn_count(), before);
    }

    #[cfg(unix)]
    #[test]
    fn offline_usage_probe_answers_without_starting_grok() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let home = dir.path().join("grok-home");
        write_session_auth(&home, "user-1", "token");
        write_mock_grok(&bin_dir, &format!("printf '%s' '{LIVE_2_0_6_FREE}'"));

        if !crate::agents::credits::oauth_usage_offline() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "agents::adapters::grok::usage::tests::offline_usage_probe_answers_without_starting_grok",
                    "--nocapture",
                ])
                .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
                .env("PATH", &bin_dir)
                .env("GROK_HOME", &home)
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let env = BTreeMap::from([
            ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
            ("GROK_HOME".to_owned(), home.to_string_lossy().into_owned()),
        ]);
        let before = crate::proc::testkit::spawn_count();
        assert_eq!(
            probe(&env),
            AccountUsageProbe::Failed(AccountUsageIdentity::default())
        );
        assert_eq!(
            crate::proc::testkit::spawn_count(),
            before,
            "offline gate must not start grok"
        );
    }

    #[cfg(unix)]
    #[test]
    fn named_grok_usage_probe_drops_ambient_grok_auth_path_while_default_keeps_it() {
        use crate::agents::LoginCatalog;
        use crate::config::AccountsConfig;
        use crate::ids::AgentKind;

        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let user_home = dir.path().join("user");
        let named_home = dir.path().join("grok-work");
        let exported_auth = dir.path().join("exported-auth.json");
        std::fs::create_dir_all(user_home.join(".grok")).unwrap();
        std::fs::create_dir_all(&named_home).unwrap();
        write_session_auth(&named_home, "work-user", "work-tok");
        std::fs::write(
            &exported_auth,
            r#"{"https://auth.x.ai::ambient":{"key":"ambient-tok","refresh_token":"ambient-ref","auth_mode":"oidc","create_time":"2026-07-01T00:00:00Z","expires_at":"2099-07-01T00:00:00Z","user_id":"ambient-user"}}"#,
        )
        .unwrap();

        let expected_named = named_home.display().to_string();
        let expected_exported = exported_auth.display().to_string();
        write_mock_grok(
            &bin_dir,
            &format!(
                r#"if [ -n "${{GROK_AUTH_PATH:-}}" ]; then
  if [ "$GROK_AUTH_PATH" != "{expected_exported}" ]; then exit 2; fi
  printf '%s' '{{"status":"ok","plan":"Pro","usedPercent":40,"resetsAt":"2026-12-03T14:53:24Z"}}'
else
  if [ "${{GROK_HOME:-}}" != "{expected_named}" ]; then exit 3; fi
  printf '%s' '{LIVE_2_0_6_FREE}'
fi"#
            ),
        );

        let accounts: AccountsConfig =
            toml::from_str(&format!("[grok.work]\nhome = {named_home:?}\n")).unwrap();
        let catalog = LoginCatalog::from_config(&accounts).unwrap();
        let kind = AgentKind::new_unchecked("grok");
        let named_login = catalog.select(&kind, &"work".parse().unwrap()).unwrap();
        let default_login = catalog.select(&kind, &"default".parse().unwrap()).unwrap();

        let ambient = BTreeMap::from([
            ("PATH".to_owned(), bin_dir.to_string_lossy().into_owned()),
            ("HOME".to_owned(), user_home.to_string_lossy().into_owned()),
            ("GROK_AUTH_PATH".to_owned(), expected_exported),
        ]);
        let now: Timestamp = "2026-07-20T00:00:00Z".parse().unwrap();

        let AccountUsageProbe::Found {
            snapshot: named_snapshot,
            identity: named_id,
        } = probe_with_deadline(&named_login.env(&ambient), Duration::from_secs(5), now)
        else {
            panic!("named grok usage probe expected Found");
        };
        assert_eq!(named_snapshot.plan.as_deref(), Some("Free"));
        let AccountUsageProbe::Found {
            snapshot: default_snapshot,
            identity: default_id,
        } = probe_with_deadline(&default_login.env(&ambient), Duration::from_secs(5), now)
        else {
            panic!("default grok usage probe expected Found");
        };
        assert_eq!(default_snapshot.plan.as_deref(), Some("Pro"));
        assert_ne!(named_id.account_key, default_id.account_key);
    }
}
