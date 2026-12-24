use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rimz::agents::RateLimitsCache;
use serde_json::Value;

use crate::common::{CommandTimeoutExt, Env, path_with_front};

fn refresh_usage_argv(env: &Env, kind: &str, claim_id: &str) -> Vec<String> {
    let request = rimz::sidebar::refresh::usage::AccountUsageRefreshRequest {
        sub_provider: None,
        workspace_id: env.workspace_id.clone(),
        login: rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked(kind)),
        claim_id: claim_id.parse().expect("valid usage claim id"),
    };
    rimz::child_process::agent_helper_argv("refresh-usage", &request)
}

#[test]
fn opencode_go_refresh_publishes_zen_windows_and_keeps_console_tier_on_failure() {
    let env = Env::new();
    let data = env.home_root.join("opencode-data");
    std::fs::create_dir_all(&data).unwrap();
    let db = rimz::testkit::opencode::OpenCodeDb::new(&data.join("opencode.db"), false, true);
    db.session("go-session", &env.project_root);
    db.message(
        "go-message",
        "go-session",
        "assistant",
        1,
        r#"{"model":{"providerID":"opencode-go","id":"test-model"}}"#,
    );
    let credential = r#"{
        "type":"oauth", "access":"private-go-token", "expires":4102444800000,
        "metadata":{"orgID":"private-go-org"}
    }"#;
    db.credential("console", "opencode", Some(true), (1, 2), credential);
    let scope = serde_json::json!({"kind":"sub_provider","provider":"opencode","variant":"oauth"});
    let usage_body = |rolling, weekly, monthly| {
        let body = serde_json::json!({
            "usage": {
                "rolling": {
                    "status":"ok", "percent":rolling, "resetsAt":"2100-01-01T00:00:00Z"
                },
                "weekly": {
                    "status":"ok", "percent":weekly, "resetsAt":"2100-01-01T00:00:00Z"
                },
                "monthly": {
                    "status":"rate-limited", "percent":monthly, "resetsAt":"2100-01-01T00:00:00Z"
                }
            }
        });
        body.to_string()
    };
    let (origin, server) = serve_http_routes(
        vec![
            ("GET /zen/go/v1/usage", 200, usage_body(42.9, 10, 37)),
            ("GET /zen/go/v1/usage", 200, usage_body(50.9, 20, 0)),
            (
                "GET /console/api/go/status",
                200,
                r#"{"product":"go-plus","private-tier-key":"private-tier-value"}"#.to_owned(),
            ),
            (
                "GET /console/api/go/status",
                500,
                "private-tier-value".to_owned(),
            ),
        ],
        4,
    );
    let credits_path = env.runtime_paths().shared_credits_path();
    let first_claim = env.seed_usage_claim("opencode");
    for (claim_id, rolling, weekly) in [
        (first_claim, 42, 10),
        (uuid::Uuid::now_v7().to_string(), 50, 20),
    ] {
        let mut credits = read_json(credits_path.clone());
        credits["logins"]["opencode@default"]["direct_query_claim"] = serde_json::json!({
            "nonce": claim_id, "claimed_at_ms": 1, "requested_scope": scope
        });
        std::fs::write(&credits_path, serde_json::to_vec(&credits).unwrap()).unwrap();
        let output = env
            .rimz()
            .args(refresh_usage_argv(&env, "opencode", &claim_id))
            .env("RIMZ_OPENCODE_DATA_DIR", &data)
            .env(
                "RIMZ_OPENCODE_GO_USAGE_URL",
                format!("{origin}/zen/go/v1/usage"),
            )
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let credits = read_json(credits_path.clone());
        let entry = &credits["scoped"]["opencode@default/opencode/oauth"];
        assert_eq!(
            entry["ok"], true,
            "Zen usage must publish a successful reading"
        );
        assert_eq!(entry["plan"], "go-plus");
        assert_eq!(entry["scope"], scope);
        let limits = read_json(RateLimitsCache::shared_path(&env.runtime_paths()));
        let limit_entry = &limits["entries"]["opencode@default/opencode/oauth"];
        assert_eq!(limit_entry["scope"], scope);
        assert_eq!(limit_entry["account_key"], entry["account_key"]);
        let windows = limit_entry["limits"]["windows"].as_array().unwrap();
        assert_eq!(
            windows
                .iter()
                .map(|window| (
                    window["duration_mins"].as_u64(),
                    window["used_percentage"].as_u64(),
                    window.get("amount"),
                    window.get("fixed_period").and_then(Value::as_bool),
                ))
                .collect::<Vec<_>>(),
            [
                (Some(300), Some(rolling), None, None),
                (Some(10_080), Some(weekly), None, Some(true)),
                (Some(43_200), Some(100), None, Some(true)),
            ]
        );
        for secret in ["private-go-token", "private-go-org", "private-tier"] {
            assert!(!String::from_utf8_lossy(&output.stderr).contains(secret));
            assert!(!credits.to_string().contains(secret));
            assert!(!limits.to_string().contains(secret));
        }
    }
    let requests = server.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|request| {
                let request = request.to_ascii_lowercase();
                (
                    request.lines().next().unwrap().to_owned(),
                    request.contains("authorization: bearer private-go-token\r\n"),
                    request.contains("x-opencode-org-id: private-go-org\r\n"),
                    request.contains("x-org-id: private-go-org\r\n"),
                )
            })
            .collect::<Vec<_>>(),
        [
            (
                "get /zen/go/v1/usage http/1.1".to_owned(),
                true,
                true,
                false
            ),
            (
                "get /console/api/go/status http/1.1".to_owned(),
                true,
                false,
                true
            ),
            (
                "get /zen/go/v1/usage http/1.1".to_owned(),
                true,
                true,
                false
            ),
            (
                "get /console/api/go/status http/1.1".to_owned(),
                true,
                false,
                true
            ),
        ]
    );
}

#[test]
fn claude_organization_rejection_records_lapsed_entitlement_without_body_text() {
    let env = Env::new();
    let claim_id = env.seed_usage_claim("claude");
    let home = env.home_root.join(".claude");
    std::fs::create_dir_all(&home).unwrap();
    write_claude_credentials(&home, "work");
    let (origin, server) = serve_http_routes(vec![("GET /api/oauth/usage", 403,
        r#"{"type":"error","error":{"type":"permission_error","message":"sentinel-private-body","details":{"error_visibility":"user_facing","error_code":"oauth_not_allowed_for_organization"}}}"#.to_owned())], 1);
    let output = env
        .rimz()
        .args(refresh_usage_argv(&env, "claude", &claim_id))
        .env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            format!("{origin}/api/oauth/usage"),
        )
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("sentinel-private-body"));
    assert_eq!(server.join().unwrap().len(), 1);
    let cache = read_json(env.runtime_paths().shared_credits_path());
    let entry = &cache["logins"]["claude@default"];
    assert!(
        entry["entitlement"]["lapsed"]["since_ms"]
            .as_u64()
            .is_some_and(|since| since > 0),
        "{entry}"
    );
    assert_eq!(entry["auth_settled"], true);
}

#[test]
fn claude_old_workspace_session_cannot_repaint_switched_account_limits() {
    let env = Env::new();
    let old_project = env.home_root.join("old-project");
    std::fs::create_dir_all(&old_project).expect("mkdir old project");
    let old_workspace_id = rimz::WorkspaceId::from_project_root(&old_project);
    let claude_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&claude_home).expect("mkdir claude home");
    write_claude_credentials(&claude_home, "old");

    let old_start = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": "old-account-session",
        "source": "startup"
    })
    .to_string();
    let mut old_hook = env.hook_command("claude");
    old_hook.current_dir(&old_project);
    let output = env
        .spawn_payload(old_hook, &old_start)
        .wait_with_output()
        .expect("wait old-account SessionStart");
    env.drain_hooks_for(&old_project);
    assert!(
        output.status.success(),
        "old-account hook stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut old_statusline = env.statusline_feed_command("claude");
    old_statusline.current_dir(&old_project);
    let output = env
        .spawn_payload(
            old_statusline,
            &claude_statusline("old-account-session", 88, 19),
        )
        .wait_with_output()
        .expect("wait old-account statusline");
    assert!(
        output.status.success(),
        "old-account statusline stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    write_claude_credentials(&claude_home, "new");
    let new_start = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": "new-account-session",
        "source": "startup"
    })
    .to_string();
    let output = env.run_hook("claude", &new_start);
    assert!(
        output.status.success(),
        "new-account hook stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = env.run_statusline_feed("claude", &claude_statusline("new-account-session", 0, 0));
    assert!(
        output.status.success(),
        "new-account statusline stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let (origin, server) = serve_after_failures(
        0,
        r#"{
            "five_hour": { "utilization": 0, "resets_at": "2100-01-01T00:00:00Z" },
            "seven_day": { "utilization": 0, "resets_at": "2100-01-01T00:00:00Z" }
        }"#,
    );
    let bin_dir = env.home_root.join("bin");
    write_fake_claude(&bin_dir);
    let panes = env.write_pane_fixture(&[]);
    run_sidebar_snapshot(
        &env,
        &env.project_root,
        env.workspace_id.as_str(),
        &bin_dir,
        &panes,
        Some(&origin),
    );

    let runtime = env.runtime_paths();
    let deadline = Instant::now() + Duration::from_secs(10);
    let switched_key = loop {
        let limits = std::fs::read(RateLimitsCache::shared_path(&runtime))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let entry = limits
            .as_ref()
            .map(|limits| &limits["entries"]["claude@default"]);
        let settled = entry.is_some_and(|entry| {
            entry["account_key"].as_str().is_some()
                && entry["bound_limits"]["windows"]
                    .as_array()
                    .is_some_and(|windows| {
                        windows.len() == 2
                            && windows.iter().all(|window| window["used_percentage"] == 0)
                    })
        });
        if settled {
            break entry
                .and_then(|entry| entry["account_key"].as_str())
                .expect("settled account key")
                .to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "switched account usage did not settle: limits={limits:?}"
        );
        thread::sleep(Duration::from_millis(20));
    };

    run_sidebar_snapshot(
        &env,
        &old_project,
        old_workspace_id.as_str(),
        &bin_dir,
        &panes,
        None,
    );
    let limits = read_json(RateLimitsCache::shared_path(&runtime));
    let entry = &limits["entries"]["claude@default"];
    assert_eq!(entry["account_key"], switched_key);
    assert!(
        entry["limits"]["windows"]
            .as_array()
            .is_some_and(|windows| windows.len() == 2
                && windows.iter().all(|window| window["used_percentage"] == 0)),
        "old workspace repainted switched-account limits: {entry}"
    );

    let output = env
        .rimz()
        .args(["accounts", "show", "claude", "--json"])
        .bounded_output()
        .expect("rimz accounts show claude");
    assert!(
        output.status.success(),
        "accounts stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("accounts json");
    assert!(
        report[0]["windows"].as_array().is_some_and(|windows| {
            windows.len() == 2 && windows.iter().all(|window| window["used_percentage"] == 0)
        }),
        "accounts reported old-account limits: {report}"
    );
    assert_eq!(server.join().expect("server request").len(), 1);
}

