use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::capabilities::{AccountCapability, CoreCapability};
use crate::agents::credits::{AccountUsageFault, AccountUsageReportable, map_account_usage_probe};
use crate::agents::{AccountUsageIdentity, AccountUsageProbe, ProviderAccountScope, WalletBalance};

use super::*;
use crate::agents::adapters::deepseek::DeepSeekAdapter;

const TEST_TOKEN: &str = "synthetic-sentinel-token-do-not-leak";

fn dsh_env(dir: &std::path::Path) -> BTreeMap<String, String> {
    BTreeMap::from([("DSH_HOME".to_owned(), dir.display().to_string())])
}

fn write_credentials(dir: &std::path::Path, content: &str) -> std::path::PathBuf {
    let path = dir.join(".credentials.yaml");
    std::fs::write(&path, content).unwrap();
    path
}

fn valid_credentials_yaml(token: &str, issuer: &str) -> String {
    format!(
        "version: 1\nrecords:\n  deepseek-account-platform/device:\n    kind: grant\n    payload:\n      id: 00000000-0000-4000-8000-000000000001\n  deepseek-account-platform/default:\n    kind: grant\n    payload:\n      version: 1\n      token: {token}\n      issuer: {issuer}\n"
    )
}

fn serve_once(
    status: &str,
    extra_headers: &str,
    body: &str,
) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
        body.len()
    );
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let _ = stream.write_all(response.as_bytes());
        String::from_utf8_lossy(&buf[..n]).into_owned()
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn adapter_declares_direct_and_unmetered_usage_and_partial_user_account_coverage() {
    let spec = DeepSeekAdapter.spec();
    assert!(spec.capabilities.direct_account_usage);
    assert!(DeepSeekAdapter.reads_unmetered_usage());
    assert!(matches!(
        spec.coverage.account_spend,
        crate::agents::ConcernCoverage::Partial { .. }
    ));
    assert!(matches!(
        spec.user_coverage.account,
        crate::agents::CapabilityLevel::Partial { .. }
    ));
}

#[test]
fn probe_account_reads_official_grant_as_unmetered_with_hashed_non_secret_key() {
    let dir = tempfile::tempdir().unwrap();
    let env = dsh_env(dir.path());
    assert!(matches!(
        DeepSeekAdapter.probe_account(&env),
        AccountProbe::LoggedOut
    ));

    write_credentials(
        dir.path(),
        &valid_credentials_yaml(TEST_TOKEN, "https://platform.deepseek.com"),
    );
    let AccountProbe::Found(account) = DeepSeekAdapter.probe_account(&env) else {
        panic!("expected logged-in DeepSeek account");
    };
    assert_eq!(account.metered, Some(false));
    assert_eq!(account.scope, ProviderAccountScope::KindWide);
    assert_eq!(account.plan, None);
    assert_eq!(account.account_id, None);
    assert!(account.credentials_updated_at_ms.is_some());
    let key = account.account_key.as_deref().expect("hashed account key");
    assert_eq!(key.len(), 64);
    assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!key.contains(TEST_TOKEN));
    assert!(!format!("{account:?}").contains(TEST_TOKEN));

    // A different token produces a different account key.
    write_credentials(
        dir.path(),
        &valid_credentials_yaml("other-synthetic-token", "https://platform.deepseek.com/"),
    );
    let AccountProbe::Found(rotated) = DeepSeekAdapter.probe_account(&env) else {
        panic!("expected logged-in DeepSeek account with trailing-slash issuer");
    };
    assert_ne!(rotated.account_key, account.account_key);
}

#[test]
fn probe_account_ignores_api_key_only_foreign_issuer_blank_token_and_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let env = dsh_env(dir.path());

    for yaml in [
        "",
        "# comments only\n",
        "version: 1\nrefs:\n  DEEPSEEK_API_KEY: sk-synthetic\n",
        "DEEPSEEK_API_KEY: sk-legacy-flat\n",
        "version: 1\nrecords: {}\n",
        "version: 1\nrecords:\n  deepseek-account-platform/device:\n    kind: grant\n    payload:\n      id: 00000000-0000-4000-8000-000000000001\n",
        &valid_credentials_yaml(TEST_TOKEN, "https://evil.example"),
        &valid_credentials_yaml(TEST_TOKEN, "http://platform.deepseek.com"),
        &valid_credentials_yaml(TEST_TOKEN, "https://platform.deepseek.com:8443"),
        &valid_credentials_yaml(TEST_TOKEN, "https://platform.deepseek.com/subpath"),
        &valid_credentials_yaml("''", "https://platform.deepseek.com"),
    ] {
        write_credentials(dir.path(), yaml);
        assert!(
            matches!(DeepSeekAdapter.probe_account(&env), AccountProbe::LoggedOut),
            "yaml={yaml:?}"
        );
    }

    assert!(matches!(
        DeepSeekAdapter.probe_account(&BTreeMap::new()),
        AccountProbe::LoggedOut
    ));
}

