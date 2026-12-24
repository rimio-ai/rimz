use super::*;
use crate::agents::ExtraCredits;
use crate::agents::credits::AccountUsageReportable;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

fn parse_reset_credits(body: &str) -> Result<ResetCredits> {
    let (available_count, details) = parse_reset_credit_response(body)?;
    Ok(summarize_reset_credits(available_count, &details))
}

fn serve_once(body: &str) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let response_body = body.to_owned();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let count = stream.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..count]);
            let Some(header_end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")?
                        .trim()
                        .parse::<usize>()
                        .ok()
                })
                .unwrap_or(0);
            if request.len() >= header_end + 4 + content_length {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
            response_body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        String::from_utf8(request).unwrap()
    });
    (format!("http://{address}"), handle)
}

#[test]
fn named_login_env_reads_account_credentials_under_the_named_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let named = temp.path().join("named");
    std::fs::create_dir_all(&named).unwrap();
    let home_env = BTreeMap::from([("HOME".to_owned(), home.to_string_lossy().into_owned())]);
    let login_env = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        "work".parse().unwrap(),
        named.clone(),
    )
    .unwrap()
    .env(&home_env);
    let path = named.join("auth.json");
    std::fs::write(&path, "{}").unwrap();
    let stamp = file_mtime_ms(&path).unwrap();
    assert_eq!(credentials_stamp(&login_env), Some(stamp));
    assert_eq!(credentials_stamp(&home_env), None);
}

#[test]
fn credentials_identity_names_the_account_and_stamp_of_the_login_home() {
    let temp = tempfile::tempdir().unwrap();
    let login_env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    assert_eq!(
        credentials_identity(&login_env),
        crate::agents::AccountUsageIdentity::default()
    );
    let path = temp.path().join("auth.json");
    std::fs::write(
        &path,
        br#"{ "tokens": { "access_token": "token", "account_id": "acc_123" } }"#,
    )
    .unwrap();
    let identity = credentials_identity(&login_env);
    assert_eq!(identity.account_key.as_deref(), Some("acc_123"));
    assert_eq!(identity.credentials_stamp, file_mtime_ms(&path));
    assert_eq!(
        identity.scope,
        crate::agents::ProviderAccountScope::KindWide
    );
}