#[test]
fn one_cold_snapshot_discovers_claude_and_publishes_first_usage_windows() {
    let env = Env::new();
    let (origin, server) = serve_after_failures(
        0,
        r#"{
            "five_hour": {
                "utilization": 12.5,
                "resets_at": "2100-01-01T00:00:00Z"
            },
            "seven_day": {
                "utilization": 7,
                "resets_at": "2100-01-01T00:00:00Z"
            }
        }"#,
    );
    let claude_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&claude_home).expect("mkdir claude home");
    std::fs::write(
        claude_home.join(".credentials.json"),
        r#"{
            "claudeAiOauth": {
                "accessToken": "claude-token",
                "expiresAt": 4102444800000,
                "scopes": ["user:profile"]
            }
        }"#,
    )
    .expect("write claude credentials");
    let bin_dir = env.home_root.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir fake bin");
    let claude = bin_dir.join("claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\n\
         if [ \"${1:-}\" = \"auth\" ] && [ \"${2:-}\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"subscriptionType\":\"max\"}'\n\
           exit 0\n\
         fi\n\
         if [ \"${1:-}\" = \"--version\" ]; then\n\
           printf '%s\\n' '2.1.173 (Claude Code)'\n\
           exit 0\n\
         fi\n\
         exit 1\n",
    )
    .expect("write fake claude");
    let mut permissions = std::fs::metadata(&claude).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&claude, permissions).expect("chmod fake claude");
    let panes = env.write_pane_fixture(&[]);

    let output = env
        .rimz()
        .args([
            "sidebar",
            "snapshot",
            "--workspace-id",
            env.workspace_id.as_str(),
            "--mux",
            "tmux",
            "--session-name",
            "rimz-test",
            "--json",
        ])
        .env("RIMZ_TEST_PANE_LIST", panes)
        .env("PATH", path_with_front(&bin_dir))
        .env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            format!("{origin}/api/oauth/usage"),
        )
        .bounded_output()
        .expect("one cold sidebar snapshot");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let runtime = env.runtime_paths();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let credits = std::fs::read(runtime.shared_credits_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let limits = std::fs::read(RateLimitsCache::shared_path(&runtime))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let settled = credits.as_ref().is_some_and(|credits| {
            credits["logins"]["claude@default"]["oauth_read_at_ms"]
                .as_u64()
                .is_some_and(|stamp| stamp > 0)
                && credits["logins"]["claude@default"]["direct_query_claim"].is_null()
        });
        let window_count = limits
            .as_ref()
            .and_then(|limits| limits["entries"]["claude@default"]["limits"]["windows"].as_array())
            .map_or(0, Vec::len);
        if settled && window_count == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "first snapshot did not settle Claude usage: credits={credits:?}, limits={limits:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let requests = server.join().expect("server request");
    assert_eq!(requests.len(), 1);
}

#[test]
fn lagging_published_hint_does_not_repeat_the_usage_request_on_the_next_snapshot() {
    let env = Env::new();
    let claude_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&claude_home).unwrap();
    write_claude_credentials(&claude_home, "lagging-hint");
    let bin_dir = env.home_root.join("bin");
    write_fake_claude(&bin_dir);
    let panes = env.write_pane_fixture(&[]);
    let accounts = rimz::agents::account::AccountsCache {
        logins: std::collections::BTreeMap::from([(
            "claude@default".parse().unwrap(),
            rimz::agents::account::ProviderRecord {
                consecutive_failures: 0,
                version_probed_at_ms: None,
                inputs_stamp: None,
                probed_at_ms: rimz::utils::time::unix_now_ms(),
                ok: true,
                account: Some(rimz::agents::AgentAccount {
                    metered: Some(true),
                    credentials_updated_at_ms: Some(7),
                    ..Default::default()
                }),
                login: Some(rimz::agents::account::RecordedLogin::LoggedIn),
                profile: None,
                probe_error: None,
                login_at_ms: None,
                stamps: Default::default(),
                live_credentials: Default::default(),
            },
        )]),
    };
    env.publish_accounts(&accounts);
    let (origin, server) = serve_after_failures(
        0,
        r#"{"five_hour":{"utilization":12.5,"resets_at":"2100-01-01T00:00:00Z"}}"#,
    );
    run_sidebar_snapshot(
        &env,
        &env.project_root,
        env.workspace_id.as_str(),
        &bin_dir,
        &panes,
        Some(&origin),
    );

    let runtime = env.runtime_paths();
    let deadline = Instant::now() + Duration::from_secs(10);
    let first_read_at = loop {
        let credits = std::fs::read(runtime.shared_credits_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(entry) = credits
            .as_ref()
            .map(|cache| &cache["logins"]["claude@default"])
            && let Some(at) = entry["oauth_read_at_ms"].as_u64().filter(|at| *at > 0)
            && entry["direct_query_claim"].is_null()
        {
            assert_ne!(entry["credentials_stamp"], 7);
            break at;
        }
        assert!(
            Instant::now() < deadline,
            "first usage read did not settle: {credits:?}"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(server.join().expect("server request").len(), 1);
    run_sidebar_snapshot(
        &env,
        &env.project_root,
        env.workspace_id.as_str(),
        &bin_dir,
        &panes,
        Some(&origin),
    );
    let published = read_json(runtime.shared_accounts_path());
    assert_eq!(
        published["logins"]["claude@default"]["account"]["credentials_updated_at_ms"], 7,
        "the published account hint must still lag",
    );
    let credits = read_json(runtime.shared_credits_path());
    let entry = &credits["logins"]["claude@default"];
    assert!(
        entry["direct_query_claim"].is_null(),
        "snapshot 2 reclaimed unchanged hint: {entry}"
    );
    assert_eq!(
        entry["oauth_read_at_ms"], first_read_at,
        "snapshot 2 repeated the read: {entry}"
    );
}

#[test]
fn claude_refresh_usage_populates_windows_and_extra_credits_from_oauth_endpoint() {
    let env = Env::new();
    let claim_id = env.seed_usage_claim("claude");
    let (origin, server) = serve_after_failures(
        0,
        r#"{
            "cedar_ember": {"eligible": true, "grants": [{"resets_left": 1, "ends_at": "2026-10-22T16:00:00Z"}]},
            "five_hour": {
                "utilization": 12.5,
                "resets_at": "2100-01-01T00:00:00Z"
            },
            "seven_day": {
                "utilization": 7,
                "resets_at": "2100-01-01T00:00:00Z"
            },
            "extra_usage": {
                "is_enabled": true,
                "used_credits": 725,
                "monthly_limit": 5000
            }
        }"#,
    );
    let claude_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&claude_home).expect("mkdir claude home");
    std::fs::write(
        claude_home.join(".credentials.json"),
        r#"{
            "claudeAiOauth": {
                "accessToken": "claude-token",
                "expiresAt": 4102444800000,
                "scopes": ["user:profile"]
            }
        }"#,
    )
    .expect("write claude credentials");

    let output = env
        .rimz()
        .args(refresh_usage_argv(&env, "claude", &claim_id))
        .env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            format!("{origin}/api/oauth/usage"),
        )
        .bounded_output()
        .expect("rimz agents refresh-usage claude");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().expect("server request");
    let request = &requests[0];
    assert!(request.starts_with("GET /api/oauth/usage?cedar_ember=1 "));
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer claude-token")
    );
    // The version resolves from the local binary or the adapter's fallback.
    assert!(
        request
            .to_ascii_lowercase()
            .lines()
            .any(|line| line.starts_with("user-agent: claude-cli/")
                && line.ends_with(" (external, cli)"))
    );

    let runtime = env.runtime_paths();
    let credits = read_json(runtime.shared_credits_path());
    assert_eq!(
        credits["logins"]["claude@default"]["reset_credits"]["count"],
        1
    );
    assert_eq!(
        credits["logins"]["claude@default"]["extra_credits"]["known"]["used_usd"],
        7.25
    );
    assert_eq!(
        credits["logins"]["claude@default"]["extra_credits"]["known"]["limit_usd"],
        50.0
    );
    assert_eq!(
        credits["logins"]["claude@default"]["account_key"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    assert_ne!(
        credits["logins"]["claude@default"]["account_key"],
        "claude-token"
    );
    let limits = read_json(RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        limits["entries"]["claude@default"]["limits"]["windows"][0]["used_percentage"],
        13
    );
    assert_eq!(
        limits["entries"]["claude@default"]["limits"]["windows"][1]["duration_mins"],
        10080
    );

    let mut session_limits = limits;
    for window in session_limits["entries"]["claude@default"]["limits"]["windows"]
        .as_array_mut()
        .expect("cached windows")
    {
        window["used_percentage"] = serde_json::json!(19);
        window["resets_at"] = serde_json::json!("2100-01-01T00:00:00Z");
        window["observed_at"] =
            serde_json::json!(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60));
        window["source"] = serde_json::json!("best_effort");
    }
    std::fs::write(
        RateLimitsCache::shared_path(&runtime),
        serde_json::to_vec(&session_limits).expect("serialize session limits"),
    )
    .expect("publish conflicting session limits");
    let claim_id = env.seed_usage_claim("claude");
    let (origin, server) = serve_after_failures(
        0,
        r#"{
            "five_hour": { "utilization": 13, "resets_at": "2100-01-01T00:00:00Z" },
            "seven_day": { "utilization": 4, "resets_at": "2100-01-01T00:00:00Z" }
        }"#,
    );
    let output = env
        .rimz()
        .args(refresh_usage_argv(&env, "claude", &claim_id))
        .env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            format!("{origin}/api/oauth/usage"),
        )
        .bounded_output()
        .expect("refresh conflicting usage");
    assert!(
        output.status.success(),
        "refresh stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.join().expect("correction request").len(), 1);

    let bin_dir = env.home_root.join("bin");
    write_fake_claude(&bin_dir);
    let output = env
        .rimz()
        .args(["accounts", "show", "claude", "--json"])
        .env("PATH", path_with_front(&bin_dir))
        .bounded_output()
        .expect("read corrected provider usage");
    assert!(
        output.status.success(),
        "accounts stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("accounts json");
    let weekly = report[0]["windows"]
        .as_array()
        .expect("provider windows")
        .iter()
        .find(|window| window["duration_mins"] == 10_080)
        .expect("weekly window");
    assert_eq!(
        weekly["used_percentage"], 4,
        "accounts retained session usage: {report}"
    );
}

#[test]
fn claude_refresh_usage_refuses_an_untrusted_override_without_publishing_usage() {
    let env = Env::new();
    let claim_id = env.seed_usage_claim("claude");
    let claude_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&claude_home).expect("mkdir claude home");
    std::fs::write(
        claude_home.join(".credentials.json"),
        r#"{
            "claudeAiOauth": {
                "accessToken": "claude-token",
                "expiresAt": 4102444800000,
                "scopes": ["user:profile"]
            }
        }"#,
    )
    .expect("write claude credentials");

    let output = env
        .rimz()
        .args(refresh_usage_argv(&env, "claude", &claim_id))
        .env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            "https://rimz-advisory.invalid/api/oauth/usage",
        )
        .bounded_output()
        .expect("rimz agents refresh-usage claude");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let runtime = env.runtime_paths();
    let credits = read_json(runtime.shared_credits_path());
    assert!(credits["logins"]["claude@default"]["oauth_read_at_ms"].as_u64() > Some(1));
    assert_eq!(credits["logins"]["claude@default"]["auth_settled"], true);
    assert!(credits["logins"]["claude@default"]["direct_query_claim"].is_null());
    assert!(
        std::fs::read(RateLimitsCache::shared_path(&runtime)).is_err(),
        "an untrusted endpoint must not publish usage windows"
    );
}

#[test]
fn claude_refresh_usage_retries_transient_http_failures() {
    let env = Env::new();
    let claim_id = env.seed_usage_claim("claude");
    let (response_clock, response_times) = mpsc::channel();
    let route = "GET /api/oauth/usage";
    let (origin, server) = serve_http_routes_with(
        vec![
            (route, 500, String::new()),
            (route, 500, String::new()),
            (
                route,
                200,
                r#"{"five_hour":{"utilization":12.5,"resets_at":"2100-01-01T00:00:00Z"}}"#
                    .to_owned(),
            ),
        ],
        3,
        move || response_clock.send(Timestamp::now()).unwrap(),
    );
    let claude_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&claude_home).expect("mkdir claude home");
    std::fs::write(
        claude_home.join(".credentials.json"),
        r#"{
            "claudeAiOauth": {
                "accessToken": "claude-token",
                "expiresAt": 4102444800000,
                "scopes": ["user:profile"]
            }
        }"#,
    )
    .expect("write claude credentials");

    let output = env
        .rimz()
        .args(refresh_usage_argv(&env, "claude", &claim_id))
        .env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            format!("{origin}/api/oauth/usage"),
        )
        .bounded_output()
        .expect("rimz agents refresh-usage claude");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().expect("server requests");
    let first_attempt = response_times.recv().unwrap();
    assert_usage_stamped_between(&env, "claude@default", Timestamp::MIN, first_attempt);
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|request| request.starts_with("GET /api/oauth/usage?cedar_ember=1 "))
    );

    let limits = read_json(RateLimitsCache::shared_path(&env.runtime_paths()));
    assert!(
        limits["entries"]["claude@default"]["limits"]["windows"]
            .as_array()
            .is_some_and(|windows| !windows.is_empty())
    );
}

