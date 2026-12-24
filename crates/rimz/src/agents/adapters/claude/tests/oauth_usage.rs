use super::*;
use crate::agents::credits::AccountUsageReportable;

#[test]
fn profile_plan_is_strict_bound_and_requires_a_well_formed_identity() {
    use crate::agents::capabilities::AccountProfileProbe::{Answered, Failed};
    let owner = super::super::account::profile_fingerprint(
        "work@example.test",
        "00000000-0000-0000-0000-000000000001",
    )
    .unwrap_or_default();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (family, tier, plan) in [
        ("claude_pro", None, Some("pro")),
        ("claude_pro", Some("default_claude_ai"), Some("pro")),
        ("claude_max", Some("default_claude_max_5x"), Some("max_5x")),
        (
            "claude_max",
            Some("default_claude_max_20x"),
            Some("max_20x"),
        ),
        ("claude_max", None, None),
        ("claude_max", Some("default_claude_ai"), None),
        ("claude_team", Some("default_claude_max_20x"), None),
        ("claude_enterprise", None, None),
        ("future", None, None),
    ] {
        let body = serde_json::json!({
            "account":{"email":"WORK@example.test"},
            "organization":{
                "uuid":"00000000-0000-0000-0000-000000000001",
                "organization_type":family,"rate_limit_tier":tier
            },
            "subscription_status":"inactive","has_claude_pro":false,
        });
        actual.push(parse_profile_plan(&body.to_string(), &owner));
        expected.push(Answered {
            plan: plan.map(str::to_owned),
            display_name: None,
        });
    }
    for (body, result) in [
        (
            r#"{"account":{"email":"other@example.test"},
                "organization":{"uuid":"00000000-0000-0000-0000-000000000001",
                "organization_type":"claude_pro"}}"#,
            Answered {
                plan: None,
                display_name: None,
            },
        ),
        (
            r#"{"organization":{"uuid":"00000000-0000-0000-0000-000000000001",
                "organization_type":"claude_pro"}}"#,
            Failed,
        ),
        (
            r#"{"account":{"email":" "},
                "organization":{"uuid":"00000000-0000-0000-0000-000000000001"}}"#,
            Failed,
        ),
        (
            r#"{"account":{"email":"work@example.test"},"organization":{"uuid":""}}"#,
            Failed,
        ),
        ("not json", Failed),
    ] {
        actual.push(parse_profile_plan(body, &owner));
        expected.push(result);
    }
    assert_eq!(actual, expected);
}

#[test]
fn profile_plan_falls_back_to_the_team_seat_tier() {
    use crate::agents::capabilities::AccountProfileProbe::Answered;
    let owner = super::super::account::profile_fingerprint("work@example.test", "org").unwrap();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (family, tier, seat, plan) in [
        (
            "claude_team",
            None,
            Some("team_standard"),
            Some("team_standard"),
        ),
        (
            "claude_team",
            Some("default_claude_ai"),
            Some("team_premium"),
            Some("team_premium"),
        ),
        (
            "claude_max",
            Some("default_claude_max_20x"),
            Some("team_standard"),
            Some("max_20x"),
        ),
        ("claude_pro", None, Some("team_premium"), Some("pro")),
        (
            "claude_max",
            Some("default_claude_ai"),
            Some("team_standard"),
            None,
        ),
        ("claude_enterprise", None, Some("team_standard"), None),
        ("claude_team", None, None, None),
        ("claude_team", None, Some(""), None),
        ("claude_team", None, Some(" \t\n "), None),
    ] {
        let body = serde_json::json!({
            "account": {"email": "work@example.test"},
            "organization": {
                "uuid": "org", "organization_type": family, "rate_limit_tier": tier,
                "seat_tier": seat
            }
        });
        actual.push(parse_profile_plan(&body.to_string(), &owner));
        expected.push(Answered {
            plan: plan.map(str::to_owned),
            display_name: None,
        });
    }
    assert_eq!(actual, expected);
}

#[test]
fn profile_plan_names_are_cleaned_bound_and_independent_of_tier_recognition() {
    use crate::agents::capabilities::AccountProfileProbe::Answered;
    let owner = super::super::account::profile_fingerprint("work@example.test", "org").unwrap();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (family, tier, name, email, org, plan, plan_name) in [
        (
            "claude_max",
            "default_claude_max_20x",
            Some("Ultra"),
            "work@example.test",
            "org",
            Some("max_20x"),
            Some("Ultra"),
        ),
        (
            "claude_max",
            "default_claude_max_5x",
            Some("Max"),
            "work@example.test",
            "org",
            Some("max_5x"),
            Some("Max"),
        ),
        (
            "claude_pro",
            "default_claude_ai",
            Some("Pro"),
            "work@example.test",
            "org",
            Some("pro"),
            Some("Pro"),
        ),
        (
            "future",
            "future_tier",
            Some("Next"),
            "work@example.test",
            "org",
            None,
            Some("Next"),
        ),
        (
            "claude_max",
            "default_claude_max_20x",
            Some(" \tUl\u{7}tra\n  plan "),
            "work@example.test",
            "org",
            Some("max_20x"),
            Some("Ultra plan"),
        ),
        (
            "claude_max",
            "default_claude_max_20x",
            None,
            "work@example.test",
            "org",
            Some("max_20x"),
            None,
        ),
        (
            "claude_max",
            "default_claude_max_20x",
            Some(""),
            "work@example.test",
            "org",
            Some("max_20x"),
            None,
        ),
        (
            "claude_max",
            "default_claude_max_20x",
            Some(" \t\n "),
            "work@example.test",
            "org",
            Some("max_20x"),
            None,
        ),
        (
            "claude_max",
            "default_claude_max_20x",
            Some("Ultra"),
            "other@example.test",
            "org",
            None,
            None,
        ),
        (
            "claude_max",
            "default_claude_max_20x",
            Some("Ultra"),
            "work@example.test",
            "other",
            None,
            None,
        ),
    ] {
        let body = serde_json::json!({
            "account": {"email": email},
            "organization": {
                "uuid": org, "organization_type": family, "rate_limit_tier": tier,
                "plan_display_name": name, "plan_display_label": "Not the name plan"
            }
        });
        actual.push(parse_profile_plan(&body.to_string(), &owner));
        expected.push(Answered {
            plan: plan.map(str::to_owned),
            display_name: plan_name.map(str::to_owned),
        });
    }
    assert_eq!(actual, expected);
}