#[test]
fn a_reading_is_dropped_when_the_credentials_move_during_the_read() {
    let temp = tempfile::tempdir().unwrap();
    let login_env = BTreeMap::from([(
        "CODEX_HOME".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    let path = temp.path().join("auth.json");
    std::fs::write(
        &path,
        br#"{ "tokens": { "access_token": "token", "account_id": "acc_123" } }"#,
    )
    .unwrap();

    let (identity, reading) = read_under_identity(&login_env, || Some("steady")).unwrap();
    assert_eq!(identity.account_key.as_deref(), Some("acc_123"));
    assert_eq!(reading, "steady");

    let moved = read_under_identity(&login_env, || {
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        Some("stale")
    });
    assert_eq!(moved, None);
    assert_eq!(read_under_identity(&login_env, || None::<()>), None);
}

#[test]
fn reportable_classifier_treats_unauthorized_as_settled_auth() {
    assert!(
        !CodexOauthUsageErr::NoCredentials
            .fault()
            .eq(&AccountUsageFault::Transient)
    );
    assert!(
        !CodexOauthUsageErr::ApiKeyOnly
            .fault()
            .eq(&AccountUsageFault::Transient)
    );
    assert!(
        !CodexOauthUsageErr::Http {
            kind: HttpErrKind::Status(401),
            host: "chatgpt.com".to_owned(),
        }
        .fault()
        .eq(&AccountUsageFault::Transient)
    );
    assert!(
        !CodexOauthUsageErr::Http {
            kind: HttpErrKind::Status(403),
            host: "chatgpt.com".to_owned(),
        }
        .fault()
        .eq(&AccountUsageFault::Transient)
    );
    assert!(
        CodexOauthUsageErr::Http {
            kind: HttpErrKind::Status(500),
            host: "chatgpt.com".to_owned(),
        }
        .fault()
        .eq(&AccountUsageFault::Transient)
    );
    assert!(
        CodexOauthUsageErr::Http {
            kind: HttpErrKind::Transport,
            host: "chatgpt.com".to_owned(),
        }
        .fault()
        .eq(&AccountUsageFault::Transient)
    );
}

#[test]
fn credentials_distinguish_api_key_and_oauth_login() {
    assert!(matches!(
        parse_credentials(br#"{ "OPENAI_API_KEY": "sk-123" }"#),
        Err(CodexOauthUsageErr::ApiKeyOnly)
    ));

    let credentials = parse_credentials(
        br#"{
            "OPENAI_API_KEY": null,
            "tokens": {
                "access_token": "ya29-token",
                "account_id": "acc_123"
            }
        }"#,
    )
    .unwrap();
    assert_eq!(credentials.access_token, "ya29-token");
    assert_eq!(credentials.account_id.as_deref(), Some("acc_123"));

    assert!(matches!(
        parse_credentials(
            br#"{
                "OPENAI_API_KEY": "sk-123",
                "tokens": {
                    "access_token": "ya29-token",
                    "account_id": "acc_123"
                }
            }"#,
        ),
        Err(CodexOauthUsageErr::ApiKeyOnly)
    ));

    let credentials = parse_credentials(
        br#"{ "tokens": { "access_token": " token ", "account_id": " acc_123 " } }"#,
    )
    .unwrap();
    assert_eq!(credentials.access_token, "token");
    assert_eq!(credentials.account_id.as_deref(), Some("acc_123"));

    assert!(matches!(
        parse_credentials(b"not json"),
        Err(CodexOauthUsageErr::Parse(_))
    ));
}

#[test]
fn parse_credentials_honors_auth_mode_and_api_key_precedence() {
    assert!(matches!(
        parse_credentials(
            br#"{
                "auth_mode": "apikey",
                "OPENAI_API_KEY": "sk-123",
                "tokens": { "access_token": "ya29-stale", "account_id": "acc_old" }
            }"#
        ),
        Err(CodexOauthUsageErr::ApiKeyOnly)
    ));
    assert!(matches!(
        parse_credentials(
            br#"{
                "auth_mode": "apikey",
                "tokens": { "access_token": "ya29-stale", "account_id": "acc_old" }
            }"#
        ),
        Err(CodexOauthUsageErr::NoCredentials)
    ));
    assert!(matches!(
        parse_credentials(
            br#"{
                "OPENAI_API_KEY": "sk-123",
                "tokens": { "access_token": "ya29-stale", "account_id": "acc_old" }
            }"#
        ),
        Err(CodexOauthUsageErr::ApiKeyOnly)
    ));
    let chatgpt = parse_credentials(
        br#"{
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": "sk-123",
            "tokens": { "access_token": "ya29-token", "account_id": "acc_123" }
        }"#,
    )
    .unwrap();
    assert_eq!(chatgpt.access_token, "ya29-token");
    assert_eq!(chatgpt.account_id.as_deref(), Some("acc_123"));
}

#[test]
fn has_oauth_credentials_matches_only_valid_oauth_auth_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("CODEX_HOME".to_owned(), dir.path().display().to_string())]);
    assert!(!has_oauth_credentials(&env));
    for (body, expected) in [
        (r#"{"OPENAI_API_KEY":"sk-123"}"#, false),
        ("not json", false),
        (r#"{"tokens":{"access_token":"tok"}}"#, true),
        (
            r#"{"OPENAI_API_KEY":"sk-123","tokens":{"access_token":"tok"}}"#,
            false,
        ),
        (
            r#"{"auth_mode":"apikey","tokens":{"access_token":"tok"}}"#,
            false,
        ),
        (
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"sk-123","tokens":{"access_token":"tok"}}"#,
            true,
        ),
        (
            r#"{"auth_mode":"chatgptAuthTokens","OPENAI_API_KEY":"sk-123","tokens":{"access_token":"tok"}}"#,
            true,
        ),
        (
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"  "}}"#,
            false,
        ),
    ] {
        std::fs::write(dir.path().join("auth.json"), body).unwrap();
        assert_eq!(has_oauth_credentials(&env), expected, "{body}");
    }
}