#[test]
fn probe_account_classifies_malformed_credentials_and_io_errors() {
    let dir = tempfile::tempdir().unwrap();
    let env = dsh_env(dir.path());

    for bad in [
        ":::not: [valid: yaml",
        "- sequence-root\n",
        "version: 2\nrecords: {}\n",
        "version: 1\nrecords: []\n",
        "version: 1\nrecords:\n  deepseek-account-platform/default:\n    kind: api-key\n    key: sk-wrong\n",
        "version: 1\nrecords:\n  deepseek-account-platform/default:\n    kind: grant\n    payload:\n      version: 2\n      token: synthetic-token\n      issuer: https://platform.deepseek.com\n",
        "version: 1\nrecords:\n  deepseek-account-platform/default:\n    kind: grant\n    payload:\n      version: 1\n      token: \"bad token with space\"\n      issuer: https://platform.deepseek.com\n",
    ] {
        write_credentials(dir.path(), bad);
        assert!(
            matches!(
                DeepSeekAdapter.probe_account(&env),
                AccountProbe::Unavailable(AccountProbeError::UnparseableOutput)
            ),
            "bad={bad:?}"
        );
    }

    // A directory at `.credentials.yaml` produces a read failure.
    let path = dir.path().join(".credentials.yaml");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        DeepSeekAdapter.probe_account(&env),
        AccountProbe::Unavailable(AccountProbeError::ReadFailed)
    ));
}

#[test]
fn inputs_stamp_tracks_credentials_file_lifecycle_deterministically() {
    let dir = tempfile::tempdir().unwrap();
    let env = dsh_env(dir.path());
    let missing_a = DeepSeekAdapter.account_inputs_stamp(&env).expect("stamp");
    let missing_b = DeepSeekAdapter.account_inputs_stamp(&env).expect("stamp");
    assert_eq!(missing_a, missing_b);

    let no_home = DeepSeekAdapter
        .account_inputs_stamp(&BTreeMap::new())
        .expect("stamp without home");
    assert_ne!(no_home, missing_a);

    write_credentials(
        dir.path(),
        &valid_credentials_yaml(TEST_TOKEN, "https://platform.deepseek.com"),
    );
    let created = DeepSeekAdapter.account_inputs_stamp(&env).expect("stamp");
    assert_ne!(created, missing_a);

    write_credentials(
        dir.path(),
        &valid_credentials_yaml(
            "longer-synthetic-token-value",
            "https://platform.deepseek.com",
        ),
    );
    let resized = DeepSeekAdapter.account_inputs_stamp(&env).expect("stamp");
    assert_ne!(resized, created);

    std::fs::remove_file(dir.path().join(".credentials.yaml")).unwrap();
    assert_eq!(DeepSeekAdapter.account_inputs_stamp(&env), Some(missing_a));
}

#[test]
fn probe_usage_returns_no_credentials_offline_when_grant_absent_and_never_leaks_token() {
    let dir = tempfile::tempdir().unwrap();
    let env = dsh_env(dir.path());
    assert!(matches!(
        DeepSeekAdapter.probe_account_usage(&env),
        AccountUsageProbe::NoCredentials(_)
    ));

    // Malformed YAML with secret text returns Failed and never mentions the secret.
    write_credentials(dir.path(), &format!("records: [unterminated {TEST_TOKEN}"));
    let probe = DeepSeekAdapter.probe_account_usage(&env);
    assert!(matches!(probe, AccountUsageProbe::Failed(_)));
    assert!(!format!("{probe:?}").contains(TEST_TOKEN));
}