#[test]
fn agents_refresh_usage_codex_falls_back_to_oauth_usage_when_app_server_is_unreachable() {
    let env = Env::new();
    let claim_id = env.seed_usage_claim("codex");
    let (origin, server) = serve_after_failures(
        0,
        r#"{
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 42,
                    "reset_at": 1780092691,
                    "limit_window_seconds": 18000
                },
                "secondary_window": {
                    "used_percent": 7,
                    "reset_at": 1780186207,
                    "limit_window_seconds": 604800
                }
            },
            "credits": { "balance": 18.5 }
        }"#,
    );
    let codex_home = env.home_root.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("mkdir codex home");
    std::fs::write(
        codex_home.join("auth.json"),
        r#"{
            "OPENAI_API_KEY": null,
            "tokens": {
                "access_token": "codex-token",
                "account_id": "acc_123"
            }
        }"#,
    )
    .expect("write codex auth");
    std::fs::write(
        codex_home.join("config.toml"),
        format!("chatgpt_base_url = \"{origin}/backend-api\"\n"),
    )
    .expect("write codex config");

    let output = env
        .rimz()
        .args(refresh_usage_argv(&env, "codex", &claim_id))
        .env("RIMZ_CODEX_BIN", env.home_root.join("missing-codex"))
        .env("RIMZ_CODEX_APP_SERVER_SOCK", "")
        .bounded_output()
        .expect("rimz agents refresh-usage codex");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().expect("server request");
    let request = &requests[0];
    assert!(request.starts_with("GET /backend-api/wham/usage "));
    let request_lower = request.to_ascii_lowercase();
    assert!(request_lower.contains("authorization: bearer codex-token"));
    assert!(request_lower.contains("chatgpt-account-id: acc_123"));

    let runtime = env.runtime_paths();
    let credits = read_json(runtime.shared_credits_path());
    assert_eq!(
        credits["logins"]["codex@default"]["extra_credits"]["known"]["remaining_usd"],
        0.74
    );
    assert_eq!(credits["logins"]["codex@default"]["account_key"], "acc_123");
    let limits = read_json(RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        limits["entries"]["codex@default"]["limits"]["windows"][0]["used_percentage"],
        42
    );
    assert_eq!(
        limits["entries"]["codex@default"]["limits"]["windows"][0]["duration_mins"],
        300
    );
    assert_eq!(
        limits["entries"]["codex@default"]["limits"]["windows"][1]["duration_mins"],
        10080
    );
}

#[test]
fn auto_redeem_rescues_an_idle_codex_account_and_records_its_login() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    let reset_at = |secs| (now + jiff::SignedDuration::from_secs(secs)).as_second();
    let usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {
                "used_percent": 42,
                "reset_at": reset_at(3600),
                "limit_window_seconds": 18000
            },
            "secondary_window": {
                "used_percent": 7,
                "reset_at": reset_at(3 * 86400),
                "limit_window_seconds": 604800
            }
        }
    });
    let after_usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {
                "used_percent": 0,
                "reset_at": reset_at(18000),
                "limit_window_seconds": 18000
            },
            "secondary_window": {
                "used_percent": 0,
                "reset_at": reset_at(7 * 86400),
                "limit_window_seconds": 604800
            }
        }
    });
    let reset_credits = serde_json::json!({
        "available_count": 1,
        "credits": [{
            "id": "credit-1",
            "status": "available",
            "expires_at": now + jiff::SignedDuration::from_secs(10 * 60)
        }]
    });
    let (origin, server) = serve_routes(
        vec![
            ("GET /backend-api/wham/usage ", usage.to_string()),
            ("GET /backend-api/wham/usage ", after_usage.to_string()),
            (
                "GET /backend-api/wham/rate-limit-reset-credits ",
                reset_credits.to_string(),
            ),
            (
                "POST /backend-api/wham/rate-limit-reset-credits/consume ",
                r#"{"code":"reset","windows_reset":2}"#.to_owned(),
            ),
        ],
        5,
    );
    let spare_home = env.home_root.join("spare");
    std::fs::create_dir_all(&spare_home).expect("mkdir spare codex home");
    std::fs::write(
        spare_home.join("auth.json"),
        r#"{"tokens": {"access_token": "spare-token", "account_id": "acc_spare"}}"#,
    )
    .expect("write codex auth");
    std::fs::write(
        spare_home.join("config.toml"),
        format!("chatgpt_base_url = \"{origin}/backend-api\"\n"),
    )
    .expect("write codex config");
    std::fs::create_dir_all(env.rimz_home()).expect("mkdir rimz home");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.codex.spare]\nhome = {:?}\n",
            spare_home.to_str().expect("utf-8 home")
        ),
    )
    .expect("write machine config");

    let request = rimz::harness::auto_redeem::AutoRedeemRequest {
        workspace_id: env.workspace_id.clone(),
        login: "codex@spare".parse().expect("login key"),
        reason: rimz::harness::auto_redeem::RedeemReason::ExpiryRescue,
        request_id: uuid::Uuid::now_v7(),
    };
    let output = env
        .rimz()
        .args(rimz::child_process::agent_helper_argv(
            "auto-redeem",
            &request,
        ))
        .bounded_output()
        .expect("rimz agents auto-redeem");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    let [record] = records.as_slice() else {
        panic!("expected one assist record: {records:?}");
    };
    let rimz::harness::assist_log::Assist::AutoRedeem {
        kind,
        login,
        reason,
        request_id,
        outcome,
        error,
        ..
    } = &record.assist
    else {
        panic!("expected an auto-redeem record: {record:?}");
    };
    assert_eq!(kind, "codex");
    assert_eq!(login.as_ref().map(|login| login.as_str()), Some("spare"));
    assert_eq!(
        *reason,
        rimz::harness::auto_redeem::RedeemReason::ExpiryRescue
    );
    assert_eq!(request_id, &request.request_id.to_string());
    assert_eq!(outcome.as_deref(), Some("reset"));
    assert_eq!(*error, None);

    let requests = server.join().expect("server requests");
    let consume = requests
        .iter()
        .find(|request| request.starts_with("POST "))
        .expect("consume request");
    assert!(
        consume
            .to_ascii_lowercase()
            .contains("authorization: bearer spare-token")
    );
    let body: Value = serde_json::from_str(consume.split_once("\r\n\r\n").expect("request body").1)
        .expect("consume body json");
    assert_eq!(body["redeem_request_id"], request.request_id.to_string());
    assert_eq!(body["credit_id"], "credit-1");
    let assist_value = serde_json::to_value(record).unwrap();
    let redeems = quota_redeem_records(&env);
    let [redeem] = redeems.as_slice() else {
        panic!("expected one quota redeem record: {redeems:?}");
    };
    assert_eq!(redeem["v"], 1);
    assert_eq!(redeem["kind"], "redeem");
    assert_eq!(redeem["provider"], "codex");
    assert_eq!(redeem["trigger"], "auto");
    assert_eq!(redeem["reason"], "expiry_rescue");
    assert_eq!(redeem["request_id"], request.request_id.to_string());
    assert_eq!(redeem["outcome"], "reset");
    assert_eq!(redeem["windows_reset"], true);
    assert!(
        !redeem["window_resets"].as_array().is_none_or(Vec::is_empty),
        "expected non-empty window_resets on reset: {redeem}"
    );
    assert_eq!(redeem["window_resets"], assist_value["window_resets"]);
    assert_eq!(redeem["before"].as_array().map(Vec::len), Some(2));
    assert_eq!(redeem["before"][0]["used_percentage"], 42);
    assert_eq!(redeem["before"][1]["used_percentage"], 7);
    assert_eq!(redeem["after"].as_array().map(Vec::len), Some(2));
    assert_eq!(redeem["after"][0]["used_percentage"], 0);
    assert_eq!(redeem["after"][1]["used_percentage"], 0);
    assert!(redeem.get("error").is_none());
}

#[test]
fn auto_redeem_declined_by_the_fresh_read_spends_and_records_nothing() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    let reset_at = |secs| (now + jiff::SignedDuration::from_secs(secs)).as_second();
    let usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {
                "used_percent": 42,
                "reset_at": reset_at(3600),
                "limit_window_seconds": 18000
            }
        }
    });
    let reset_credits = serde_json::json!({
        "available_count": 1,
        "credits": [{
            "id": "credit-1",
            "status": "available",
            "expires_at": now + jiff::SignedDuration::from_secs(10 * 86400)
        }]
    });
    let (origin, server) = serve_routes(
        vec![
            ("GET /backend-api/wham/usage ", usage.to_string()),
            (
                "GET /backend-api/wham/rate-limit-reset-credits ",
                reset_credits.to_string(),
            ),
            (
                "POST /backend-api/wham/rate-limit-reset-credits/consume ",
                r#"{"code":"reset","windows_reset":1}"#.to_owned(),
            ),
        ],
        2,
    );
    let spare_home = env.home_root.join("spare");
    std::fs::create_dir_all(&spare_home).expect("mkdir spare codex home");
    std::fs::write(
        spare_home.join("auth.json"),
        r#"{"tokens": {"access_token": "spare-token", "account_id": "acc_spare"}}"#,
    )
    .expect("write codex auth");
    std::fs::write(
        spare_home.join("config.toml"),
        format!("chatgpt_base_url = \"{origin}/backend-api\"\n"),
    )
    .expect("write codex config");
    std::fs::create_dir_all(env.rimz_home()).expect("mkdir rimz home");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.codex.spare]\nhome = {:?}\n",
            spare_home.to_str().expect("utf-8 home")
        ),
    )
    .expect("write machine config");

    let request = rimz::harness::auto_redeem::AutoRedeemRequest {
        workspace_id: env.workspace_id.clone(),
        login: "codex@spare".parse().expect("login key"),
        reason: rimz::harness::auto_redeem::RedeemReason::ExpiryRescue,
        request_id: uuid::Uuid::now_v7(),
    };
    let output = env
        .rimz()
        .args(rimz::child_process::agent_helper_argv(
            "auto-redeem",
            &request,
        ))
        .bounded_output()
        .expect("rimz agents auto-redeem");
    let requests = server.join().expect("server requests");
    for read in [
        "GET /backend-api/wham/usage ",
        "GET /backend-api/wham/rate-limit-reset-credits ",
    ] {
        assert!(
            requests.iter().any(|request| request.starts_with(read)),
            "the verdict must be taken on a fresh provider read ({read}): {requests:?}"
        );
    }
    assert!(
        requests.iter().all(|request| !request.starts_with("POST ")),
        "a declined verdict must not consume: {requests:?}"
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
    let stamp = env
        .runtime_paths()
        .shared_credits_path()
        .with_file_name("auto_redeem.codex@spare.json");
    assert!(!stamp.exists(), "{}", stamp.display());
}

fn manual_redeem_fixture(
    env: &Env,
    count: usize,
    code: &str,
    response_clock: Option<Sender<Timestamp>>,
) -> thread::JoinHandle<Vec<String>> {
    env.install_agent_hooks("codex");
    crate::common::trust_codex_hooks(env);
    let now = jiff::Timestamp::now();
    let usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {"used_percent": 42, "reset_at": (now + Duration::from_secs(3600)).as_second(), "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 7, "reset_at": (now + Duration::from_secs(3 * 86400)).as_second(), "limit_window_seconds": 604800}
        }
    });
    let after_usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {"used_percent": 0, "reset_at": (now + Duration::from_secs(18000)).as_second(), "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 0, "reset_at": (now + Duration::from_secs(7 * 86400)).as_second(), "limit_window_seconds": 604800}
        }
    });
    let credits = serde_json::json!({
        "available_count": 1,
        "credits": [{"id": "credit-1", "status": "available", "expires_at": now + Duration::from_secs(10 * 60)}]
    });
    let (origin, server) = serve_http_routes_with(
        vec![
            ("GET /backend-api/wham/usage ", 200, usage.to_string()),
            ("GET /backend-api/wham/usage ", 200, after_usage.to_string()),
            (
                "GET /backend-api/wham/rate-limit-reset-credits ",
                200,
                credits.to_string(),
            ),
            (
                "POST /backend-api/wham/rate-limit-reset-credits/consume ",
                200,
                serde_json::json!({"code": code, "windows_reset": if code == "reset" {2} else {0}})
                    .to_string(),
            ),
        ],
        count,
        move || {
            if let Some(clock) = &response_clock {
                clock.send(Timestamp::now()).unwrap();
            }
        },
    );
    let home = env.home_root.join("spare");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("auth.json"),
        r#"{"tokens":{"access_token":"spare-token","account_id":"acc_spare"}}"#,
    )
    .unwrap();
    let native = env.agent_config_path("codex");
    let config = home.join("config.toml");
    let mut settings: toml::Table = std::fs::read_to_string(&native).unwrap().parse().unwrap();
    settings.insert(
        "chatgpt_base_url".to_owned(),
        format!("{origin}/backend-api").into(),
    );
    let state = settings["hooks"]["state"].as_table_mut().unwrap();
    let prefix = format!("{}:", native.display());
    let trusted = state
        .iter()
        .filter_map(|(key, value)| {
            Some((
                format!("{}:{}", config.display(), key.strip_prefix(&prefix)?),
                value.clone(),
            ))
        })
        .collect::<Vec<_>>();
    state.extend(trusted);
    std::fs::write(&config, toml::to_string(&settings).unwrap()).unwrap();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.codex.spare]\nhome = {:?}\n",
            home.to_str().unwrap()
        ),
    )
    .unwrap();
    server
}