#[test]
fn configured_base_url_accepts_only_official_or_loopback_hosts() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(configured_base_url(dir.path()).unwrap(), None);

    for base_url in [
        "https://chatgpt.com/backend-api",
        "http://127.0.0.1:1234/backend-api",
    ] {
        std::fs::write(
            dir.path().join("config.toml"),
            format!("chatgpt_base_url = \"{base_url}\"\n"),
        )
        .unwrap();
        assert_eq!(
            configured_base_url(dir.path()).unwrap().as_deref(),
            Some(base_url)
        );
    }

    std::fs::write(
        dir.path().join("config.toml"),
        "chatgpt_base_url = \"https://proxy.invalid/backend-api\"\n",
    )
    .unwrap();
    let error = configured_base_url(dir.path()).unwrap_err();
    assert!(matches!(error, CodexOauthUsageErr::UntrustedBaseUrl { .. }));
    assert!(!error.fault().eq(&AccountUsageFault::Transient));
}

#[test]
fn configured_base_url_errors_name_config_toml_not_credentials() {
    let parse_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        parse_dir.path().join("config.toml"),
        "chatgpt_base_url = [\n",
    )
    .unwrap();
    let parse_err = configured_base_url(parse_dir.path()).unwrap_err();
    let parse_text = parse_err.to_string();
    assert!(parse_text.contains("config.toml"), "{parse_text}");
    assert!(!parse_text.contains("credentials"), "{parse_text}");
    assert!(!parse_text.contains("chatgpt_base_url = ["), "{parse_text}");
    assert_eq!(parse_err.fault(), AccountUsageFault::Transient);

    let io_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(io_dir.path().join("config.toml")).unwrap();
    let io_err = configured_base_url(io_dir.path()).unwrap_err();
    let io_text = io_err.to_string();
    assert!(io_text.contains("config.toml"), "{io_text}");
    assert!(!io_text.contains("credentials"), "{io_text}");
    assert_eq!(io_err.fault(), AccountUsageFault::Transient);
}

#[test]
fn usage_url_respects_backend_api_base_and_codex_api_base() {
    assert_eq!(
        usage_url(None),
        "https://chatgpt.com/backend-api/wham/usage"
    );
    assert_eq!(
        usage_url(Some("http://127.0.0.1:1234/backend-api/")),
        "http://127.0.0.1:1234/backend-api/wham/usage"
    );
    assert_eq!(
        usage_url(Some("https://chatgpt.com")),
        "https://chatgpt.com/api/codex/usage"
    );
    assert_eq!(
        reset_credits_url(None),
        "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits"
    );
    assert_eq!(
        reset_credits_url(Some("http://127.0.0.1:1234/backend-api/")),
        "http://127.0.0.1:1234/backend-api/wham/rate-limit-reset-credits"
    );
    assert_eq!(
        reset_credits_url(Some("https://chatgpt.com")),
        "https://chatgpt.com/api/codex/rate-limit-reset-credits"
    );
    assert_eq!(
        consume_url(None),
        "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume"
    );
    assert_eq!(
        consume_url(Some("https://chatgpt.com")),
        "https://chatgpt.com/api/codex/rate-limit-reset-credits/consume"
    );
}