#[test]
fn max_tier_metadata_needs_no_valid_token_but_rejects_contradictions() {
    for tier in ["default_claude_max_5x", "default_claude_max_20x"] {
        for subscription in [None, Some("max")] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "claudeAiOauth": {
                    "subscriptionType": subscription,
                    "rateLimitTier": tier,
                    "expiresAt": 0,
                    "scopes": []
                }
            }))
            .unwrap();
            assert_eq!(parse_max_rate_limit_tier(&bytes).as_deref(), Some(tier));
        }
    }
    for bytes in [
        &b"not json"[..],
        b"{}",
        br#"{"claudeAiOauth":null}"#,
        br#"{"claudeAiOauth":{}}"#,
        br#"{"claudeAiOauth":{"rateLimitTier":42}}"#,
        br#"{"claudeAiOauth":{"subscriptionType":"pro","rateLimitTier":"default_claude_max_20x"}}"#,
        br#"{"claudeAiOauth":{"subscriptionType":"team","rateLimitTier":"default_claude_max_5x"}}"#,
    ] {
        assert_eq!(parse_max_rate_limit_tier(bytes), None, "{bytes:?}");
    }
}

#[test]
fn organization_usage_rejection_is_not_a_credentials_fault() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let live = r#"{"type":"error","error":{"type":"permission_error","message":"sentinel-private","details":{"error_visibility":"user_facing","error_code":"oauth_not_allowed_for_organization"}},"request_id":"req_011CftCyme1gpEBrCRE6WEtu"}"#;
    for (status, body, expected) in [
        (403, live, "NotEntitled"),
        (403, "", "NoCredentials"),
        (
            403,
            r#"{"error":{"details":{"error_code":"unrelated"}}}"#,
            "NoCredentials",
        ),
        (
            403,
            r#"{"error":{"code":"oauth_not_allowed_for_organization"}}"#,
            "NoCredentials",
        ),
        (
            403,
            r#"{"error":{"message":"oauth_not_allowed_for_organization"}}"#,
            "NoCredentials",
        ),
        (401, live, "NoCredentials"),
        (500, "", "Failed"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/usage", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..if status == 500 { 3 } else { 1 } {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                assert!(stream.read(&mut request).unwrap() > 0);
                write!(stream, "HTTP/1.1 {status} Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let error = http_get(&url, "sentinel-token").unwrap_err();
        assert!(!error.to_string().contains("sentinel-private"));
        assert!(!format!("{error:?}").contains("sentinel-token"));
        let probe = crate::agents::credits::map_account_usage_probe::<ClaudeOauthUsageErr>(
            Err(error),
            Default::default(),
            "claude",
        );
        server.join().unwrap();
        assert!(
            format!("{probe:?}").starts_with(expected),
            "{status}: {probe:?}"
        );
    }
}

#[test]
fn usage_credentials_and_birth_key_share_one_secret_choice() {
    for (refresh, kind, secret) in [
        (Some(" refresh "), "refresh-token", "refresh"),
        (None, "access-token", "access"),
        (Some("   "), "access-token", "access"),
    ] {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "claudeAiOauth": {
                "accessToken": " access ",
                "refreshToken": refresh,
                "expiresAt": 4102444800000_i64,
                "scopes": ["user:profile"]
            }
        }))
        .unwrap();
        let expected = hashed_pair(ACCOUNT_KEY_DOMAIN, kind, secret);
        assert_eq!(parse_credentials(&bytes).unwrap().account_key, expected);
        assert_eq!(parse_account_key(&bytes).unwrap(), expected);
    }
}

#[test]
fn user_agent_without_a_supplied_version_keeps_the_cli_product_shape() {
    assert_eq!(
        user_agent(None),
        user_agent(Some(USER_AGENT_FALLBACK_VERSION))
    );
    assert_eq!(
        user_agent(Some("2.2.0")),
        "claude-cli/2.2.0 (external, cli)"
    );
}

#[test]
fn named_login_env_reads_account_credentials_under_the_named_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let named = temp.path().join("named");
    std::fs::create_dir_all(&named).unwrap();
    let home_env = BTreeMap::from([("HOME".to_owned(), home.to_string_lossy().into_owned())]);
    let login_env = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
        named.clone(),
    )
    .unwrap()
    .env(&home_env);
    let path = named.join(".credentials.json");
    std::fs::write(&path, "{}").unwrap();
    let stamp = file_mtime_ms(&path).unwrap();
    assert_eq!(credentials_stamp(&login_env), Some(stamp));
    assert_eq!(credentials_stamp(&home_env), None);
    assert_eq!(credentials_path(&login_env).as_ref(), Some(&path));

    let native = home.join(".claude");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::write(
        native.join(".credentials.json"),
        r#"{"claudeAiOauth":{"rateLimitTier":"default_claude_max_5x"}}"#,
    )
    .unwrap();
    std::fs::write(
        &path,
        r#"{"claudeAiOauth":{"rateLimitTier":"default_claude_max_20x"}}"#,
    )
    .unwrap();
    let read_tier = |env: &BTreeMap<String, String>| {
        read_credentials_bytes(env)
            .ok()
            .and_then(|bytes| parse_max_rate_limit_tier(&bytes))
    };
    assert_eq!(
        read_tier(&login_env).as_deref(),
        Some("default_claude_max_20x")
    );
    assert_eq!(
        read_tier(&home_env).as_deref(),
        Some("default_claude_max_5x")
    );
    std::fs::write(&path, "not json").unwrap();
    assert_eq!(read_tier(&login_env), None);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(read_tier(&login_env), None);
    std::fs::create_dir(&path).unwrap();
    assert_eq!(read_tier(&login_env), None);
}