#[test]
fn accounts_redeem_spends_one_credit_and_records_the_manual_login() {
    let env = Env::new();
    // Two preview GETs, consume, then two refresh GETs.
    let (response_clock, response_times) = mpsc::channel();
    let server = manual_redeem_fixture(&env, 5, "reset", Some(response_clock));
    let output = env
        .rimz()
        .args(["accounts", "redeem", "codex", "spare", "--yes"])
        .bounded_output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for fact in [
        "codex@spare",
        "credits",
        "42% used",
        "7% used",
        "refills now",
        "forecast",
        "reset",
    ] {
        assert!(stdout.contains(fact), "missing {fact}: {stdout}");
    }
    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    let [record] = records.as_slice() else {
        panic!("{records:?}")
    };
    let value = serde_json::to_value(record).unwrap();
    assert_eq!(value["assist"], "auto_redeem");
    assert_eq!(value["reason"], "manual");
    assert_eq!(value["login"], "spare");
    assert_eq!(value["outcome"], "reset");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 5);
    let times: Vec<_> = response_times.into_iter().collect();
    assert!(requests[3].starts_with("GET /backend-api/wham/usage "));
    assert_usage_stamped_between(&env, "codex@spare", times[2], times[3]);
    let consume = &requests[2];
    assert!(consume.starts_with("POST /backend-api/wham/rate-limit-reset-credits/consume "));
    let body: Value = serde_json::from_str(consume.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["credit_id"], "credit-1");
    assert_eq!(body["redeem_request_id"], value["request_id"]);
    assert_eq!(
        uuid::Uuid::parse_str(value["request_id"].as_str().unwrap())
            .unwrap()
            .get_version_num(),
        7
    );
    let stamp: Value = serde_json::from_slice(
        &std::fs::read(
            env.runtime_paths()
                .shared_credits_path()
                .with_file_name("auto_redeem.codex@spare.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(stamp["reason"], "manual");
    assert_eq!(stamp["outcome"], "reset");
    let redeems = quota_redeem_records(&env);
    let [redeem] = redeems.as_slice() else {
        panic!("expected one quota redeem record: {redeems:?}");
    };
    assert_eq!(redeem["v"], 1);
    assert_eq!(redeem["provider"], "codex");
    assert_eq!(redeem["trigger"], "manual");
    assert_eq!(redeem["reason"], "manual");
    assert_eq!(redeem["request_id"], value["request_id"]);
    assert_eq!(redeem["outcome"], "reset");
    assert_eq!(redeem["windows_reset"], true);
    assert!(
        !redeem["window_resets"].as_array().is_none_or(Vec::is_empty),
        "expected non-empty window_resets on reset: {redeem}"
    );
    assert_eq!(redeem["window_resets"], value["window_resets"]);
    assert_eq!(redeem["before"].as_array().map(Vec::len), Some(2));
    assert_eq!(redeem["before"][0]["used_percentage"], 42);
    assert_eq!(redeem["before"][1]["used_percentage"], 7);
    assert_eq!(redeem["after"].as_array().map(Vec::len), Some(2));
    assert_eq!(redeem["after"][0]["used_percentage"], 0);
    assert_eq!(redeem["after"][1]["used_percentage"], 0);
    assert!(redeem.get("error").is_none());
}

#[test]
fn accounts_redeem_publishes_post_reset_snapshot_when_config_changes_mid_redeem() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let env = Env::new();
    env.install_agent_hooks("codex");
    crate::common::trust_codex_hooks(&env);
    let now = jiff::Timestamp::now();
    let usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {"used_percent": 42, "reset_at": (now + Duration::from_secs(3600)).as_second(), "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 7, "reset_at": (now + Duration::from_secs(3 * 86400)).as_second(), "limit_window_seconds": 604800}
        }
    });
    let after_usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {"used_percent": 0, "reset_at": (now + Duration::from_secs(18000)).as_second(), "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 0, "reset_at": (now + Duration::from_secs(7 * 86400)).as_second(), "limit_window_seconds": 604800}
        }
    });
    let credits = serde_json::json!({
        "available_count": 1,
        "credits": [{"id": "credit-1", "status": "available", "expires_at": now + Duration::from_secs(10 * 60)}]
    });
    let config_path = env.rimz_home().join("config.toml");
    let config_for_server = config_path.clone();
    let seen = AtomicUsize::new(0);
    let (origin, server) = serve_http_routes_with(
        vec![
            ("GET /backend-api/wham/usage ", 200, usage.to_string()),
            ("GET /backend-api/wham/usage ", 200, after_usage.to_string()),
            (
                "GET /backend-api/wham/rate-limit-reset-credits ",
                200,
                credits.to_string(),
            ),
            (
                "POST /backend-api/wham/rate-limit-reset-credits/consume ",
                200,
                r#"{"code":"reset","windows_reset":2}"#.to_owned(),
            ),
        ],
        5,
        move || {
            // Corrupt config.toml once the consume request lands, after `redeem` resolved the
            // login, and outlast MachineConfig's 2s load_lenient memo so any re-load
            // sees the broken file.
            if seen.fetch_add(1, Ordering::Relaxed) == 2 {
                std::fs::write(&config_for_server, "not = [valid toml\n").unwrap();
                thread::sleep(Duration::from_millis(2100));
            }
        },
    );
    let spare_home = env.home_root.join("spare");
    std::fs::create_dir_all(&spare_home).unwrap();
    std::fs::write(
        spare_home.join("auth.json"),
        r#"{"tokens":{"access_token":"spare-token","account_id":"acc_spare"}}"#,
    )
    .unwrap();
    let native = env.agent_config_path("codex");
    let codex_config = spare_home.join("config.toml");
    let mut settings: toml::Table = std::fs::read_to_string(&native).unwrap().parse().unwrap();
    settings.insert(
        "chatgpt_base_url".to_owned(),
        format!("{origin}/backend-api").into(),
    );
    let state = settings["hooks"]["state"].as_table_mut().unwrap();
    let prefix = format!("{}:", native.display());
    let trusted = state
        .iter()
        .filter_map(|(key, value)| {
            Some((
                format!("{}:{}", codex_config.display(), key.strip_prefix(&prefix)?),
                value.clone(),
            ))
        })
        .collect::<Vec<_>>();
    state.extend(trusted);
    std::fs::write(&codex_config, toml::to_string(&settings).unwrap()).unwrap();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        &config_path,
        format!(
            "[accounts.codex.spare]\nhome = {:?}\n",
            spare_home.to_str().unwrap()
        ),
    )
    .unwrap();

    let output = env
        .rimz()
        .args(["accounts", "redeem", "codex", "spare", "--yes"])
        .bounded_output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.join().unwrap().len(), 5);

    let canonical_spare = std::fs::canonicalize(&spare_home)
        .unwrap()
        .display()
        .to_string();
    let all = quota_ledger_records(&env);
    let snapshots: Vec<_> = all.iter().filter(|r| r["kind"] == "snapshot").collect();
    let redeems: Vec<_> = all.iter().filter(|r| r["kind"] == "redeem").collect();
    assert_eq!(redeems.len(), 1, "{all:?}");
    assert_eq!(redeems[0]["home"], canonical_spare);
    assert_eq!(
        snapshots.len(),
        1,
        "post-reset snapshot must record under the already-resolved login even after config breaks: {all:?}"
    );
    assert_eq!(snapshots[0]["provider"], "codex");
    assert_eq!(snapshots[0]["home"], canonical_spare);
    assert_eq!(snapshots[0]["windows"][0]["used_percentage"], 0);
}