#[test]
fn reset_credits_parse_available_count_and_soonest_expiry() {
    let credits = parse_reset_credits(
        r#"{
            "available_count": 4,
            "credits": [
                {
                    "status": "available",
                    "expires_at": "2026-07-06T12:00:00Z",
                    "title": "Rate limit reset"
                },
                {
                    "status": "redeemed",
                    "expires_at": "2026-07-05T12:00:00Z"
                },
                {
                    "status": "available",
                    "expires_at": "2026-07-06T06:30:00Z"
                },
                {
                    "status": "available",
                    "expires_at": "2026-07-06T06:30:00Z"
                },
                {
                    "status": "available",
                    "expires_at": "not-a-timestamp"
                }
            ]
        }"#,
    )
    .unwrap();

    assert_eq!(credits.count, 4);
    assert_eq!(credits.effect, crate::agents::RedeemEffect::RestartsWindow);
    assert_eq!(
        credits.soonest_expiry,
        Some("2026-07-06T06:30:00Z".parse::<Timestamp>().unwrap())
    );
    assert_eq!(
        credits.expiries,
        [
            "2026-07-06T06:30:00Z".parse::<Timestamp>().unwrap(),
            "2026-07-06T06:30:00Z".parse::<Timestamp>().unwrap(),
            "2026-07-06T12:00:00Z".parse::<Timestamp>().unwrap(),
        ]
    );
}

#[test]
fn reset_credits_falls_back_to_available_entries() {
    let credits = parse_reset_credits(
        r#"{
            "credits": [
                { "status": "available", "expires_at": "2026-07-08T00:00:00Z" },
                { "status": "expired", "expires_at": "2026-07-01T00:00:00Z" },
                { "status": "available", "expires_at": null }
            ]
        }"#,
    )
    .unwrap();

    assert_eq!(credits.count, 2);
    assert_eq!(
        credits.soonest_expiry,
        Some("2026-07-08T00:00:00Z".parse::<Timestamp>().unwrap())
    );
    assert_eq!(
        credits.expiries,
        ["2026-07-08T00:00:00Z".parse::<Timestamp>().unwrap()]
    );
}

#[test]
fn reset_credit_details_keep_available_ids_and_optional_expiries() {
    let (_, details) = parse_reset_credit_response(
        r#"{
            "credits": [
                { "id": "credit_late", "status": "available", "expires_at": "2026-07-08T00:00:00Z" },
                { "id": "credit_used", "status": "redeemed", "expires_at": "2026-07-01T00:00:00Z" },
                { "status": "available", "expires_at": null },
                { "id": "credit_bad", "status": "available", "expires_at": "bad" }
            ]
        }"#,
    )
    .unwrap();

    assert_eq!(
        details,
        vec![
            ResetCreditDetail {
                id: Some("credit_late".to_owned()),
                expires_at: Some("2026-07-08T00:00:00Z".parse().unwrap()),
            },
            ResetCreditDetail {
                id: None,
                expires_at: None,
            },
            ResetCreditDetail {
                id: Some("credit_bad".to_owned()),
                expires_at: None,
            },
        ]
    );
}

#[test]
fn reset_credit_selection_prefers_the_soonest_known_expiry() {
    let details = vec![
        ResetCreditDetail {
            id: Some("undated".to_owned()),
            expires_at: None,
        },
        ResetCreditDetail {
            id: Some("later".to_owned()),
            expires_at: Timestamp::from_second(300).ok(),
        },
        ResetCreditDetail {
            id: Some("earlier".to_owned()),
            expires_at: Timestamp::from_second(200).ok(),
        },
    ];

    assert_eq!(select_reset_credit_id(&details), Some("earlier"));
    assert_eq!(
        select_reset_credit_id(&[ResetCreditDetail {
            id: None,
            expires_at: None,
        }]),
        None
    );
}

#[test]
fn reset_credit_selection_skips_idless_credits() {
    let dated = vec![
        ResetCreditDetail {
            id: None,
            expires_at: Timestamp::from_second(100).ok(),
        },
        ResetCreditDetail {
            id: Some("later".to_owned()),
            expires_at: Timestamp::from_second(200).ok(),
        },
    ];
    assert_eq!(select_reset_credit_id(&dated), Some("later"));

    let undated = vec![
        ResetCreditDetail {
            id: None,
            expires_at: None,
        },
        ResetCreditDetail {
            id: Some("usable".to_owned()),
            expires_at: None,
        },
    ];
    assert_eq!(select_reset_credit_id(&undated), Some("usable"));
}