#[test]
fn parse_summary_filters_active_wallets_in_upstream_order_and_accepts_any_currency() {
    let body = serde_json::json!({
        "code": 0,
        "msg": "",
        "data": {
            "biz_code": 0,
            "biz_msg": "",
            "biz_data": {
                "normal_wallets": [
                    {"currency": "USD", "balance": "0E-16", "token_estimation": 0},
                    {"currency": "CNY", "balance": "42.5000000000000000", "token_estimation": 12345}
                ],
                "bonus_wallets": [
                    {"currency": "USD", "balance": "-0.0", "token_estimation": 0},
                    {"currency": "CNY", "balance": "10.25", "token_estimation": 5000}
                ],
                "total_costs": [
                    {"currency": "USD", "amount": "0"},
                    {"currency": "CNY", "amount": "7.10"}
                ]
            }
        }
    })
    .to_string();
    let snapshot = parse_summary(&body).expect("valid summary");
    assert_eq!(snapshot.rate_limits, None);
    assert_eq!(snapshot.extra_credits, None);
    assert_eq!(snapshot.reset_credits, None);
    assert_eq!(snapshot.plan, None);
    assert_eq!(
        snapshot.balance,
        Some(vec![WalletBalance {
            currency: "CNY".to_owned(),
            amount: 42.5,
            bonus: Some(10.25),
        }])
    );

    // Bonus-only currency and omitted integer/fraction forms (`.5`, `5.`, `-1.25`).
    let edge = serde_json::json!({
        "code": 0,
        "data": {
            "biz_code": 0,
            "biz_data": {
                "normal_wallets": [
                    {"currency": "CNY", "balance": "-1.25"}
                ],
                "bonus_wallets": [
                    {"currency": "USD", "balance": ".5"},
                    {"currency": "CNY", "balance": "5."}
                ]
            }
        }
    })
    .to_string();
    let parsed = parse_summary(&edge).expect("edge numeric strings");
    assert_eq!(
        parsed.balance,
        Some(vec![
            WalletBalance {
                currency: "CNY".to_owned(),
                amount: -1.25,
                bonus: Some(5.0),
            },
            WalletBalance {
                currency: "USD".to_owned(),
                amount: 0.0,
                bonus: Some(0.5),
            },
        ])
    );

    // Zero normal with positive bonus keeps only the bonus-bearing wallet.
    let bonus_only_active = serde_json::json!({
        "code": 0,
        "data": {
            "biz_code": 0,
            "biz_data": {
                "normal_wallets": [
                    {"currency": "USD", "balance": "0"},
                    {"currency": "CNY", "balance": "0"}
                ],
                "bonus_wallets": [
                    {"currency": "USD", "balance": "0"},
                    {"currency": "CNY", "balance": "5.0"}
                ]
            }
        }
    })
    .to_string();
    assert_eq!(
        parse_summary(&bonus_only_active).unwrap().balance,
        Some(vec![WalletBalance {
            currency: "CNY".to_owned(),
            amount: 0.0,
            bonus: Some(5.0),
        }])
    );

    // All-zero wallets collapse to the first wallet in upstream order.
    let all_zero = serde_json::json!({
        "code": 0,
        "data": {
            "biz_code": 0,
            "biz_data": {
                "normal_wallets": [
                    {"currency": "USD", "balance": "0"},
                    {"currency": "CNY", "balance": "0"}
                ],
                "bonus_wallets": [
                    {"currency": "CNY", "balance": "0"}
                ]
            }
        }
    })
    .to_string();
    assert_eq!(
        parse_summary(&all_zero).unwrap().balance,
        Some(vec![WalletBalance {
            currency: "USD".to_owned(),
            amount: 0.0,
            bonus: None,
        }])
    );

    // Multiple active wallets stay in upstream order, accepting any non-empty currency code.
    let multi = serde_json::json!({
        "code": 0,
        "data": {
            "biz_code": 0,
            "biz_data": {
                "normal_wallets": [
                    {"currency": "USD", "balance": "12.0"},
                    {"currency": "CNY", "balance": "88.0"},
                    {"currency": "EUR", "balance": "+1.5"}
                ],
                "bonus_wallets": []
            }
        }
    })
    .to_string();
    assert_eq!(
        parse_summary(&multi).unwrap().balance,
        Some(vec![
            WalletBalance {
                currency: "USD".to_owned(),
                amount: 12.0,
                bonus: None,
            },
            WalletBalance {
                currency: "CNY".to_owned(),
                amount: 88.0,
                bonus: None,
            },
            WalletBalance {
                currency: "EUR".to_owned(),
                amount: 1.5,
                bonus: None,
            },
        ])
    );
}