#[test]
fn accounts_refresh_files_default_codex_under_native_home_when_declared_home_is_exported() {
    let env = Env::new();
    let now = jiff::Timestamp::now();
    let reset_5h = (now + Duration::from_secs(3600)).as_second();
    let reset_7d = (now + Duration::from_secs(3 * 86400)).as_second();
    let native_usage = serde_json::json!({
        "plan_type": "plus",
        "rate_limit": {
            "primary_window": {"used_percent": 17, "reset_at": reset_5h, "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 8, "reset_at": reset_7d, "limit_window_seconds": 604800}
        }
    });
    let work_usage = serde_json::json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {"used_percent": 63, "reset_at": reset_5h, "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 29, "reset_at": reset_7d, "limit_window_seconds": 604800}
        }
    });
    let empty_credits = serde_json::json!({ "available_count": 0, "credits": [] });
    let (native_origin, native_server) = serve_routes(
        vec![
            ("GET /backend-api/wham/usage ", native_usage.to_string()),
            (
                "GET /backend-api/wham/rate-limit-reset-credits ",
                empty_credits.to_string(),
            ),
        ],
        2,
    );
    let (work_origin, work_server) = serve_routes(
        vec![
            ("GET /backend-api/wham/usage ", work_usage.to_string()),
            (
                "GET /backend-api/wham/rate-limit-reset-credits ",
                empty_credits.to_string(),
            ),
        ],
        2,
    );

    let native_home = env.home_root.join(".codex");
    let work_home = env.rimz_home().join("accounts/codex/work");
    std::fs::create_dir_all(&native_home).unwrap();
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::write(
        native_home.join("auth.json"),
        r#"{"tokens":{"access_token":"native-token","account_id":"acc_native"}}"#,
    )
    .unwrap();
    std::fs::write(
        native_home.join("config.toml"),
        format!("chatgpt_base_url = \"{native_origin}/backend-api\"\n"),
    )
    .unwrap();
    std::fs::write(
        work_home.join("auth.json"),
        r#"{"tokens":{"access_token":"work-token","account_id":"acc_work"}}"#,
    )
    .unwrap();
    std::fs::write(
        work_home.join("config.toml"),
        format!("chatgpt_base_url = \"{work_origin}/backend-api\"\n"),
    )
    .unwrap();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[accounts.codex.work]\nhome = '{}'\n", work_home.display()),
    )
    .unwrap();

    // Seed accounts cache as logged in so `rimz accounts codex --json --refresh` probes usage for
    // both.
    let now_ms = now.as_millisecond().max(0) as u64;
    let accounts_cache_path = env.runtime_paths().shared_accounts_path();
    std::fs::create_dir_all(accounts_cache_path.parent().unwrap()).unwrap();
    std::fs::write(
        &accounts_cache_path,
        serde_json::to_vec(&serde_json::json!({
            "logins": {
                "codex@default": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": { "plan": "plus", "metered": true, "account_id": "acc_native" }
                },
                "codex@work": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": { "plan": "pro", "metered": true, "account_id": "acc_work" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Fake `codex` binary so account probing sees both homes logged in without network.
    let bin_dir = env.home_root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let codex_bin = bin_dir.join("codex");
    std::fs::write(
        &codex_bin,
        "#!/bin/sh\nif [ \"${1:-}\" = \"--version\" ]; then echo 'codex-cli 0.99.0'; exit 0; fi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&codex_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Simulate a room pane running on `codex@work` (CODEX_HOME exported to work's declared home).
    let output = env
        .rimz()
        .args(["accounts", "show", "codex", "--json", "--refresh"])
        .env("CODEX_HOME", &work_home)
        .env("PATH", path_with_front(&bin_dir))
        .env("RIMZ_CODEX_APP_SERVER_SOCK", "")
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let native_reqs = native_server.join().unwrap();
    let work_reqs = work_server.join().unwrap();
    assert_eq!(native_reqs.len(), 2);
    assert!(native_reqs.iter().all(|req| {
        req.to_ascii_lowercase()
            .contains("authorization: bearer native-token")
    }));
    assert_eq!(work_reqs.len(), 2);
    assert!(work_reqs.iter().all(|req| {
        req.to_ascii_lowercase()
            .contains("authorization: bearer work-token")
    }));

    let canonical_native = std::fs::canonicalize(&native_home)
        .unwrap()
        .display()
        .to_string();
    let snapshots: Vec<_> = quota_ledger_records(&env)
        .into_iter()
        .filter(|r| r["kind"] == "snapshot")
        .collect();
    assert_eq!(snapshots.len(), 2, "{snapshots:?}");
    let native_snap = snapshots
        .iter()
        .find(|r| r["home"] == canonical_native)
        .unwrap_or_else(|| {
            panic!("expected default snapshot under native home `{canonical_native}`, got: {snapshots:?}")
        });
    assert_eq!(native_snap["windows"][0]["used_percentage"], 17);
    let work_snap = snapshots
        .iter()
        .find(|r| r["home"] == "codex/work")
        .unwrap_or_else(|| panic!("expected work snapshot under `codex/work`, got: {snapshots:?}"));
    assert_eq!(work_snap["windows"][0]["used_percentage"], 63);
}

#[test]
fn accounts_redeem_nothing_to_reset_exits_four_and_records_the_outcome() {
    let env = Env::new();
    // Two preview GETs and consume; no refresh for a non-reset.
    let server = manual_redeem_fixture(&env, 3, "nothing_to_reset", None);
    let output = env
        .rimz()
        .args(["accounts", "redeem", "codex", "spare", "--yes"])
        .bounded_output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    let [record] = records.as_slice() else {
        panic!("{records:?}")
    };
    let assist = serde_json::to_value(record).unwrap();
    assert_eq!(assist["outcome"], "nothing_to_reset");
    assert_eq!(server.join().unwrap().len(), 3);
    let redeems = quota_redeem_records(&env);
    let [redeem] = redeems.as_slice() else {
        panic!("expected one quota redeem record: {redeems:?}");
    };
    assert_eq!(redeem["request_id"], assist["request_id"]);
    assert_eq!(redeem["trigger"], "manual");
    assert_eq!(redeem["outcome"], "nothing_to_reset");
    assert_eq!(redeem["windows_reset"], false);
    assert_eq!(redeem["before"].as_array().map(Vec::len), Some(2));
    assert!(redeem["after"].is_null());
}

#[test]
fn accounts_redeem_dry_run_reads_only_and_leaves_no_stamp_or_record() {
    let env = Env::new();
    // Only the two preview GETs.
    let server = manual_redeem_fixture(&env, 2, "reset", None);
    let output = env
        .rimz()
        .args(["accounts", "redeem", "codex", "spare", "--dry-run"])
        .bounded_output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("codex@spare"));
    assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
    assert!(quota_redeem_records(&env).is_empty());
    assert!(
        !env.runtime_paths()
            .shared_credits_path()
            .with_file_name("auto_redeem.codex@spare.json")
            .exists()
    );
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| request.starts_with("GET "))
    );
}

#[test]
fn accounts_redeem_non_terminal_refuses_before_provider_reads() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["accounts", "redeem", "codex"])
        .stdin(std::process::Stdio::null())
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
    let output = env
        .rimz()
        .args(["accounts", "redeem", "claude"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--yes"), "{stderr}");
}

/// Answer `count` requests, each with the body of the route its request line
/// starts with, and return every request with its body. One request past
/// `count` is served and returned too when it arrives within
/// `STRAY_REQUEST_WINDOW` of the last expected one, so a caller's count
/// assertion fails on a request the test did not expect. While fewer than
/// `count` have arrived, the stub waits up to `EXPECTED_REQUEST_WINDOW` for
/// the next one: a hang guard for a request that never comes, not a schedule
/// the client must keep.
fn serve_routes(
    routes: Vec<(&'static str, String)>,
    count: usize,
) -> (String, thread::JoinHandle<Vec<String>>) {
    serve_http_routes(
        routes
            .into_iter()
            .map(|(path, body)| (path, 200, body))
            .collect(),
        count,
    )
}

const STRAY_REQUEST_WINDOW: Duration = Duration::from_millis(500);

/// Sized above the product's own bound on one account batch, 110 s for the
/// `accounts.rs` callers (`query_provider_accounts`): `rimz accounts` reads
/// usage only once every login is probed, so a slow batch on a loaded host
/// must not outlast the stub.
const EXPECTED_REQUEST_WINDOW: Duration = Duration::from_secs(120);

/// `serve_routes` with a status per route; see it for both windows.
pub(super) fn serve_http_routes(
    routes: Vec<(&'static str, u16, String)>,
    count: usize,
) -> (String, thread::JoinHandle<Vec<String>>) {
    serve_http_routes_with(routes, count, || {})
}

fn serve_http_routes_with(
    routes: Vec<(&'static str, u16, String)>,
    count: usize,
    mut before_response: impl FnMut() + Send + 'static,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind http stub");
    let addr = listener.local_addr().expect("local addr");
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let accept_window = |served: usize| {
            if served < count {
                EXPECTED_REQUEST_WINDOW
            } else {
                STRAY_REQUEST_WINDOW
            }
        };
        let mut deadline = Instant::now() + accept_window(0);
        while requests.len() <= count {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => panic!("accept request: {error}"),
            };
            stream.set_nonblocking(false).expect("set blocking stream");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set read timeout");
            let mut request = Vec::new();
            let mut buf = [0_u8; 1024];
            loop {
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let content_length = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .map_or(0, |(_, value)| {
                            value.trim().parse::<usize>().expect("content-length")
                        });
                    if body.len() >= content_length {
                        break;
                    }
                }
                let read = stream.read(&mut buf).expect("read request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let matching: Vec<_> = routes
                .iter()
                .filter(|(route, _, _)| request.starts_with(route))
                .collect();
            let previous = matching.first().map_or(0, |(route, _, _)| {
                requests
                    .iter()
                    .filter(|request: &&String| request.starts_with(route))
                    .count()
            });
            let (status, body) = matching
                .get(previous.min(matching.len().saturating_sub(1)))
                .map_or((404, ""), |(_, status, body)| (*status, body.as_str()));
            requests.push(request);
            deadline = Instant::now() + accept_window(requests.len());
            if status == 0 {
                continue;
            }
            let response = format!(
                "HTTP/1.1 {status} Stub\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len(),
            );
            before_response();
            stream
                .write_all(response.as_bytes())
                .expect("write response");
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

fn claude_redeem_usage() -> Value {
    serde_json::json!({
        "five_hour": {"utilization": 42, "resets_at": "2100-01-01T00:00:00Z"},
        "seven_day": {"utilization": 7, "resets_at": "2100-01-02T00:00:00Z"},
        "cedar_ember": {"eligible": true, "next_grant_id": "selected", "grants": [
            {"id": "other", "resets_left": 1, "usable_now": true, "paused": true,
             "label": "Paused reset", "clears": ["five_hour", "seven_day"]},
            {"id": "selected", "resets_left": 1, "usable_now": true, "ends_at": "2100-02-01T00:00:00Z",
             "label": "Ordinary reset", "clears": ["five_hour", "seven_day"]}
        ]}
    })
}

#[derive(Default)]
struct ClaudeRedeemOptions {
    named_org: bool,
    omit_cleared: bool,
    fail_refresh: bool,
    response_clock: Option<Sender<Timestamp>>,
}

fn claude_redeem_fixture(
    env: &Env,
    usage: Value,
    profile_status: u16,
    claim_status: u16,
    result: &str,
    count: usize,
    options: ClaudeRedeemOptions,
) -> (String, thread::JoinHandle<Vec<String>>) {
    env.install_agent_hooks("claude");
    let native = env.home_root.join(".claude");
    let spare = env.home_root.join("spare");
    for (home, token) in [(&native, "default"), (&spare, "spare")] {
        std::fs::create_dir_all(home).unwrap();
        write_claude_credentials(home, token);
    }
    std::fs::copy(native.join("settings.json"), spare.join("settings.json")).unwrap();
    write_fake_claude(&env.home_root.join("bin"));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[harness.auto_redeem]\nlevel = \"paced\"\n[accounts.claude.spare]\nhome = {:?}\n",
            spare.to_str().unwrap()
        ),
    )
    .unwrap();
    let org = if options.named_org {
        "spare-org"
    } else {
        "profile-org"
    };
    let claim_route = if options.named_org {
        "POST /api/organizations/spare-org/reset_rate_limits "
    } else {
        "POST /api/organizations/profile-org/reset_rate_limits "
    };
    let mut refreshed = usage.clone();
    if claim_status == 200 && result == "reset" {
        refreshed["five_hour"]["utilization"] = 0.into();
        refreshed["five_hour"]["resets_at"] = "2100-01-01T05:00:00Z".into();
        refreshed["seven_day"]["utilization"] = 0.into();
        refreshed["cedar_ember"]["grants"][1]["resets_left"] = 0.into();
        refreshed["extra_usage"] = serde_json::json!({
            "is_enabled": true, "used_credits": 725, "monthly_limit": 5000
        });
    }
    let mut response = serde_json::json!({"result": result, "reason": "provider reason", "cleared": if result == "reset" {vec!["five_hour", "seven_day"]} else {Vec::new()}});
    if options.omit_cleared {
        response.as_object_mut().unwrap().remove("cleared");
    }
    let (origin, server) = serve_http_routes_with(
        vec![
            (
                "GET /api/oauth/usage?cedar_ember=1&skip_spend=1 ",
                200,
                usage.to_string(),
            ),
            (
                "GET /api/oauth/usage?cedar_ember=1 ",
                if options.fail_refresh { 401 } else { 200 },
                refreshed.to_string(),
            ),
            (
                "GET /api/oauth/profile ",
                profile_status,
                serde_json::json!({"organization":{"uuid": org}}).to_string(),
            ),
            (
                claim_route,
                claim_status,
                if result == "malformed" {
                    "{".to_owned()
                } else {
                    response.to_string()
                },
            ),
        ],
        count,
        move || {
            if let Some(clock) = &options.response_clock {
                clock.send(Timestamp::now()).unwrap();
            }
        },
    );
    (format!("{origin}/api/oauth/usage"), server)
}

fn claude_redeem_command(
    env: &Env,
    usage_url: &str,
    name: &str,
    flag: &str,
) -> std::process::Output {
    let mut command = env.rimz();
    command.args(["accounts", "redeem", "claude"]);
    if !name.is_empty() {
        command.arg(name);
    }
    if !flag.is_empty() {
        command.arg(flag);
    }
    // The preview prints local times: pin the zone its date assertions read.
    command
        .env("RIMZ_CLAUDE_OAUTH_USAGE_URL", usage_url)
        .env("PATH", path_with_front(&env.home_root.join("bin")))
        .env("TZ", "America/New_York")
        .bounded_output()
        .unwrap()
}

fn claude_redeem_stamp(env: &Env, name: &str) -> std::path::PathBuf {
    env.runtime_paths()
        .shared_credits_path()
        .with_file_name(format!("auto_redeem.claude@{name}.json"))
}

#[test]
fn claude_redeem_dry_run_has_two_reads_a_forecast_and_no_durable_attempt() {
    let mut fable = claude_redeem_usage();
    fable["cedar_ember"]["grants"][1]["label"] = "Fable reset".into();
    fable["cedar_ember"]["grants"][1]["clears"] = serde_json::json!(["five_hour"]);
    let refills = "refills now, reset stays at";
    for (usage, level, label, weekly, forecast) in [
        (
            claude_redeem_usage(),
            "paced",
            "Ordinary reset",
            refills,
            "armed",
        ),
        (
            claude_redeem_usage(),
            "rescue",
            "Ordinary reset",
            refills,
            "off",
        ),
        (
            fable,
            "paced",
            "Fable reset",
            "not refilled by this grant",
            "holding",
        ),
    ] {
        let env = Env::new();
        let (url, server) =
            claude_redeem_fixture(&env, usage, 200, 200, "reset", 2, Default::default());
        let config = env.rimz_home().join("config.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, text.replace("\"paced\"", &format!("{level:?}"))).unwrap();
        let output = claude_redeem_command(&env, &url, "", "--dry-run");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let row = |label: &str| {
            stdout
                .lines()
                .find(|line| line.trim_start().starts_with(label))
                .unwrap_or_default()
        };
        assert!(
            row("credits:").split_whitespace().nth(1) == Some("2;")
                && row("spends:").contains(&format!("{label}; expires in "))
                && row("spends:").contains("2100-01-31")
                && row("redeem 5h:").contains("refills now, reset stays at")
                && row("redeem 7d:").contains(weekly),
            "{stdout}"
        );
        assert!(
            row("auto-redeem forecast:")
                .ends_with(&format!(" {forecast}, if the longest window ran dry now")),
            "Claude's forecast follows its level as Codex's does: {stdout}"
        );
        assert!(!claude_redeem_stamp(&env, "default").exists());
        assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
        assert!(quota_redeem_records(&env).is_empty());
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests.iter().all(|request| request.starts_with("GET ")));
    }
}

#[test]
fn claude_redeem_results_persist_once_and_refresh_only_a_reset() {
    for (result, outcome, exit) in [
        ("reset", "reset", 0),
        ("already_used", "already_redeemed", 5),
        ("not_limited", "nothing_to_reset", 4),
        ("ineligible", "no_credit", 3),
        ("unavailable", "no_credit", 3),
        ("cooldown", "cooldown", 7),
        ("new_result", "unknown", 6),
    ] {
        let env = Env::new();
        let (response_clock, response_times) = mpsc::channel();
        let (url, server) = claude_redeem_fixture(
            &env,
            claude_redeem_usage(),
            200,
            200,
            result,
            if result == "reset" { 4 } else { 3 },
            ClaudeRedeemOptions {
                response_clock: Some(response_clock),
                ..Default::default()
            },
        );
        let output = claude_redeem_command(&env, &url, "", "--yes");
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{result}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let spent = if result == "reset" {
            " (spent Ordinary reset)"
        } else {
            ""
        };
        assert!(
            stdout
                .lines()
                .any(|line| line == format!("claude@default: {outcome}{spent}")),
            "{stdout}"
        );
        let stamp = read_json(claude_redeem_stamp(&env, "default"));
        assert_eq!(stamp["outcome"], outcome);
        let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
        assert_eq!(records.len(), 1);
        let record = serde_json::to_value(&records[0]).unwrap();
        assert_eq!(record["kind"], "claude");
        assert_eq!(record["reason"], "manual");
        assert_eq!(record["outcome"], outcome);
        assert_eq!(record["windows_reset"], result == "reset");
        let redeems = quota_redeem_records(&env);
        let [redeem] = redeems.as_slice() else {
            panic!("{result}: expected one quota redeem record: {redeems:?}");
        };
        assert_eq!(redeem["v"], 1);
        assert_eq!(redeem["provider"], "claude");
        assert_eq!(redeem["trigger"], "manual");
        assert_eq!(redeem["reason"], "manual");
        assert_eq!(redeem["request_id"], record["request_id"]);
        assert_eq!(redeem["outcome"], outcome);
        assert_eq!(redeem["windows_reset"], result == "reset");
        if result == "reset" {
            assert!(
                !redeem["window_resets"].as_array().is_none_or(Vec::is_empty),
                "expected non-empty window_resets on reset: {redeem}"
            );
            assert_eq!(redeem["window_resets"], record["window_resets"]);
        } else {
            assert_eq!(redeem["window_resets"], serde_json::json!([]));
        }
        assert_eq!(redeem["before"].as_array().map(Vec::len), Some(2));
        assert_eq!(redeem["before"][0]["used_percentage"], 42);
        assert_eq!(redeem["before"][1]["used_percentage"], 7);
        if result == "reset" {
            assert_eq!(redeem["after"].as_array().map(Vec::len), Some(2));
            assert_eq!(redeem["after"][0]["used_percentage"], 0);
            assert_eq!(redeem["after"][1]["used_percentage"], 0);
        } else {
            assert!(redeem["after"].is_null());
        }
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), if result == "reset" { 4 } else { 3 });
        assert!(requests[0].starts_with("GET /api/oauth/usage?cedar_ember=1&skip_spend=1 "));
        let claims: Vec<_> = requests
            .iter()
            .filter(|request| request.starts_with("POST "))
            .collect();
        assert_eq!(claims.len(), 1);
        let claim = claims[0];
        assert!(claim.starts_with("POST /api/organizations/profile-org/reset_rate_limits "));
        let headers = claim.split_once("\r\n\r\n").unwrap().0.to_lowercase();
        for header in [
            "authorization: bearer access-default",
            "anthropic-beta: oauth-2025-04-20",
            "user-agent: claude-cli/2.1.173 (external, cli)",
            "content-type: application/json",
            "accept: application/json",
        ] {
            assert!(headers.contains(header), "{headers}");
        }
        let body: Value = serde_json::from_str(claim.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body.as_object().unwrap().len(), 3);
        assert_eq!(body["program"], "cedar_ember");
        assert_eq!(body["grant_id"], "selected");
        assert_eq!(body["request_id"], stamp["request_id"]);
        assert_eq!(body["request_id"], record["request_id"]);
        assert_eq!(
            uuid::Uuid::parse_str(body["request_id"].as_str().unwrap())
                .unwrap()
                .get_version_num(),
            7
        );
        if result == "reset" {
            assert!(requests[3].starts_with("GET /api/oauth/usage?cedar_ember=1 "));
            let times: Vec<_> = response_times.into_iter().collect();
            assert_usage_stamped_between(&env, "claude@default", times[2], times[3]);
            assert_eq!(
                read_json(env.runtime_paths().shared_credits_path())["logins"]["claude@default"]["extra_credits"]
                    ["known"]["used_usd"],
                7.25
            );
            assert_eq!(
                read_json(env.runtime_paths().shared_credits_path())["logins"]["claude@default"]["reset_credits"]
                    ["count"],
                1
            );
            let output = env
                .rimz()
                .args(["stats", "--json"])
                .bounded_output()
                .unwrap();
            assert!(output.status.success());
            let stats: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(stats["assists"]["manual_redeems"], 1, "{stats}");
            assert_eq!(stats["assists"]["manual_resets"], 1);
        }
    }
}