#[test]
fn reportable_classifier_treats_unauthorized_as_settled_auth() {
    assert!(
        !ClaudeOauthUsageErr::Http {
            kind: HttpErrKind::Status(401),
            host: OFFICIAL_HOST.to_owned(),
        }
        .fault()
        .eq(&AccountUsageFault::Transient)
    );
    assert!(
        !ClaudeOauthUsageErr::Http {
            kind: HttpErrKind::Status(403),
            host: OFFICIAL_HOST.to_owned(),
        }
        .fault()
        .eq(&AccountUsageFault::Transient)
    );
}

#[test]
fn usage_url_override_accepts_only_official_or_loopback_hosts() {
    let default = format!("{DEFAULT_USAGE_URL}?cedar_ember=1");
    assert_eq!(resolve_usage_url(None).unwrap(), default);
    assert_eq!(resolve_usage_url(Some("")).unwrap(), default);
    for url in [
        "https://api.anthropic.com/api/oauth/usage",
        "http://127.0.0.1:8080/api/oauth/usage",
    ] {
        assert_eq!(
            resolve_usage_url(Some(url)).unwrap(),
            format!("{url}?cedar_ember=1")
        );
    }
    assert_eq!(
        resolve_usage_url(Some("http://127.0.0.1:8080/api/oauth/usage?x=1")).unwrap(),
        "http://127.0.0.1:8080/api/oauth/usage?x=1&cedar_ember=1"
    );

    let url = "https://evil.example/private/path";
    let error = resolve_usage_url(Some(url)).unwrap_err();
    assert!(matches!(
        error,
        ClaudeOauthUsageErr::UntrustedUsageUrl { .. }
    ));
    assert!(!error.fault().eq(&AccountUsageFault::Transient));
    let display = error.to_string();
    assert!(display.contains("evil.example"));
    assert!(!display.contains("/private/path"));
}

#[test]
fn redemption_endpoints_use_only_the_trusted_usage_origin() {
    let usage = "http://127.0.0.1:8080/custom/usage?x=1#fragment";
    assert_eq!(
        endpoint_url(usage, &["api", "oauth", "profile"]).unwrap(),
        "http://127.0.0.1:8080/api/oauth/profile"
    );
    assert_eq!(
        endpoint_url(
            usage,
            &["api", "organizations", "org/uuid", "reset_rate_limits"]
        )
        .unwrap(),
        "http://127.0.0.1:8080/api/organizations/org%2Fuuid/reset_rate_limits"
    );
    assert!(endpoint_url("https://evil.example/usage", &["api", "oauth", "profile"]).is_err());
}

#[test]
fn redemption_holds_follow_the_provider_selected_grant_and_precedence() {
    use crate::agents::account::RedemptionCode::{Cooldown, NoCredit};
    let now: Timestamp = "2026-09-26T12:00:00Z".parse().unwrap();
    let base = serde_json::json!({"cedar_ember": {
        "eligible": true, "at_limit": false, "next_grant_id": "selected",
        "grants": [
            {"id": "other", "resets_left": 9, "usable_now": true},
            {"id": "selected", "resets_left": 1, "usable_now": true,
             "starts_at": "2026-09-25T12:00:00Z", "ends_at": "2026-09-27T12:00:00Z"}
        ]
    }});
    for (pointer, value, code, reason) in [
        (
            "/cedar_ember",
            serde_json::Value::Null,
            NoCredit,
            "not eligible",
        ),
        (
            "/cedar_ember/eligible",
            false.into(),
            NoCredit,
            "not eligible",
        ),
        (
            "/cedar_ember/cooldown_until",
            "2026-09-27T12:00:00Z".into(),
            Cooldown,
            "cooldown until",
        ),
        (
            "/cedar_ember/next_grant_id",
            serde_json::Value::Null,
            NoCredit,
            "no grant selected",
        ),
        (
            "/cedar_ember/next_grant_id",
            "missing".into(),
            NoCredit,
            "no grant selected",
        ),
        (
            "/cedar_ember/grants/1/paused",
            true.into(),
            NoCredit,
            "paused",
        ),
        (
            "/cedar_ember/grants/1/resets_left",
            0.into(),
            NoCredit,
            "no resets left",
        ),
        (
            "/cedar_ember/grants/1/starts_at",
            "2026-09-27T12:00:00Z".into(),
            NoCredit,
            "not started",
        ),
        (
            "/cedar_ember/grants/1/ends_at",
            "2026-09-25T12:00:00Z".into(),
            NoCredit,
            "expired",
        ),
        (
            "/cedar_ember/grants/1/usable_now",
            false.into(),
            NoCredit,
            "not usable now",
        ),
    ] {
        let mut body = base.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        body.pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(field.to_owned(), value);
        let cached = parse_usage_response(&body.to_string())
            .unwrap()
            .reset_credits
            .unwrap();
        assert!(cached.refusal(false, now).is_some(), "cached {pointer}");
        let usage: UsageWire = serde_json::from_value(body).unwrap();
        let hold = redemption_hold(&usage, now).expect(pointer);
        assert_eq!(hold.code, code, "{pointer}");
        assert!(hold.reason.contains(reason), "{pointer}: {}", hold.reason);
    }
    let mut body = base.clone();
    body["cedar_ember"]["grants"][1]["usable_now"] = false.into();
    body["cedar_ember"]["grants"][1]["use_requires_limit"] = true.into();
    let usage: UsageWire = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(
        redemption_hold(&usage, now).unwrap().reason,
        "usable only while at the limit"
    );
    let cached = parse_usage_response(&body.to_string())
        .unwrap()
        .reset_credits
        .unwrap();
    assert_eq!(
        cached.refusal(false, now),
        Some(crate::agents::credits::RedeemRefusal::LimitOnly)
    );
    assert_eq!(
        cached.refusal(true, now),
        Some(crate::agents::credits::RedeemRefusal::NotUsable),
        "a stale usable flag still refuses at the limit"
    );
    body["cedar_ember"]["eligible"] = false.into();
    body["cedar_ember"]["ineligible_reason"] = "surface".into();
    body["cedar_ember"]["cooldown_until"] = "2026-09-27T12:00:00Z".into();
    let usage: UsageWire = serde_json::from_value(body).unwrap();
    let hold = redemption_hold(&usage, now).unwrap();
    assert_eq!(hold.code, NoCredit);
    assert!(hold.reason.contains("surface"));
    let mut body = base;
    body["cedar_ember"]["cooldown_until"] = "2026-09-25T12:00:00Z".into();
    let cached = parse_usage_response(&body.to_string())
        .unwrap()
        .reset_credits
        .unwrap();
    assert_eq!(
        cached.refusal(false, now),
        None,
        "the cache accepts as the provider does"
    );
    let usage: UsageWire = serde_json::from_value(body).unwrap();
    assert!(redemption_hold(&usage, now).is_none());
}