#[test]
fn parse_summary_maps_code_40003_to_no_credentials_and_rejects_malformed_envelopes() {
    let expired = parse_summary(r#"{"code":40003,"msg":"invalid token","data":null}"#).unwrap_err();
    assert_eq!(expired.fault(), AccountUsageFault::NoCredentials);

    for bad in [
        "not json",
        r#"{"code":500,"data":{"biz_code":0,"biz_data":{"normal_wallets":[],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":1,"biz_data":{"normal_wallets":[],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[],"bonus_wallets":[{"currency":"CNY","balance":"0.0"}]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"","balance":"1.0"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"   ","balance":"1.0"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"NaN"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"Infinity"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"1e309"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":10}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"1.0"}],"bonus_wallets":[{"currency":"CNY","balance":"bad"}]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"1e308"},{"currency":"CNY","balance":"1e308"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"-1e308"},{"currency":"CNY","balance":"-1e308"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[],"bonus_wallets":[{"currency":"CNY","balance":"1e308"},{"currency":"CNY","balance":"1e308"}]}}}"#,
    ] {
        let err = parse_summary(bad).expect_err(bad);
        assert_eq!(err.fault(), AccountUsageFault::Transient, "bad={bad}");
    }
    for overflow in [
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"1e308"},{"currency":"CNY","balance":"1e308"}],"bonus_wallets":[]}}}"#,
        r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[],"bonus_wallets":[{"currency":"CNY","balance":"1e308"},{"currency":"CNY","balance":"1e308"}]}}}"#,
    ] {
        assert!(matches!(
            parse_summary(overflow),
            Err(Error::Schema { shape: "balance" })
        ));
    }
}

#[test]
fn fetch_balance_sends_auth_header_refuses_untrusted_urls_and_redirects_and_maps_401() {
    let ok_body = r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"88.80"}],"bonus_wallets":[]}}}"#;
    let (origin, server) = serve_once("200 OK", "", ok_body);
    let snapshot = fetch_balance_with_url(
        &format!("{origin}/api/v0/users/get_user_summary"),
        TEST_TOKEN,
    )
    .expect("balance fetch");
    let request = server.join().unwrap();
    assert!(request.starts_with("GET /api/v0/users/get_user_summary HTTP/1.1"));
    assert!(
        request
            .to_ascii_lowercase()
            .contains(&format!("x-dsh-auth-token: {TEST_TOKEN}"))
    );
    assert_eq!(
        snapshot.balance,
        Some(vec![WalletBalance {
            currency: "CNY".to_owned(),
            amount: 88.8,
            bonus: None,
        }])
    );

    // HTTP 401 maps to NoCredentials and hides the token.
    let (origin, server) = serve_once("401 Unauthorized", "", TEST_TOKEN);
    let err = fetch_balance_with_url(
        &format!("{origin}/api/v0/users/get_user_summary"),
        TEST_TOKEN,
    )
    .unwrap_err();
    server.join().unwrap();
    assert_eq!(err.fault(), AccountUsageFault::NoCredentials);
    assert!(!err.to_string().contains(TEST_TOKEN));
    assert!(!format!("{err:?}").contains(TEST_TOKEN));
    let mapped = map_account_usage_probe(Err(err), AccountUsageIdentity::default(), "deepseek");
    assert!(matches!(mapped, AccountUsageProbe::NoCredentials(_)));

    // HTTP 403 and 302 stay transient Failed (never follow redirect, never drop token).
    let redirect_target = TcpListener::bind("127.0.0.1:0").unwrap();
    redirect_target.set_nonblocking(true).unwrap();
    let redirect_header = format!(
        "Location: http://{}/steal\r\n",
        redirect_target.local_addr().unwrap()
    );
    for (status, headers) in [
        ("403 Forbidden", ""),
        ("302 Found", redirect_header.as_str()),
    ] {
        let (origin, server) = serve_once(status, headers, TEST_TOKEN);
        let err = fetch_balance_with_url(
            &format!("{origin}/api/v0/users/get_user_summary"),
            TEST_TOKEN,
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(err.fault(), AccountUsageFault::Transient, "status={status}");
        assert!(!err.to_string().contains(TEST_TOKEN));
        assert!(!format!("{err:?}").contains(TEST_TOKEN));
    }
    assert!(
        matches!(
            redirect_target.accept(),
            Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock
        ),
        "balance fetch must not connect to the redirect target"
    );

    // Untrusted non-official URLs are refused without dialing.
    for url in [
        "https://evil.example/api/v0/users/get_user_summary",
        "http://platform.deepseek.com/api/v0/users/get_user_summary",
        "https://platform.deepseek.com:8443/api/v0/users/get_user_summary",
    ] {
        let err = fetch_balance_with_url(url, TEST_TOKEN).unwrap_err();
        assert_eq!(err.fault(), AccountUsageFault::NoCredentials, "url={url}");
        assert!(!err.to_string().contains(TEST_TOKEN));
    }
}