fn quota_ledger_records(env: &Env) -> Vec<Value> {
    let dir = rimz::disk::paths::SpendingHistoryPaths::under(&env.rimz_home().join("accounts"))
        .quota_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    let mut records = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(path).unwrap();
        for line in text.lines().filter(|line| !line.is_empty()) {
            records.push(serde_json::from_str(line).unwrap());
        }
    }
    records
}

fn quota_redeem_records(env: &Env) -> Vec<Value> {
    quota_ledger_records(env)
        .into_iter()
        .filter(|value| value["kind"] == "redeem")
        .collect()
}

fn assert_usage_stamped_between(env: &Env, login: &str, after: Timestamp, by: Timestamp) {
    let path = RateLimitsCache::shared_path(&env.runtime_paths());
    let cache: RateLimitsCache = serde_json::from_value(read_json(path)).unwrap();
    let windows = &cache.entries[&login.parse().unwrap()].limits.windows;
    assert!(!windows.is_empty());
    let stamp = windows[0].observed_at.expect("published usage has a stamp");
    assert!(
        after < stamp && stamp <= by,
        "{login}: {stamp} not in ({after}, {by}]"
    );
    assert!(
        windows
            .iter()
            .all(|window| window.observed_at == Some(stamp))
    );
}

#[test]
fn claude_redeem_named_account_uses_only_its_credentials() {
    let env = Env::new();
    let (url, server) = claude_redeem_fixture(
        &env,
        claude_redeem_usage(),
        200,
        200,
        "reset",
        4,
        ClaudeRedeemOptions {
            named_org: true,
            ..Default::default()
        },
    );
    let output = claude_redeem_command(&env, &url, "spare", "--yes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[2].starts_with("POST /api/organizations/spare-org/reset_rate_limits "));
    assert!(requests.iter().all(|request| {
        request
            .to_lowercase()
            .contains("authorization: bearer access-spare")
            && !request.contains("access-default")
    }));
    assert_eq!(
        read_json(claude_redeem_stamp(&env, "spare"))["outcome"],
        "reset"
    );
}

#[test]
fn claude_redeem_holds_do_not_reserve_or_record() {
    for (field, value, code, reason) in [
        ("paused", true.into(), 3, "paused"),
        (
            "cooldown_until",
            "2100-01-01T00:00:00Z".into(),
            7,
            "cooldown",
        ),
    ] {
        let env = Env::new();
        let mut usage = claude_redeem_usage();
        if field == "paused" {
            usage["cedar_ember"]["grants"][1][field] = value;
        } else {
            usage["cedar_ember"][field] = value;
        }
        let (url, server) =
            claude_redeem_fixture(&env, usage, 200, 200, "reset", 1, Default::default());
        let output = claude_redeem_command(&env, &url, "", "--yes");
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("hold")
                && stdout.contains(reason)
                && stdout
                    .lines()
                    .any(|line| line.split_whitespace().take(2).eq(["credits:", "2;"])),
            "{stdout}"
        );
        assert!(!claude_redeem_stamp(&env, "default").exists());
        assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
        assert!(quota_redeem_records(&env).is_empty());
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[test]
fn claude_redeem_unknown_transport_outcomes_leave_a_live_reservation() {
    for status in [503, 0, 200] {
        let env = Env::new();
        let (url, server) = claude_redeem_fixture(
            &env,
            claude_redeem_usage(),
            200,
            status,
            if status == 200 { "malformed" } else { "reset" },
            5,
            Default::default(),
        );
        let output = claude_redeem_command(&env, &url, "", "--yes");
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("outcome is unknown") && stderr.contains("Settings > Usage"),
            "{stderr}"
        );
        let stamp = read_json(claude_redeem_stamp(&env, "default"));
        assert!(stamp.get("outcome").is_none());
        let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
        assert_eq!(records.len(), 1);
        let assist = serde_json::to_value(&records[0]).unwrap();
        assert!(
            assist["error"]
                .as_str()
                .unwrap()
                .contains("outcome is unknown")
        );
        let redeems = quota_redeem_records(&env);
        let [redeem] = redeems.as_slice() else {
            panic!("status {status}: expected one quota redeem record: {redeems:?}");
        };
        assert_eq!(redeem["request_id"], assist["request_id"]);
        assert_eq!(redeem["trigger"], "manual");
        assert!(redeem["outcome"].is_null());
        assert!(
            redeem["error"]
                .as_str()
                .unwrap()
                .contains("outcome is unknown")
        );
        assert_eq!(redeem["before"].as_array().map(Vec::len), Some(2));
        assert!(redeem["after"].is_null());
        let retry = claude_redeem_command(&env, &url, "", "--yes");
        assert_eq!(retry.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&retry.stderr).contains("pending attempt"));
        assert_eq!(read_json(claude_redeem_stamp(&env, "default")), stamp);
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 5);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.starts_with("POST "))
                .count(),
            1
        );
    }
}

/// Runs the hidden auto-redeem helper for `claude@<name>` against a fixture.
fn claude_auto_redeem(
    env: &Env,
    usage_url: &str,
    name: &str,
    request_id: uuid::Uuid,
) -> (
    rimz::harness::auto_redeem::AutoRedeemRequest,
    std::process::Output,
) {
    let request = rimz::harness::auto_redeem::AutoRedeemRequest {
        workspace_id: env.workspace_id.clone(),
        login: format!("claude@{name}").parse().unwrap(),
        reason: rimz::harness::auto_redeem::RedeemReason::ExpiryRescue,
        request_id,
    };
    let output = env
        .rimz()
        .args(rimz::child_process::agent_helper_argv(
            "auto-redeem",
            &request,
        ))
        .env("RIMZ_CLAUDE_OAUTH_USAGE_URL", usage_url)
        .env("PATH", path_with_front(&env.home_root.join("bin")))
        .bounded_output()
        .unwrap();
    (request, output)
}

/// `claude_redeem_usage` with the selected grant clearing both windows and
/// expiring in ten minutes, and the other grant clearing them too.
fn claude_dying_usage() -> Value {
    let mut usage = claude_redeem_usage();
    let expiry = Timestamp::now() + jiff::SignedDuration::from_secs(10 * 60);
    for grant in usage["cedar_ember"]["grants"].as_array_mut().unwrap() {
        grant["clears"] = serde_json::json!(["five_hour", "seven_day"]);
    }
    usage["cedar_ember"]["grants"][1]["ends_at"] = expiry.to_string().into();
    usage
}