#[test]
fn reset_credits_keep_the_selected_grant_cooldown_and_usability() {
    let usage = parse_usage_response(
        r#"{"cedar_ember":{"eligible":true,"at_limit":false,"next_grant_id":"b",
            "cooldown_until":"2026-09-26T13:00:00Z","grants":[
            {"id":"a","resets_left":1,"usable_now":true,"clears":["five_hour"]},
            {"id":"b","resets_left":2,"usable_now":false,"use_requires_limit":true,
             "ends_at":"2026-10-01T00:00:00Z","clears":["seven_day"]}
        ]}}"#,
    )
    .unwrap();
    let credits = usage.reset_credits.unwrap();
    let cooldown = "2026-09-26T13:00:00Z".parse::<Timestamp>().unwrap();
    assert_eq!(
        credits.grants,
        vec![
            crate::agents::ResetGrant {
                count: 2,
                expiry: Some("2026-10-01T00:00:00Z".parse().unwrap()),
                clears: vec!["seven_day".to_owned()],
                selected: true,
                cooldown_until: Some(cooldown),
                use_requires_limit: true,
                ..Default::default()
            },
            crate::agents::ResetGrant {
                count: 1,
                clears: vec!["five_hour".to_owned()],
                usable_now: true,
                ..Default::default()
            },
        ]
    );
    let selected = &credits.grants[0];
    assert!(selected.clears_window(10_080) && !selected.clears_window(300));
    let now = "2026-09-26T12:00:00Z".parse::<Timestamp>().unwrap();
    assert_eq!(
        credits.refusal(true, now),
        Some(crate::agents::credits::RedeemRefusal::Cooldown(cooldown))
    );
}

#[test]
fn credentials_parse_token_expiry_and_scope() {
    let credentials = parse_credentials(
        br#"{
            "claudeAiOauth": {
                "accessToken": "tok_123",
                "expiresAt": 4102444800000,
                "scopes": ["user:profile"]
            }
        }"#,
    )
    .unwrap();
    assert_eq!(credentials.access_token, "tok_123");
    assert_eq!(credentials.account_key.len(), 64);

    assert!(matches!(
        parse_credentials(
            br#"{
                "claudeAiOauth": {
                    "accessToken": "tok_123",
                    "expiresAt": 1,
                    "scopes": ["user:profile"]
                }
            }"#,
        ),
        Err(ClaudeOauthUsageErr::TokenExpired)
    ));
    assert!(matches!(
        parse_credentials(
            br#"{
                "claudeAiOauth": {
                    "accessToken": "tok_123",
                    "expiresAt": 4102444800000,
                    "scopes": ["other"]
                }
            }"#,
        ),
        Err(ClaudeOauthUsageErr::MissingScope)
    ));
    assert!(matches!(
        parse_credentials(
            br#"{
                "claudeAiOauth": {
                    "accessToken": "tok_123",
                    "scopes": ["user:profile"]
                }
            }"#,
        ),
        Err(ClaudeOauthUsageErr::TokenExpired)
    ));
}