#[test]
fn consume_reset_credit_sends_codex_oauth_contract() {
    let (origin, server) = serve_once(r#"{"code":"reset","windows_reset":2}"#);
    let credentials = CodexOauthCredentials {
        access_token: "sentinel-secret".to_owned(),
        account_id: Some("account-123".to_owned()),
    };

    let outcome = consume_reset_credit(
        &credentials,
        Some(&origin),
        "0195-request",
        Some("credit-456"),
    )
    .unwrap();

    assert_eq!(
        outcome,
        ConsumeOutcome {
            code: RedemptionCode::Reset,
            windows_reset: 2,
        }
    );
    let request = server.join().unwrap();
    let lower = request.to_ascii_lowercase();
    assert!(request.starts_with("POST /api/codex/rate-limit-reset-credits/consume HTTP/1.1"));
    assert!(lower.contains("authorization: bearer sentinel-secret\r\n"));
    assert!(lower.contains("chatgpt-account-id: account-123\r\n"));
    assert!(lower.contains("accept: application/json\r\n"));
    assert!(lower.contains("content-type: application/json\r\n"));
    assert!(request.ends_with(r#"{"redeem_request_id":"0195-request","credit_id":"credit-456"}"#));
}

#[test]
fn consume_response_preserves_known_and_unknown_codes() {
    for (body, code, windows_reset) in [
        (
            r#"{"code":"nothing_to_reset"}"#,
            RedemptionCode::NothingToReset,
            0,
        ),
        (
            r#"{"code":"no_credit","windows_reset":0}"#,
            RedemptionCode::NoCredit,
            0,
        ),
        (
            r#"{"code":"already_redeemed","windows_reset":0}"#,
            RedemptionCode::AlreadyRedeemed,
            0,
        ),
        (
            r#"{"code":"future_code","windows_reset":9}"#,
            RedemptionCode::Unknown,
            9,
        ),
    ] {
        let parsed: ConsumeOutcome = serde_json::from_str(body).unwrap();
        assert_eq!(parsed.code, code);
        assert_eq!(parsed.windows_reset, windows_reset);
    }
}

#[test]
fn usage_response_maps_plan_type() {
    let usage = parse_usage_response(
        r#"{
            "plan_type": "pro",
            "rate_limit": {},
            "credits": null
        }"#,
    )
    .unwrap();

    assert_eq!(usage.plan.as_deref(), Some("pro"));
}

#[test]
fn usage_response_ignores_missing_or_empty_plan_type() {
    let missing = parse_usage_response(r#"{ "rate_limit": {}, "credits": null }"#).unwrap();
    let empty = parse_usage_response(
        r#"{
            "plan_type": " ",
            "rate_limit": {},
            "credits": null
        }"#,
    )
    .unwrap();

    assert_eq!(missing.plan, None);
    assert_eq!(empty.plan, None);
}

#[test]
fn usage_response_keeps_plan_and_credits_when_rate_limit_is_null() {
    let usage = parse_usage_response(
        r#"{
            "plan_type": "pro",
            "rate_limit": null,
            "credits": { "unlimited": true }
        }"#,
    )
    .unwrap();

    assert_eq!(usage.plan.as_deref(), Some("pro"));
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Unlimited));
    assert_eq!(usage.rate_limits, None);
}