/// The in-use login's windows read 0%, which an idle login's rescue skips, so
/// its rescue proves the helper judged it in use.
#[test]
fn auto_redeem_rescues_an_in_use_and_an_idle_claude_login_and_records_each() {
    for (name, in_use) in [("default", true), ("spare", false)] {
        let env = Env::new();
        let mut usage = claude_dying_usage();
        if in_use {
            env.record(&env.project_root);
            usage["five_hour"]["utilization"] = 0.into();
            usage["seven_day"]["utilization"] = 0.into();
        }
        let (url, server) =
            claude_redeem_fixture(&env, usage, 200, 200, "reset", 4, Default::default());
        let (request, output) = claude_auto_redeem(&env, &url, name, uuid::Uuid::now_v7());
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
        let [record] = records.as_slice() else {
            panic!("{name}: expected one assist record: {records:?}");
        };
        let rimz::harness::assist_log::Assist::AutoRedeem {
            kind,
            login,
            reason,
            request_id,
            outcome,
            error,
            ..
        } = &record.assist
        else {
            panic!("{name}: expected an auto-redeem record: {record:?}");
        };
        assert_eq!(kind, "claude");
        assert_eq!(login.as_ref().map(|login| login.as_str()), Some(name));
        assert_eq!(
            *reason,
            rimz::harness::auto_redeem::RedeemReason::ExpiryRescue
        );
        assert_eq!(request_id, &request.request_id.to_string());
        assert_eq!((outcome.as_deref(), error), (Some("reset"), &None));
        let stamp = read_json(claude_redeem_stamp(&env, name));
        assert_eq!(stamp["outcome"], "reset", "{name}");
        let assist_value = serde_json::to_value(record).unwrap();
        let redeems = quota_redeem_records(&env);
        let [redeem] = redeems.as_slice() else {
            panic!("{name}: expected one quota redeem record: {redeems:?}");
        };
        assert_eq!(redeem["provider"], "claude");
        assert_eq!(redeem["trigger"], "auto");
        assert_eq!(redeem["reason"], "expiry_rescue");
        assert_eq!(redeem["request_id"], request.request_id.to_string());
        assert_eq!(redeem["outcome"], "reset");
        assert!(
            !redeem["window_resets"].as_array().is_none_or(Vec::is_empty),
            "{name}: expected non-empty window_resets on reset: {redeem}"
        );
        assert_eq!(redeem["window_resets"], assist_value["window_resets"]);
        assert_eq!(redeem["before"].as_array().map(Vec::len), Some(2));
        assert_eq!(redeem["after"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            redeem["before"][0]["used_percentage"],
            if in_use { 0 } else { 42 }
        );
        assert_eq!(redeem["before"][0]["resets_at"], "2100-01-01T00:00:00Z");
        assert_eq!(redeem["after"][0]["used_percentage"], 0);
        assert_eq!(redeem["after"][0]["resets_at"], "2100-01-01T05:00:00Z");

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 4, "{name}: {requests:?}");
        let claims = requests
            .iter()
            .filter(|request| request.starts_with("POST "))
            .collect::<Vec<_>>();
        let [claim] = claims.as_slice() else {
            panic!("{name}: expected one claim: {requests:?}");
        };
        assert!(
            claim
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer access-{name}")),
            "{name}: {claim}"
        );
        let body: Value = serde_json::from_str(claim.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["grant_id"], "selected", "{name}");
        assert_eq!(body["request_id"], request.request_id.to_string(), "{name}");
    }
}

#[test]
fn auto_redeem_declines_a_held_claude_offer_and_keeps_the_producer_stamp() {
    let env = Env::new();
    let mut usage = claude_dying_usage();
    usage["cedar_ember"]["cooldown_until"] = "2100-01-01T00:00:00Z".into();
    let (url, server) =
        claude_redeem_fixture(&env, usage, 200, 200, "reset", 1, Default::default());
    let request_id = uuid::Uuid::now_v7();
    let stamp = claude_redeem_stamp(&env, "default");
    std::fs::create_dir_all(stamp.parent().unwrap()).unwrap();
    std::fs::write(
        &stamp,
        serde_json::json!({
            "attempted_at": Timestamp::now(),
            "request_id": request_id.to_string(),
            "reason": "expiry_rescue",
        })
        .to_string(),
    )
    .unwrap();
    let (_, output) = claude_auto_redeem(&env, &url, "default", request_id);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let kept = read_json(stamp.clone());
    assert_eq!(
        (kept["request_id"].as_str(), kept.get("outcome")),
        (Some(request_id.to_string().as_str()), None),
        "the producer's pending stamp stands and throttles the next spawn"
    );
    assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests.iter().all(|request| request.starts_with("GET ")),
        "{requests:?}"
    );
}

#[test]
fn claude_redeem_profile_and_credential_failures_spend_nothing() {
    for profile_status in [404, 401] {
        let env = Env::new();
        let (url, server) = claude_redeem_fixture(
            &env,
            claude_redeem_usage(),
            profile_status,
            200,
            "reset",
            2,
            Default::default(),
        );
        let output = claude_redeem_command(&env, &url, "", "--yes");
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "claude OAuth profile HTTP status {profile_status}"
            )),
            "{stderr}"
        );
        assert!(!claude_redeem_stamp(&env, "default").exists());
        assert_eq!(server.join().unwrap().len(), 2);
    }
    let env = Env::new();
    let (url, server) = claude_redeem_fixture(
        &env,
        claude_redeem_usage(),
        200,
        200,
        "reset",
        0,
        Default::default(),
    );
    let path = env.home_root.join(".claude/.credentials.json");
    let mut credentials = read_json(path.clone());
    credentials["claudeAiOauth"]["expiresAt"] = 1.into();
    std::fs::write(path, credentials.to_string()).unwrap();
    let output = claude_redeem_command(&env, &url, "", "--yes");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("token is expired"));
    assert!(!claude_redeem_stamp(&env, "default").exists());
    assert!(server.join().unwrap().is_empty());
}

#[test]
fn claude_redeem_missing_cleared_and_failed_refresh_still_complete_the_claim() {
    let env = Env::new();
    let (url, server) = claude_redeem_fixture(
        &env,
        claude_redeem_usage(),
        200,
        200,
        "reset",
        4,
        ClaudeRedeemOptions {
            omit_cleared: true,
            fail_refresh: true,
            ..Default::default()
        },
    );
    let output = claude_redeem_command(&env, &url, "", "--yes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage refresh failed"));
    assert_eq!(
        read_json(claude_redeem_stamp(&env, "default"))["outcome"],
        "reset"
    );
    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    assert_eq!(
        serde_json::to_value(&records[0]).unwrap()["windows_reset"],
        false
    );
    assert_eq!(server.join().unwrap().len(), 4);
}

#[test]
fn claude_redeem_live_reservation_and_nonterminal_refuse_without_claiming() {
    let env = Env::new();
    let (url, server) = claude_redeem_fixture(
        &env,
        claude_redeem_usage(),
        200,
        200,
        "reset",
        2,
        Default::default(),
    );
    let output = claude_redeem_command(&env, &url, "", "");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--yes"));
    let path = claude_redeem_stamp(&env, "default");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::json!({"attempted_at": jiff::Timestamp::now(), "request_id": "pending", "reason": "manual"}).to_string()).unwrap();
    let output = claude_redeem_command(&env, &url, "", "--yes");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("pending attempt"));
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn claude_redeem_declined_terminal_confirmation_spends_nothing() {
    let env = Env::new();
    let (url, server) = claude_redeem_fixture(
        &env,
        claude_redeem_usage(),
        200,
        200,
        "reset",
        2,
        Default::default(),
    );
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut master = std::fs::File::from(pty.master);
    master.write_all(b"n\n").unwrap();
    let output = env
        .rimz()
        .args(["accounts", "redeem", "claude"])
        .stdin(std::process::Stdio::from(pty.slave))
        .env("RIMZ_CLAUDE_OAUTH_USAGE_URL", url)
        .env("PATH", path_with_front(&env.home_root.join("bin")))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("nothing spent"));
    assert!(!claude_redeem_stamp(&env, "default").exists());
    assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn claude_redeem_cooldown_uses_local_preview_time() {
    let env = Env::new();
    let mut usage = claude_redeem_usage();
    usage["cedar_ember"]["cooldown_until"] = "2100-01-01T00:00:00Z".into();
    let (url, server) =
        claude_redeem_fixture(&env, usage, 200, 200, "reset", 1, Default::default());
    let output = env
        .rimz()
        .args(["accounts", "redeem", "claude", "--yes"])
        .env("RIMZ_CLAUDE_OAUTH_USAGE_URL", url)
        .env("PATH", path_with_front(&env.home_root.join("bin")))
        .env("TZ", "America/New_York")
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("cooldown until 2099-12-31 19:00:00 -05:00"),
        "{stdout}"
    );
    assert!(
        stdout.contains("reset stays at 2099-12-31 19:00:00 -05:00"),
        "{stdout}"
    );
    assert!(!claude_redeem_stamp(&env, "default").exists());
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn accounts_redeem_kind_without_named_accounts_lists_supported_kinds() {
    for kind in ["kimi", "claud"] {
        let env = Env::new();
        let output = env
            .rimz()
            .args(["accounts", "redeem", kind, "--dry-run"])
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "{kind} has no named accounts; accounts are supported for claude, codex, pi, antigravity, grok"
            )),
            "{stderr}"
        );
    }
}

#[test]
fn pi_accounts_refuse_reset_credit_redemption_at_the_provider() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["accounts", "redeem", "pi", "--dry-run"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pi does not support reset-credit redemption"),
        "{stderr}"
    );
}

#[test]
fn grok_accounts_refuse_reset_credit_redemption_at_the_provider() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["accounts", "redeem", "grok", "--dry-run"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("grok does not support reset-credit redemption"),
        "{stderr}"
    );
}