#[test]
fn account_key_prefers_refresh_token_and_never_contains_credentials() {
    fn credentials(access: &str, refresh: Option<&str>) -> ClaudeOauthCredentials {
        let refresh = refresh
            .map(|token| format!(r#", "refreshToken": "{token}""#))
            .unwrap_or_default();
        parse_credentials(
            format!(
                r#"{{
                    "claudeAiOauth": {{
                        "accessToken": "{access}"{refresh},
                        "expiresAt": 4102444800000,
                        "scopes": ["user:profile"]
                    }}
                }}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    let first = credentials("access-one", Some("refresh-one"));
    let rotated = credentials("access-two", Some("refresh-one"));
    let switched = credentials("access-two", Some("refresh-two"));
    let access_only = credentials("access-only", None);

    assert_eq!(first.account_key, rotated.account_key);
    assert_ne!(first.account_key, switched.account_key);
    assert_eq!(
        access_only.account_key,
        hashed_pair(ACCOUNT_KEY_DOMAIN, "access-token", "access-only")
    );
    for secret in ["access-one", "access-two", "refresh-one", "refresh-two"] {
        assert!(!first.account_key.contains(secret));
        assert!(!switched.account_key.contains(secret));
    }
}

#[test]
fn birth_account_key_ignores_usage_eligibility_and_matches_valid_credentials() {
    let expired = br#"{
        "claudeAiOauth": {
            "accessToken": "expired-access",
            "refreshToken": "stable-refresh",
            "expiresAt": 1,
            "scopes": ["other"]
        }
    }"#;
    assert!(matches!(
        parse_credentials(expired),
        Err(ClaudeOauthUsageErr::MissingScope)
    ));
    let expired_key = parse_account_key(expired).expect("birth key");

    let valid = br#"{
        "claudeAiOauth": {
            "accessToken": "rotated-access",
            "refreshToken": "stable-refresh",
            "expiresAt": 4102444800000,
            "scopes": ["user:profile"]
        }
    }"#;
    let credentials = parse_credentials(valid).expect("usage credentials");
    assert_eq!(expired_key, credentials.account_key);
    assert_eq!(expired_key, parse_account_key(valid).expect("valid key"));
    for secret in ["expired-access", "rotated-access", "stable-refresh"] {
        assert!(!expired_key.contains(secret));
    }
}

#[test]
fn usage_response_maps_windows_and_extra_usage() {
    let usage = parse_usage_response(
        r#"{
            "five_hour": {
                "utilization": 1.0,
                "resets_at": "2026-09-21T14:13:20Z"
            },
            "seven_day": {
                "utilization": 37.0,
                "resets_at": "2026-09-27T09:06:40Z"
            },
            "limits": [
                {"kind": "session", "percent": 1, "resets_at": "2026-09-21T14:13:20Z"},
                {"kind": "weekly_all", "percent": 37, "resets_at": "2026-09-27T09:06:40Z"},
                {
                    "kind": "weekly_scoped", "group": "weekly", "percent": 58,
                    "resets_at": "2026-09-27T09:06:40Z", "severity": "normal", "is_active": true,
                    "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}
                },
                {"kind": "weekly_scoped", "percent": 58, "scope": null},
                {"kind": "weekly_scoped", "percent": 58, "scope": {"model": {"id": null}}},
                {"kind": "weekly_scoped", "percent": 58, "scope": {"model": {"display_name": "  "}}}
            ],
            "extra_usage": {
                "is_enabled": true,
                "used_credits": 725,
                "monthly_limit": 5000
            }
        }"#,
    )
    .unwrap();
    let windows = usage.rate_limits.expect("windows");
    assert_eq!(windows.windows.len(), 3);
    assert_eq!(
        windows.windows[0].duration_mins,
        Some(WindowSpan::FiveHour.minutes())
    );
    assert_eq!(windows.windows[0].used_percentage, Some(1));
    assert_eq!(
        windows.windows[0].resets_at,
        "2026-09-21T14:13:20Z".parse::<Timestamp>().ok()
    );
    assert_eq!(
        windows.windows[1].duration_mins,
        Some(WindowSpan::SevenDay.minutes())
    );
    assert_eq!(windows.windows[1].used_percentage, Some(37));
    let sub_cap = &windows.windows[2];
    assert_eq!(
        sub_cap.key(),
        crate::agents::context::RateLimitWindowKey::Scope("model:fable".to_owned())
    );
    assert_eq!(sub_cap.scope.as_ref().unwrap().label, "Fable");
    assert_eq!(sub_cap.used_percentage, Some(58));
    assert_eq!(sub_cap.duration_mins, Some(10_080));
    assert_eq!(sub_cap.resets_at, windows.windows[1].resets_at);
    assert!(
        windows
            .windows
            .iter()
            .all(|window| window.source.is_authoritative()),
        "the OAuth usage endpoint is the official API — its windows are authoritative"
    );
    assert!(
        windows
            .windows
            .iter()
            .all(|window| window.observed_at.is_none()),
        "the fetch instant is stamped at merge, not in the pure parser"
    );
    assert_eq!(
        usage.extra_credits,
        Some(ExtraCredits::known(Some(7.25), None, Some(50.0)))
    );

    let usage = parse_usage_response(r#"{ "extra_usage": { "is_enabled": false } }"#).unwrap();
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Disabled));
}

#[test]
fn usage_response_lifts_a_null_or_absent_five_hour_before_weekly_windows() {
    let mut body: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/usage-no-five-hour.json")).unwrap();
    for absent in [false, true] {
        if absent {
            body.as_object_mut().unwrap().remove("five_hour");
        }
        let windows = parse_usage_response(&body.to_string())
            .unwrap()
            .rate_limits
            .unwrap()
            .windows;
        assert_eq!(windows.len(), 3, "lifted 5h, 7d, and model sub-cap");
        assert_eq!(
            serde_json::to_value(&windows[0]).unwrap(),
            serde_json::json!({
                "duration_mins": 300, "source": "authoritative", "lifted": true
            })
        );
        assert_eq!(windows[1].duration_mins, Some(10_080));
        assert_eq!(windows[1].used_percentage, Some(99));
        assert_eq!(windows[2].scope.as_ref().unwrap().id, "model:fable");
        assert_eq!(windows[2].used_percentage, Some(1));
    }
}

#[test]
fn usage_response_keeps_present_five_hour_objects_distinct_from_lifted() {
    for (utilization, expected) in [
        (serde_json::json!(0), Some(0)),
        (serde_json::Value::Null, None),
    ] {
        let body = serde_json::json!({
            "five_hour": {"utilization": utilization, "resets_at": null},
            "seven_day": {"utilization": 40, "resets_at": null}
        });
        let windows = parse_usage_response(&body.to_string())
            .unwrap()
            .rate_limits
            .unwrap()
            .windows;
        let five = windows
            .iter()
            .find(|window| window.duration_mins == Some(300));
        assert_eq!(five.and_then(|window| window.used_percentage), expected);
        assert_eq!(five.is_some(), expected.is_some());
        assert!(windows.iter().all(|window| !window.lifted));
    }
}

