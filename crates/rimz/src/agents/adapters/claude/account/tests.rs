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
        !value.contains("example.test") && !value.contains("00000000-0000-0000-0000-000000000001")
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
        let bytes = serde_json::to_vec(&serde_json::json!({
            "claudeAiOauth": { "rateLimitTier": tier }
        }))
        .unwrap();
        apply_credentials_metadata(&mut account, &bytes);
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
        br#"{"claudeAiOauth":{"subscriptionType":42,"rateLimitTier":"default_claude_max_20x"}}"#
            .as_slice(),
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
    use crate::agents::account::WindowSpan;
    let five_hour = WindowSpan::FiveHour.minutes();
    let seven_day = WindowSpan::SevenDay.minutes();
    assert!(budget_window(None, None, Some(five_hour), WindowSource::BestEffort).is_none());

    for (utilization, expected_pct) in [
        (None, None),
        (Some(-1.0), Some(0)),
        (Some(0.0), Some(0)),
        (Some(58.0), Some(58)),
        (Some(99.5), Some(99)),
        (Some(100.0), Some(100)),
        (Some(101.0), Some(100)),
    ] {
        for source in [WindowSource::BestEffort, WindowSource::Authoritative] {
            let reset = Some("2026-07-06T12:00:00Z".parse().unwrap());
            let window = budget_window(utilization, reset, Some(seven_day), source).unwrap();
            assert_eq!(window.used_percentage, expected_pct);
            assert_eq!(window.resets_at, reset);
            assert_eq!(window.source, source);
        }
    }

    let reset = "2026-07-06T12:00:00Z".parse().unwrap();
    let window = budget_window(
        Some(99.5),
        Some(reset),
        Some(seven_day),
        WindowSource::Authoritative,
    )
    .unwrap();
    assert_eq!(window.used_percentage, Some(99));
    assert_eq!(window.resets_at, Some(reset));
    assert_eq!(window.duration_mins, Some(10_080));
    assert!(window.source.is_authoritative());
    assert_eq!(
        budget_window(Some(100.0), None, Some(five_hour), WindowSource::BestEffort)
            .unwrap()
            .used_percentage,
        Some(100)
    );
}

#[test]
fn padded_subscription_auth_method_still_builds_profile_fingerprint() {
    let padded = serde_json::json!({
        "loggedIn": true,
        "authMethod": " claude.ai ",
        "email": "work@example.test",
        "orgId": "00000000-0000-0000-0000-000000000001"
    });
    let clean = serde_json::json!({
        "loggedIn": true,
        "authMethod": "claude.ai",
        "email": "work@example.test",
        "orgId": "00000000-0000-0000-0000-000000000001"
    });
    let padded_account = found(
        parse_claude_auth(padded.to_string().as_bytes(), &BTreeMap::new()),
        "padded authMethod",
    );
    let clean_account = found(
        parse_claude_auth(clean.to_string().as_bytes(), &BTreeMap::new()),
        "clean authMethod",
    );
    assert!(padded_account.profile_fingerprint.is_some());
    assert_eq!(
        padded_account.profile_fingerprint,
        clean_account.profile_fingerprint
    );
}

#[test]
fn console_login_succeeds_without_claude_home_or_settings_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("anthropic");
    std::fs::create_dir_all(store.join("configs")).unwrap();
    std::fs::create_dir_all(store.join("credentials")).unwrap();
    std::fs::write(
        store.join("configs/default.json"),
        r#"{"authentication":{"type":"user_oauth"}}"#,
    )
    .unwrap();
    std::fs::write(store.join("credentials/default.json"), "synthetic").unwrap();
    let env = BTreeMap::from([(
        "ANTHROPIC_CONFIG_DIR".to_owned(),
        store.to_str().unwrap().to_owned(),
    )]);
    assert_eq!(metered("oauth_token", &env), Some(false));
}

#[test]
fn user_oauth_requires_readable_non_blank_credentials_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("anthropic");
    std::fs::create_dir_all(store.join("configs")).unwrap();
    std::fs::create_dir_all(store.join("credentials")).unwrap();
    std::fs::write(
        store.join("configs/default.json"),
        r#"{"authentication":{"type":"user_oauth"}}"#,
    )
    .unwrap();
    let env = BTreeMap::from([(
        "ANTHROPIC_CONFIG_DIR".to_owned(),
        store.to_str().unwrap().to_owned(),
    )]);

    std::fs::write(store.join("credentials/default.json"), " \n\t ").unwrap();
    assert_eq!(metered("oauth_token", &env), Some(true));

    let cred_dir = store.join("credentials/as-dir");
    std::fs::create_dir_all(&cred_dir).unwrap();
    std::fs::write(
        store.join("configs/default.json"),
        serde_json::json!({"authentication":{"type":"user_oauth","credentials_path":cred_dir}})
            .to_string(),
    )
    .unwrap();
    assert_eq!(metered("oauth_token", &env), Some(true));

    std::fs::write(
        store.join("configs/default.json"),
        r#"{"authentication":{"type":"user_oauth"}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let unreadable = store.join("credentials/default.json");
        std::fs::write(&unreadable, r#"{"token":"ok"}"#).unwrap();
        let mode =
            |bits| std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(bits));
        mode(0o000).unwrap();
        if std::fs::read(&unreadable).is_err() {
            assert_eq!(metered("oauth_token", &env), Some(true));
        }
        mode(0o644).unwrap();
    }
    std::fs::write(store.join("credentials/default.json"), r#"{"token":"ok"}"#).unwrap();
    assert_eq!(metered("oauth_token", &env), Some(false));
}