fn serve_after_failures(
    failures: usize,
    body: &'static str,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind http stub");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let mut requests = Vec::with_capacity(failures + 1);
        for response_index in 0..=failures {
            let (mut stream, _) = listener.accept().expect("accept request");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set read timeout");
            let mut request = Vec::new();
            let mut buf = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buf).expect("read request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            requests.push(String::from_utf8_lossy(&request).into_owned());

            let (status, response_body) = if response_index < failures {
                ("500 Internal Server Error", "")
            } else {
                ("200 OK", body)
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response_body}",
                response_body.len(),
            );
            stream
                .write_all(response.as_bytes())
                .expect("write response");
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn silent_pi_account_rechecks_a_provider_append_only_after_the_provisional_floor() {
    use rimz::agents::account::AccountsCache;
    use std::io::Write as _;

    let env = Env::new();
    let key = rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("pi"));
    let pi_home = env.home_root.join(".pi/agent");
    let sessions = pi_home.join("sessions/--home-project--");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        pi_home.join("auth.json"),
        r#"{
        "anthropic": {"type": "api_key", "key": "private-key"},
        "openai": {"type": "oauth", "access": "private-token", "expires": 4102444800000}
    }"#,
    )
    .unwrap();
    let session = sessions.join("silent.jsonl");
    std::fs::write(&session, "{\"type\":\"session\"}\n").unwrap();
    let bin_dir = env.home_root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let pi = bin_dir.join("pi");
    std::fs::write(&pi, "#!/bin/sh\nprintf '%s\\n' '1.4.0'\n").unwrap();
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
    let show = || -> Value {
        let output = env
            .rimz()
            .args(["accounts", "show", "pi", "--json"])
            .env("PATH", path_with_front(&bin_dir))
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reports: Value = serde_json::from_slice(&output.stdout).unwrap();
        reports
            .as_array()
            .unwrap()
            .iter()
            .find(|report| report["kind"] == "pi")
            .unwrap()
            .clone()
    };
    // Pi history earns the login a panel, the one place API credits could land.
    let history = rimz::agents::spending::SpendWindow {
        usd: 3.0,
        sessions: 1,
        ..Default::default()
    };
    let mut spending = rimz::agents::spending::ProviderSpendingCache {
        refreshed_at_ms: rimz::utils::time::unix_now_ms(),
        ..Default::default()
    };
    spending.spending.by_login.insert(
        key.clone(),
        rimz::agents::spending::SpendTally {
            month: history.clone(),
            year: history,
            ..Default::default()
        },
    );
    assert!(rimz::agents::spending::write_provider_spending_cache(
        &env.runtime_paths().shared_provider_spending_path(),
        &spending
    ));
    let first = show();
    let mut cache: AccountsCache =
        serde_json::from_value(read_json(env.runtime_paths().shared_accounts_path())).unwrap();
    cache.logins.get_mut(&key).unwrap().probed_at_ms = rimz::utils::time::unix_now_ms();
    env.publish_accounts(&cache);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&session)
        .unwrap()
        .write_all(b"{\"type\":\"model_change\",\"provider\":\"anthropic\"}\n")
        .unwrap();
    let immediate = show();
    let mut cache: AccountsCache =
        serde_json::from_value(read_json(env.runtime_paths().shared_accounts_path())).unwrap();
    let record = cache.logins.get_mut(&key).unwrap();
    let stamp = record.inputs_stamp;
    record.probed_at_ms = rimz::utils::time::unix_now_ms() - 10_001;
    env.publish_accounts(&cache);
    let retried = show();
    assert_eq!(
        [&first, &immediate].map(|report| report["extra_credits"].clone()),
        [Value::Null, Value::Null],
        "an undecided login shows no API credits"
    );
    // A missing key also reads as null, so the decided API-key answer must carry credits:
    // otherwise the seeded spend made no panel and the checks above prove nothing.
    assert!(
        !retried["extra_credits"].is_null(),
        "a decided API-key login shows API credits: {retried}"
    );
    let outcomes: Vec<_> = [first, immediate, retried]
        .into_iter()
        .map(|report| (report["plan"].clone(), report["metered"].clone()))
        .collect();
    assert_eq!(
        outcomes,
        [
            (Value::Null, Value::Null),
            (Value::Null, Value::Null),
            (
                Value::String("Anthropic API Key".into()),
                Value::Bool(false)
            )
        ]
    );
    let cache: AccountsCache =
        serde_json::from_value(read_json(env.runtime_paths().shared_accounts_path())).unwrap();
    let record = &cache.logins[&key];
    assert_eq!(
        record.inputs_stamp, stamp,
        "only the provisional arm made this due"
    );
    assert!(!record.account.as_ref().unwrap().provisional);
}

#[test]
fn new_pi_session_on_another_provider_moves_the_account_record_and_panel_windows() {
    use rimz::agents::account::{AccountsCache, RateLimitCacheEntry, RateLimitsCache};
    use rimz::agents::context::{ProviderAccountScope, WindowSource};
    use rimz::agents::{AgentRateLimits, RateLimitWindow};

    let env = Env::new();
    let pi_key = rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("pi"));
    let pi_home = env.home_root.join(".pi/agent");
    let cwd = pi_home.join("sessions/--home-project--");
    std::fs::create_dir_all(&cwd).expect("mkdir pi sessions");
    // Key order puts `anthropic` first, so a probe that misses the new
    // session's provider records `anthropic`.
    std::fs::write(
        pi_home.join("auth.json"),
        r#"{
            "anthropic": {"type": "oauth", "access": "a", "refresh": "ra", "expires": 4102444800000},
            "openai": {"type": "oauth", "access": "o", "refresh": "ro", "expires": 4102444800000},
            "openai-codex": {"type": "oauth", "access": "c", "refresh": "rc", "expires": 4102444800000, "accountId": "codex-acct"}
        }"#,
    )
    .expect("write pi auth");
    let old_session =
        cwd.join("2026-10-25T03-00-00-000Z_00000000-0000-4000-8000-000000000001.jsonl");
    std::fs::write(
        &old_session,
        concat!(
            r#"{"type":"session","version":3,"id":"00000000-0000-4000-8000-000000000001"}"#,
            "\n",
            r#"{"type":"model_change","provider":"openai","modelId":"gpt-5"}"#,
            "\n",
            r#"{"type":"message","message":{"role":"assistant","provider":"openai","model":"gpt-5"}}"#,
            "\n",
        ),
    )
    .expect("write old pi session");
    let an_hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    for path in [&old_session, &cwd] {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(an_hour_ago)
            .unwrap();
    }
    let bin_dir = env.home_root.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir fake bin");
    let pi = bin_dir.join("pi");
    std::fs::write(&pi, "#!/bin/sh\nprintf '%s\\n' '1.4.0'\n").expect("write fake pi");
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).expect("chmod fake pi");
    let panes = env.write_pane_fixture(&[]);
    let snapshot = || {
        let output = env
            .rimz()
            .args([
                "sidebar",
                "snapshot",
                "--workspace-id",
                env.workspace_id.as_str(),
                "--mux",
                "tmux",
                "--session-name",
                "rimz-test",
                "--json",
            ])
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
            .env("PATH", path_with_front(&bin_dir))
            .bounded_output()
            .expect("producing sidebar snapshot");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).expect("snapshot json")
    };
    let accounts = || -> AccountsCache {
        serde_json::from_value(read_json(env.runtime_paths().shared_accounts_path()))
            .expect("accounts cache")
    };

    snapshot();
    let mut cache = accounts();
    let record = cache.logins.get_mut(&pi_key).expect("pi record");
    let account = record.account.as_ref().expect("pi account");
    assert_eq!(account.sub_provider.as_deref(), Some("openai"));
    assert!(account.scope.is_kind_wide(), "{account:?}");
    assert!(record.inputs_stamp.is_some(), "the probe stores its stamp");
    // Inside the 10-minute TTL and past the retry floor.
    record.probed_at_ms -= 60_000;
    env.publish_accounts(&cache);

    let user_session =
        cwd.join("2026-10-25T04-04-42-704Z_00000000-0000-4000-8000-000000000002.jsonl");
    std::fs::write(
        &user_session,
        concat!(
            r#"{"type":"session","version":3,"id":"00000000-0000-4000-8000-000000000002"}"#,
            "\n",
            r#"{"type":"model_change","provider":"openai-codex","modelId":"gpt-5.3-codex"}"#,
            "\n",
            r#"{"type":"message","message":{"role":"user","content":"hello"}}"#,
            "\n",
        ),
    )
    .expect("write new pi session");
    // Keep both new-file triggers distinct even with coarse filesystem timestamps.
    std::fs::File::open(&cwd)
        .unwrap()
        .set_modified(an_hour_ago + Duration::from_secs(1))
        .unwrap();
    let codex_scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let window = |used, duration_mins| RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48)),
        duration_mins: Some(duration_mins),
        observed_at: Some(jiff::Timestamp::now()),
        source: WindowSource::Authoritative,
        ..Default::default()
    };
    env.publish_rate_limits(&RateLimitsCache {
        refreshed_at_ms: rimz::utils::time::unix_now_ms(),
        entries: std::collections::BTreeMap::from([(
            rimz::agents::account::AccountUsageKey::new(pi_key.clone(), codex_scope.clone()),
            RateLimitCacheEntry {
                scope: codex_scope.clone(),
                limits: AgentRateLimits {
                    windows: vec![window(15, 300), window(52, 10_080)],
                },
                ..Default::default()
            },
        )]),
        ..Default::default()
    });

    let produced = snapshot();
    let record = &accounts().logins[&pi_key];
    let account = record.account.as_ref().expect("pi account");
    assert_eq!(account.sub_provider.as_deref(), Some("openai-codex"));
    assert_eq!(account.scope, codex_scope);
    let panel = produced["providers"]
        .as_array()
        .and_then(|panels| panels.iter().find(|panel| panel["kind"] == "pi"))
        .unwrap_or_else(|| panic!("no pi panel: {}", produced["providers"]));
    let windows: Vec<_> = panel["windows"]
        .as_array()
        .unwrap_or_else(|| panic!("pi panel has no windows: {panel}"))
        .iter()
        .map(|window| {
            (
                window["used_percentage"].as_u64(),
                window["duration_mins"].as_u64(),
            )
        })
        .collect();
    assert_eq!(
        windows,
        vec![(Some(15), Some(300)), (Some(52), Some(10_080))],
        "{panel}"
    );

    let mut cache = accounts();
    let record = cache.logins.get_mut(&pi_key).expect("pi record");
    let parent_stamp = record.inputs_stamp;
    record.probed_at_ms -= 60_000;
    let previous_probe = record.probed_at_ms;
    env.publish_accounts(&cache);
    // Newer than the old session and older than the child, whatever the
    // filesystem's timestamp granularity.
    std::fs::File::open(&user_session)
        .unwrap()
        .set_modified(an_hour_ago + Duration::from_secs(60))
        .unwrap();
    let child_header = serde_json::json!({
        "type": "session",
        "version": 3,
        "id": "00000000-0000-4000-8000-000000000003",
        "parentSession": user_session
    });
    std::fs::write(
        cwd.join("2026-10-25T05-00-00-000Z_00000000-0000-4000-8000-000000000003.jsonl"),
        format!(
            "{child_header}\n{}\n",
            r#"{"type":"message","message":{"role":"assistant","provider":"anthropic"}}"#
        ),
    )
    .expect("write tintinweb pi child");

    snapshot();
    let record = &accounts().logins[&pi_key];
    assert_ne!(
        record.inputs_stamp, parent_stamp,
        "the child moves the stamp"
    );
    assert!(record.probed_at_ms > previous_probe, "the probe ran again");
    let account = record.account.as_ref().expect("pi account");
    assert_eq!(account.sub_provider.as_deref(), Some("openai-codex"));
    assert_eq!(account.scope, codex_scope);
}

fn read_json(path: std::path::PathBuf) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("read json")).expect("parse json")
}

fn write_claude_credentials(claude_home: &std::path::Path, refresh_token: &str) {
    std::fs::write(
        claude_home.join(".credentials.json"),
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": format!("access-{refresh_token}"),
                "refreshToken": refresh_token,
                "expiresAt": 4102444800000_u64,
                "scopes": ["user:profile"]
            }
        })
        .to_string(),
    )
    .expect("write claude credentials");
}

fn write_fake_claude(bin_dir: &std::path::Path) {
    std::fs::create_dir_all(bin_dir).expect("mkdir fake bin");
    let claude = bin_dir.join("claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\n\
         if [ \"${1:-}\" = \"auth\" ] && [ \"${2:-}\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"subscriptionType\":\"max\"}'\n\
           exit 0\n\
         fi\n\
         if [ \"${1:-}\" = \"--version\" ]; then\n\
           printf '%s\\n' '2.1.173 (Claude Code)'\n\
           exit 0\n\
         fi\n\
         exit 1\n",
    )
    .expect("write fake claude");
    let mut permissions = std::fs::metadata(&claude).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&claude, permissions).expect("chmod fake claude");
}

fn claude_statusline(session_id: &str, five_hour: u8, seven_day: u8) -> String {
    serde_json::json!({
        "session_id": session_id,
        "model": { "id": "claude-opus-4-6", "display_name": "Opus" },
        "version": "2.1.173",
        "rate_limits": {
            "five_hour": { "used_percentage": five_hour, "resets_at": 4102444800_u64 },
            "seven_day": { "used_percentage": seven_day, "resets_at": 4102444800_u64 }
        }
    })
    .to_string()
}

fn run_sidebar_snapshot(
    env: &Env,
    project_root: &std::path::Path,
    workspace_id: &str,
    bin_dir: &std::path::Path,
    panes: &std::path::Path,
    oauth_origin: Option<&str>,
) {
    let mut command = env.rimz();
    command
        .args([
            "sidebar",
            "snapshot",
            "--workspace-id",
            workspace_id,
            "--mux",
            "tmux",
            "--session-name",
            "rimz-test",
            "--json",
        ])
        .current_dir(project_root)
        .env("RIMZ_TEST_PANE_LIST", panes)
        .env("PATH", path_with_front(bin_dir));
    if let Some(origin) = oauth_origin {
        command.env(
            "RIMZ_CLAUDE_OAUTH_USAGE_URL",
            format!("{origin}/api/oauth/usage"),
        );
    }
    let output = command.bounded_output().expect("rimz sidebar snapshot");
    assert!(
        output.status.success(),
        "sidebar snapshot stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