#[test]
fn usage_response_needs_a_usable_seven_day_to_lift_five_hour() {
    for seven in [
        None,
        Some(serde_json::Value::Null),
        Some(serde_json::json!({
            "utilization": null, "resets_at": null
        })),
    ] {
        let mut body = serde_json::json!({
            "five_hour": null,
            "limits": [{
                "kind": "weekly_scoped", "percent": 40,
                "scope": {"model": {"display_name": "Fable"}}
            }]
        });
        if let Some(seven) = seven {
            body["seven_day"] = seven;
        }
        let windows = parse_usage_response(&body.to_string())
            .unwrap()
            .rate_limits
            .unwrap()
            .windows;
        assert_eq!(windows.len(), 1, "only the model sub-cap remains");
        assert!(windows[0].scope.is_some());
        assert!(!windows[0].lifted);
        body["limits"] = serde_json::json!([]);
        assert!(
            parse_usage_response(&body.to_string())
                .unwrap()
                .rate_limits
                .is_none()
        );
    }
}

#[test]
fn usage_response_active_session_fixture_keeps_real_windows() {
    let windows = parse_usage_response(include_str!("fixtures/usage-active-five-hour.json"))
        .unwrap()
        .rate_limits
        .unwrap()
        .windows;
    assert_eq!(windows.len(), 2, "session rows do not duplicate five_hour");
    assert_eq!(windows[0].duration_mins, Some(300));
    assert_eq!(windows[0].used_percentage, Some(55));
    assert_eq!(windows[1].duration_mins, Some(10_080));
    assert_eq!(windows[1].used_percentage, Some(56));
    assert!(
        windows
            .iter()
            .all(|window| !window.lifted && window.source.is_authoritative())
    );
}

#[test]
fn usage_response_tolerates_verified_full_payload_shape() {
    let usage = parse_usage_response(
        r#"{
            "five_hour": {
                "utilization": 12.5,
                "resets_at": "2026-09-21T14:13:20Z",
                "limit_dollars": null,
                "used_dollars": null,
                "remaining_dollars": null
            },
            "seven_day": {
                "utilization": 7,
                "resets_at": "2026-09-27T09:06:40Z",
                "limit_dollars": null,
                "used_dollars": null,
                "remaining_dollars": null
            },
            "extra_usage": {
                "is_enabled": false,
                "monthly_limit": 0,
                "used_credits": 0.0,
                "utilization": 0,
                "currency": "USD",
                "decimal_places": 2,
                "disabled_reason": "admin_disabled",
                "daily": null,
                "weekly": null
            },
            "limits": [],
            "spend": {},
            "member_dashboard_available": false
        }"#,
    )
    .unwrap();

    let windows = usage.rate_limits.expect("windows");
    assert_eq!(windows.windows.len(), 2);
    assert_eq!(
        windows.windows[0].duration_mins,
        Some(WindowSpan::FiveHour.minutes())
    );
    assert_eq!(windows.windows[0].used_percentage, Some(13));
    assert_eq!(
        windows.windows[1].duration_mins,
        Some(WindowSpan::SevenDay.minutes())
    );
    assert_eq!(windows.windows[1].used_percentage, Some(7));
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Disabled));
}

#[test]
fn model_sub_cap_shares_parent_clamping_omission_and_source() {
    let empty = parse_usage_response(
        r#"{"limits":[{"kind":"weekly_scoped","percent":null,"resets_at":null,"scope":{"model":{"display_name":"Fable"}}}]}"#,
    )
    .unwrap();
    assert!(empty.rate_limits.is_none());

    for utilization in [
        None,
        Some(-1.0),
        Some(0.0),
        Some(58.0),
        Some(99.5),
        Some(100.0),
        Some(101.0),
    ] {
        let body = serde_json::json!({
            "seven_day": { "utilization": utilization, "resets_at": "2026-07-06T12:00:00Z" },
            "limits": [{
                "kind": "weekly_scoped",
                "percent": utilization,
                "resets_at": "2026-07-06T12:00:00Z",
                "scope": { "model": { "display_name": "Fable" } }
            }]
        });
        let windows = parse_usage_response(&body.to_string())
            .unwrap()
            .rate_limits
            .unwrap()
            .windows;
        let parent = &windows[1];
        let sub_cap = &windows[2];
        assert_eq!(sub_cap.used_percentage, parent.used_percentage);
        assert_eq!(sub_cap.resets_at, parent.resets_at);
        assert_eq!(sub_cap.source, parent.source);
        assert!(sub_cap.sub_cap_of(parent));
    }
}

#[test]
fn user_agent_formats_the_claude_cli_product() {
    assert_eq!(
        user_agent(Some(USER_AGENT_FALLBACK_VERSION)),
        "claude-cli/2.1.283 (external, cli)"
    );
}

#[test]
fn eligible_limit_reset_fixture_preserves_usage() {
    let usage = parse_usage_response(include_str!("fixtures/limit-resets-eligible.json")).unwrap();
    let reset = usage.reset_credits.expect("settled reset credits");
    let expiry = "2026-10-22T16:00:00Z".parse::<Timestamp>().unwrap();
    assert_eq!(reset.count, 1);
    assert_eq!(reset.soonest_expiry, Some(expiry));
    assert_eq!(reset.expiries, vec![expiry]);
    assert_eq!(reset.effect, crate::agents::RedeemEffect::KeepsSchedule);
    let windows = usage.rate_limits.unwrap().windows;
    assert_eq!(windows[0].used_percentage, Some(17));
    assert_eq!(windows[1].used_percentage, Some(49));
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Disabled));
}

#[test]
fn successful_usage_settles_missing_ineligible_and_empty_resets() {
    for body in [
        include_str!("fixtures/limit-resets-ineligible.json"),
        "{}",
        r#"{"cedar_ember":{"eligible":true,"grants":[]}}"#,
        r#"{"cedar_ember":{"eligible":false,"grants":[{"resets_left":1}]}}"#,
    ] {
        let reset = parse_usage_response(body)
            .unwrap()
            .reset_credits
            .expect("settled reset credits");
        assert_eq!(reset.count, 0);
        assert_eq!(reset.soonest_expiry, None);
        assert!(reset.expiries.is_empty());
    }
}