#[test]
fn reset_credits_parse_empty_or_bad_payloads() {
    assert!(parse_reset_credits(r#"{"credits":[]}"#).is_ok());
    assert!(parse_reset_credits("").is_err());
    assert!(parse_reset_credits("null").is_err());
    assert!(parse_reset_credits("{").is_err());
}

#[test]
fn usage_response_maps_windows_and_tolerates_bad_credit_balance() {
    let usage = parse_usage_response(
        r#"{
            "rate_limit": {
                "primary_window": {
                    "used_percent": 42.4,
                    "reset_at": 1780092691,
                    "limit_window_seconds": 18000
                },
                "secondary_window": {
                    "used_percent": 7,
                    "reset_at": 1780186207,
                    "limit_window_seconds": 604800
                }
            },
            "credits": { "balance": "18.50" }
        }"#,
    )
    .unwrap();
    let windows = usage.rate_limits.expect("windows");
    assert_eq!(windows.windows[0].duration_mins, Some(300));
    assert_eq!(windows.windows[0].used_percentage, Some(42));
    assert_eq!(
        windows.windows[0].resets_at,
        Timestamp::from_second(1_780_092_691).ok()
    );
    assert_eq!(windows.windows[1].duration_mins, Some(10080));
    assert!(
        windows
            .windows
            .iter()
            .all(|window| window.source.is_authoritative()),
        "Codex usage comes from the official API — its windows are authoritative"
    );
    assert_eq!(
        usage.extra_credits,
        Some(ExtraCredits::known(None, Some(0.74), None))
    );
    assert_eq!(
        parse_usage_response(r#"{ "credits": { "balance": "62500" } }"#)
            .unwrap()
            .extra_credits,
        Some(ExtraCredits::known(None, Some(2_500.0), None)),
        "a credit balance converts to dollars"
    );

    let usage = parse_usage_response(
        r#"{
            "rate_limit": {
                "primary_window": {
                    "used_percent": 42,
                    "limit_window_seconds": 18000
                }
            },
            "credits": { "balance": true }
        }"#,
    )
    .unwrap();
    assert_eq!(usage.extra_credits, None);
    assert_eq!(
        usage.rate_limits.unwrap().windows[0].used_percentage,
        Some(42)
    );
}

#[test]
fn usage_response_maps_credit_state_ladder() {
    let usage = parse_usage_response(r#"{ "credits": { "has_credits": false } }"#).unwrap();
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Disabled));

    let usage = parse_usage_response(r#"{ "credits": { "unlimited": true } }"#).unwrap();
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Unlimited));

    let usage =
        parse_usage_response(r#"{ "credits": { "overage_limit_reached": true } }"#).unwrap();
    assert_eq!(
        usage.extra_credits,
        Some(ExtraCredits::known(None, Some(0.0), None))
    );
}

#[test]
fn usage_response_maps_verified_team_payload_with_disabled_credits() {
    let usage = parse_usage_response(
        r#"{
            "user_id": "user-123",
            "account_id": "acct-123",
            "email": "person@example.com",
            "plan_type": "team",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 42.4,
                    "reset_at": 1780092691,
                    "limit_window_seconds": 18000,
                    "reset_after_seconds": 991
                },
                "secondary_window": {
                    "used_percent": 7,
                    "reset_at": 1780186207,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 86400
                }
            },
            "credits": {
                "has_credits": false,
                "unlimited": false,
                "overage_limit_reached": false,
                "balance": null,
                "approx_local_messages": null,
                "approx_cloud_messages": null
            },
            "spend_control": {},
            "rate_limit_reset_credits": null
        }"#,
    )
    .unwrap();

    let windows = usage.rate_limits.expect("windows");
    assert_eq!(windows.windows.len(), 2);
    assert_eq!(windows.windows[0].duration_mins, Some(300));
    assert_eq!(windows.windows[1].duration_mins, Some(10080));
    assert_eq!(usage.extra_credits, Some(ExtraCredits::Disabled));
}

#[test]
fn usage_response_lifts_missing_five_hour_for_dynamic_month() {
    let usage = parse_usage_response(
        r#"{
            "plan_type": " pro ",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 7,
                    "reset_at": 1780186207,
                    "limit_window_seconds": 2628000
                }
            }
        }"#,
    )
    .unwrap();
    assert_eq!(usage.plan.as_deref(), Some("pro"));
    let windows = usage.rate_limits.unwrap().windows;
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].duration_mins, Some(300));
    assert!(windows[0].lifted);
    assert_eq!(windows[1].duration_mins, Some(43_800));
}