#[test]
fn limit_resets_count_paused_grants_and_sort_repeated_expiries() {
    let usage = parse_usage_response(r#"{"cedar_ember":{"eligible":true,"grants":[{"resets_left":2,"ends_at":"2026-10-22T16:00:00Z","paused":true},{"resets_left":1,"ends_at":"2026-10-21T16:00:00Z"}]}}"#).unwrap();
    let reset = usage.reset_credits.expect("settled reset credits");
    let early = "2026-10-21T16:00:00Z".parse::<Timestamp>().unwrap();
    let late = "2026-10-22T16:00:00Z".parse::<Timestamp>().unwrap();
    assert_eq!(reset.count, 3);
    assert_eq!(reset.soonest_expiry, Some(early));
    assert_eq!(reset.expiries, vec![early, late, late]);
}

#[test]
fn limit_resets_without_valid_expiry_still_count() {
    let usage = parse_usage_response(r#"{"cedar_ember":{"eligible":true,"grants":[{"resets_left":1,"ends_at":null},{"resets_left":1,"ends_at":"invalid"},{"resets_left":1}]}}"#).unwrap();
    let reset = usage.reset_credits.expect("settled reset credits");
    assert_eq!(reset.count, 3);
    assert_eq!(reset.soonest_expiry, None);
    assert!(reset.expiries.is_empty());
    assert_eq!(
        reset.grants,
        vec![
            crate::agents::ResetGrant {
                count: 1,
                ..Default::default()
            };
            3
        ]
    );
}

#[test]
fn limit_reset_grants_keep_the_provider_label_clears_and_deadline() {
    let usage = parse_usage_response(include_str!("fixtures/limit-resets-grants.json")).unwrap();
    let reset = usage.reset_credits.expect("settled reset credits");
    let launch = "2026-11-17T07:59:00Z".parse::<Timestamp>().unwrap();
    let free = "2026-12-16T04:59:00Z".parse::<Timestamp>().unwrap();
    assert_eq!(reset.count, 4);
    assert_eq!(reset.soonest_expiry, Some(launch));
    assert_eq!(reset.expiries, vec![launch, free, free, free]);
    assert_eq!(reset.effect, crate::agents::RedeemEffect::KeepsSchedule);
    let free_grant = |count, starts_at: &str| crate::agents::ResetGrant {
        count,
        expiry: Some(free),
        label: Some("Free limit reset".to_owned()),
        clears: vec![
            "five_hour".to_owned(),
            "seven_day".to_owned(),
            "seven_day_overage_included".to_owned(),
        ],
        paused: false,
        starts_at: Some(starts_at.parse().unwrap()),
        usable_now: true,
        ..Default::default()
    };
    assert_eq!(
        reset.grants,
        vec![
            crate::agents::ResetGrant {
                count: 1,
                expiry: Some(launch),
                label: Some(
                    "New model launch: one Fable reset for Pro and Team Standard, launch week only"
                        .to_owned()
                ),
                clears: vec![
                    "five_hour".to_owned(),
                    "seven_day_overage_included".to_owned()
                ],
                paused: false,
                starts_at: Some("2026-11-09T18:00:00Z".parse().unwrap()),
                usable_now: true,
                ..Default::default()
            },
            free_grant(2, "2026-11-03T02:37:00Z"),
            free_grant(1, "2026-10-21T00:45:00Z"),
        ]
    );
}

#[test]
fn limit_reset_grants_drop_spent_flag_paused_and_survive_mistyped_detail() {
    let usage = parse_usage_response(
        r#"{"seven_day":{"utilization":40.0},"cedar_ember":{"eligible":true,"grants":[
            {"resets_left":0,"label":"spent","ends_at":"2026-10-20T16:00:00Z"},
            {"resets_left":1,"label":7,"clears":"five_hour","paused":null,"starts_at":12,
             "ends_at":"2026-10-22T16:00:00Z"},
            {"resets_left":2,"label":null,"clears":null,"paused":true,
             "starts_at":"2026-10-01T00:00:00Z"}
        ]}}"#,
    )
    .unwrap();
    assert_eq!(
        usage.rate_limits.unwrap().windows[1].used_percentage,
        Some(40)
    );
    let reset = usage.reset_credits.expect("settled reset credits");
    assert_eq!(reset.count, 3);
    assert_eq!(
        reset.grants,
        vec![
            crate::agents::ResetGrant {
                count: 1,
                expiry: Some("2026-10-22T16:00:00Z".parse().unwrap()),
                ..Default::default()
            },
            crate::agents::ResetGrant {
                count: 2,
                paused: true,
                starts_at: Some("2026-10-01T00:00:00Z".parse().unwrap()),
                ..Default::default()
            },
        ]
    );
}

#[test]
fn profile_fingerprint_and_account_key_match_pinned_hashes() {
    assert_eq!(
        super::super::account::profile_fingerprint(
            "Work@example.test",
            "00000000-0000-0000-0000-000000000001",
        )
        .as_deref(),
        Some("8d9b2bd3324b481ad88a7b0f3a0340c93d26890952b86688d181385d69ee341d")
    );
    assert_eq!(
        parse_account_key(
            br#"{"claudeAiOauth":{"refreshToken":"refresh-one","accessToken":"access-one"}}"#,
        )
        .unwrap(),
        "25ca07ce57f57f84fead1aa3d93864594bbc2a54cbf6d4c966291d18195cf80e"
    );
    assert_eq!(
        parse_account_key(br#"{"claudeAiOauth":{"accessToken":"access-only"}}"#).unwrap(),
        "c6ac29765e850e7e9d08758e8179df6143077aa1c007e4574b2982ee6c16a293"
    );
}

#[test]
fn prepare_reset_credit_skips_profile_when_held_and_trims_org_uuid() {
    use crate::agents::credits::http_replay::{self, CapturedHttp};

    let temp = tempfile::tempdir().unwrap();
    let creds = temp.path().join(".credentials.json");
    std::fs::write(
        &creds,
        r#"{"claudeAiOauth":{"accessToken":"tok_1","expiresAt":4102444800000,"scopes":["user:profile"]}}"#,
    )
    .unwrap();
    let env = BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        temp.path().display().to_string(),
    )]);

    let origin = "http://127.0.0.1:1";
    let usage_url = format!("{origin}/api/oauth/usage?cedar_ember=1");
    let preview_url = format!("{usage_url}&skip_spend=1");
    let response = |body: &str| CapturedHttp {
        status: 200,
        body: body.to_owned(),
    };
    {
        let _replay = http_replay::enter(BTreeMap::from([(
            preview_url.clone(),
            response(r#"{"cedar_ember":{"eligible":false,"ineligible_reason":"surface"}}"#),
        )]));
        let held_offer = prepare_reset_credit_with_url(&env, usage_url.clone()).unwrap();
        assert!(held_offer.hold.is_some());
    }

    let _replay = http_replay::enter(BTreeMap::from([
        (
            preview_url,
            response(
                r#"{"cedar_ember":{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":true}]}}"#,
            ),
        ),
        (
            format!("{origin}/api/oauth/profile"),
            response(r#"{"organization":{"uuid":" org-123 "}}"#),
        ),
        (
            format!("{origin}/api/organizations/org-123/reset_rate_limits"),
            response(r#"{"result":"already_used","cleared":[]}"#),
        ),
    ]));
    let offer = prepare_reset_credit_with_url(&env, usage_url).unwrap();
    assert!(offer.hold.is_none());
    let result = offer.consume("req-1").unwrap();
    assert_eq!(
        result.outcome,
        crate::agents::account::RedemptionCode::AlreadyRedeemed
    );
}

#[test]
fn empty_and_malformed_extra_usage_yield_none_without_dropping_windows() {
    for body in [
        r#"{"five_hour":{"utilization":10},"extra_usage":{}}"#,
        r#"{"five_hour":{"utilization":10},"extra_usage":{"is_enabled":null}}"#,
        r#"{"five_hour":{"utilization":10},"extra_usage":{"is_enabled":null,"used_credits":null,"monthly_limit":null}}"#,
        r#"{"five_hour":{"utilization":10},"extra_usage":{"is_enabled":"false","used_credits":0,"monthly_limit":5000}}"#,
        r#"{"five_hour":{"utilization":10},"extra_usage":{"is_enabled":0,"used_credits":0,"monthly_limit":5000}}"#,
        r#"{"five_hour":{"utilization":10},"extra_usage":[]}"#,
        r#"{"five_hour":{"utilization":10},"extra_usage":"off"}"#,
    ] {
        let usage = parse_usage_response(body).unwrap_or_else(|err| panic!("{body}: {err}"));
        assert_eq!(usage.extra_credits, None, "{body}");
        assert!(usage.rate_limits.is_some(), "{body}");
    }

    let enabled_only = parse_usage_response(r#"{"extra_usage":{"is_enabled":true}}"#).unwrap();
    assert_eq!(
        enabled_only.extra_credits,
        Some(ExtraCredits::known(None, None, None))
    );

    let disabled = parse_usage_response(r#"{"extra_usage":{"is_enabled":false}}"#).unwrap();
    assert_eq!(disabled.extra_credits, Some(ExtraCredits::Disabled));
}

#[test]
fn mistyped_limit_reset_fields_preserve_usage_windows_and_fail_closed() {
    let now: Timestamp = "2026-09-26T12:00:00Z".parse().unwrap();
    for cedar_ember in [
        r#"[]"#,
        r#""none""#,
        r#"{"eligible":null,"grants":[{"id":"g1","resets_left":1,"usable_now":true}]}"#,
        r#"{"eligible":true,"at_limit":null,"next_grant_id":"g1","grants":null}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":123,"grants":[{"id":"g1","resets_left":1,"usable_now":true}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","cooldown_until":1790000000,"grants":[{"id":"g1","resets_left":1,"usable_now":true}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":true,"ends_at":1790000000}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":true,"starts_at":1790000000}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":true,"paused":"yes"}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":null}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":false,"use_requires_limit":null}]}"#,
        r#"{"eligible":true,"at_limit":false,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":1,"usable_now":true,"use_requires_limit":"yes"}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":"g1","resets_left":null,"usable_now":true}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[{"id":42,"resets_left":1,"usable_now":true}]}"#,
        r#"{"eligible":true,"at_limit":true,"next_grant_id":"g1","grants":[null,42]}"#,
    ] {
        let body = format!(
            r#"{{"five_hour":{{"utilization":25.0}},"seven_day":{{"utilization":40.0}},"cedar_ember":{cedar_ember}}}"#
        );
        let usage = parse_usage_response(&body).unwrap_or_else(|err| panic!("{body}: {err}"));
        let windows = usage.rate_limits.expect("windows preserved").windows;
        assert_eq!(windows[0].used_percentage, Some(25), "{body}");
        assert_eq!(windows[1].used_percentage, Some(40), "{body}");
        let credits = usage.reset_credits.expect("settled reset credits");
        assert!(credits.refusal(true, now).is_some(), "cached hold: {body}");
        let wire: UsageWire = serde_json::from_str(&body).unwrap();
        assert!(redemption_hold(&wire, now).is_some(), "live hold: {body}");
    }
}

#[test]
fn keychain_service_name_hashes_configured_config_dir() {
    let env = |value: &str| BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), value.to_owned())]);
    for unset in [BTreeMap::new(), env(""), env(","), env(" , ")] {
        assert_eq!(keychain_service_name(&unset), "Claude Code-credentials");
    }
    assert_eq!(
        keychain_service_name(&env("/named")),
        "Claude Code-credentials-a6ded09b"
    );
    assert_eq!(
        keychain_service_name(&env(" , /named , /other")),
        "Claude Code-credentials-a6ded09b"
    );
    assert_ne!(
        keychain_service_name(&env("/named")),
        keychain_service_name(&env("/other"))
    );
}