#[test]
fn reset_credit_redeemer_pins_offer_consume_codes_and_refresh() {
    use crate::agents::account::RedemptionCode;
    use crate::agents::capabilities::AccountCapability;
    use crate::agents::credits::http_replay::{self, CapturedHttp};

    let redeem = CodexAdapter
        .reset_credit_redeemer()
        .expect("codex reset credit redeemer");
    let ok = |body: &str| CapturedHttp {
        status: 200,
        body: body.to_owned(),
    };
    let status = |code: u16| CapturedHttp {
        status: code,
        body: String::new(),
    };
    let temp_login = |base_url: Option<&str>| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.json"),
            r#"{"tokens":{"access_token":"tok-1","account_id":"acct-1"}}"#,
        )
        .unwrap();
        if let Some(base_url) = base_url {
            std::fs::write(
                dir.path().join("config.toml"),
                format!("chatgpt_base_url = \"{base_url}\"\n"),
            )
            .unwrap();
        }
        let env = BTreeMap::from([(
            "CODEX_HOME".to_owned(),
            dir.path().to_string_lossy().into_owned(),
        )]);
        (dir, env)
    };

    let offer_usage = r#"{
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": { "used_percent": 100, "reset_at": 1780092691, "limit_window_seconds": 18000 },
            "secondary_window": { "used_percent": 20, "reset_at": 1780186207, "limit_window_seconds": 604800 }
        },
        "credits": { "balance": "250" }
    }"#;
    let offer_credits = r#"{
        "available_count": 2,
        "credits": [
            { "id": "undated", "status": "available", "expires_at": null },
            { "id": "later", "status": "available", "expires_at": "2026-07-08T00:00:00Z" },
            { "id": "used", "status": "redeemed", "expires_at": "2026-07-01T00:00:00Z" },
            { "id": "earlier", "status": "available", "expires_at": "2026-07-06T06:30:00Z" }
        ]
    }"#;
    let refreshed_usage = r#"{
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": { "used_percent": 0, "reset_at": 1780110691, "limit_window_seconds": 18000 }
        },
        "credits": { "balance": "250" }
    }"#;
    let refreshed_credits = r#"{
        "available_count": 1,
        "credits": [
            { "id": "later", "status": "available", "expires_at": "2026-07-08T00:00:00Z" }
        ]
    }"#;

    let (dir, env) = temp_login(None);
    let make_offer = || {
        let _guard = http_replay::enter(BTreeMap::from([
            (usage_url(None), ok(offer_usage)),
            (reset_credits_url(None), ok(offer_credits)),
        ]));
        redeem(&env).expect("redeem offer")
    };

    let offer = make_offer();
    let capacity = offer.capacity.as_ref().expect("offer capacity");
    assert_eq!(capacity.windows.len(), 2);
    assert_eq!(capacity.windows[0].used_percentage, Some(100));
    assert_eq!(capacity.windows[1].used_percentage, Some(20));
    assert_eq!(offer.credits.count, 2);
    assert_eq!(
        offer.credits.soonest_expiry,
        Some("2026-07-06T06:30:00Z".parse::<Timestamp>().unwrap())
    );
    assert_eq!(
        offer.extra_credits,
        Some(ExtraCredits::known(None, Some(10.0), None))
    );

    let (origin, server) = serve_once(r#"{"code":"nothing_to_reset","windows_reset":0}"#);
    let (_loopback_dir, loopback_env) = temp_login(Some(&origin));
    let loopback_offer = {
        let _guard = http_replay::enter(BTreeMap::from([
            (usage_url(Some(&origin)), ok(offer_usage)),
            (reset_credits_url(Some(&origin)), ok(offer_credits)),
        ]));
        redeem(&loopback_env).expect("loopback offer")
    };
    let loopback_result = loopback_offer.consume("req-soonest").unwrap();
    assert_eq!(loopback_result.outcome, RedemptionCode::NothingToReset);
    assert_eq!(loopback_result.windows_reset, 0);
    assert!(loopback_result.refreshed.is_none());
    assert!(loopback_result.refresh_error.is_none());
    let request = server.join().unwrap();
    assert!(
        request.ends_with(r#"{"redeem_request_id":"req-soonest","credit_id":"earlier"}"#),
        "unexpected consume request: {request}"
    );

    for (wire, expected, windows_reset) in [
        ("reset", RedemptionCode::Reset, 2),
        ("nothing_to_reset", RedemptionCode::NothingToReset, 0),
        ("no_credit", RedemptionCode::NoCredit, 0),
        ("already_redeemed", RedemptionCode::AlreadyRedeemed, 0),
        ("future_code", RedemptionCode::Unknown, 4),
        ("cooldown", RedemptionCode::Unknown, 0),
    ] {
        let offer = make_offer();
        let _guard = http_replay::enter(BTreeMap::from([
            (
                consume_url(None),
                ok(&format!(
                    r#"{{"code":"{wire}","windows_reset":{windows_reset}}}"#
                )),
            ),
            (usage_url(None), ok(refreshed_usage)),
            (reset_credits_url(None), ok(refreshed_credits)),
        ]));
        let result = offer.consume("req-code").unwrap();
        assert_eq!(result.outcome, expected, "{wire}");
        assert_eq!(result.windows_reset, windows_reset, "{wire}");
        if expected == RedemptionCode::Reset {
            assert_eq!(result.refresh_error, None);
            let (identity, refreshed) = result.refreshed.expect("refreshed snapshot");
            assert_eq!(identity.account_key.as_deref(), Some("acct-1"));
            assert_eq!(
                identity.credentials_stamp,
                file_mtime_ms(&dir.path().join("auth.json"))
            );
            assert_eq!(
                refreshed.rate_limits.as_ref().unwrap().windows[0].used_percentage,
                Some(0)
            );
            assert_eq!(refreshed.reset_credits.as_ref().map(|c| c.count), Some(1));
        } else {
            assert!(result.refreshed.is_none(), "{wire}");
            assert!(result.refresh_error.is_none(), "{wire}");
        }
    }

    let bad_code_offer = make_offer();
    let _guard = http_replay::enter(BTreeMap::from([(
        consume_url(None),
        ok(r#"{"code":123,"windows_reset":0}"#),
    )]));
    let Err(parse_err) = bad_code_offer.consume("req-non-string") else {
        panic!("non-string consume code must fail to parse");
    };
    assert!(
        parse_err.contains("parsing codex OAuth credentials or usage response"),
        "unexpected parse error: {parse_err}"
    );
    drop(_guard);

    let failed_refresh_offer = make_offer();
    let _guard = http_replay::enter(BTreeMap::from([
        (
            consume_url(None),
            ok(r#"{"code":"reset","windows_reset":1}"#),
        ),
        (usage_url(None), status(500)),
    ]));
    let failed_refresh = failed_refresh_offer.consume("req-fail-refresh").unwrap();
    assert_eq!(failed_refresh.outcome, RedemptionCode::Reset);
    assert_eq!(failed_refresh.windows_reset, 1);
    assert!(failed_refresh.refreshed.is_none());
    assert_eq!(
        failed_refresh.refresh_error.as_deref(),
        Some("codex OAuth usage HTTP status 500 (host chatgpt.com)")
    );
    drop(_guard);

    let failed_credits_offer = make_offer();
    let _guard = http_replay::enter(BTreeMap::from([
        (
            consume_url(None),
            ok(r#"{"code":"reset","windows_reset":1}"#),
        ),
        (usage_url(None), ok(refreshed_usage)),
        (reset_credits_url(None), status(500)),
    ]));
    let failed_credits = failed_credits_offer.consume("req-fail-credits").unwrap();
    assert_eq!(failed_credits.outcome, RedemptionCode::Reset);
    assert_eq!(failed_credits.refresh_error, None);
    let (_, refreshed) = failed_credits.refreshed.expect("refreshed snapshot");
    assert!(refreshed.rate_limits.is_some());
    assert_eq!(refreshed.reset_credits, None);

    let crate::agents::AccountUsageProbe::Found {
        snapshot: probed, ..
    } = CodexAdapter.probe_account_usage(&env)
    else {
        panic!("expected probe usage snapshot");
    };
    assert!(probed.rate_limits.is_some());
    assert_eq!(probed.reset_credits, None);
}
