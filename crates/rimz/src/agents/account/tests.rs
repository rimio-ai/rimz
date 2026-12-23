use super::*;
use crate::ids::AgentKind;
use jiff::SignedDuration;

#[test]
fn capacity_requires_a_read_after_the_marker_and_confirms_through_the_deadline() {
    let model = "fable";
    let stop = crate::agents::AgentTurnError {
        at: Timestamp::from_second(2_000_000_000).unwrap(),
        ..Default::default()
    };
    let marker = stop.at;
    let deadline = marker + crate::agents::model_refusal::CONFIRM_WINDOW;
    for (observed, since, confirms) in [
        (marker, false, false),
        (deadline, true, true),
        (deadline + SignedDuration::from_nanos(1), true, false),
    ] {
        let capacity = ProviderCapacity::from_windows(vec![RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(99),
            observed_at: Some(observed),
            ..Default::default()
        }]);
        assert_eq!(
            capacity.read_since(Some(model), marker),
            Some(since),
            "{observed}"
        );
        assert_eq!(
            capacity.confirms_refusal(model, &stop),
            confirms,
            "{observed}"
        );
    }
}

#[test]
fn a_stop_naming_its_refill_or_a_window_begun_after_it_confirms_no_refusal() {
    let at = Timestamp::from_second(2_000_000_000).unwrap();
    let secs = |secs: i64| at + SignedDuration::from_secs(secs);
    let observed = secs(300);
    let five_hours = SignedDuration::from_hours(5);
    let window = |used, resets_at| RateLimitWindow {
        duration_mins: Some(300),
        used_percentage: Some(used),
        resets_at,
        observed_at: Some(observed),
        ..Default::default()
    };
    let stop = |refill_at| crate::agents::AgentTurnError {
        at,
        refill_at,
        ..Default::default()
    };
    let cases = [
        (
            "a refill named, the window at 99%",
            stop(Some(secs(3_600))),
            window(99, None),
        ),
        (
            "a window begun after the stop",
            stop(None),
            window(10, Some(secs(240) + five_hours)),
        ),
        (
            "a window begun before the stop",
            stop(None),
            window(40, Some(secs(-60) + five_hours)),
        ),
        (
            "a window not started",
            stop(None),
            window(0, Some(observed + five_hours)),
        ),
        ("an undated window", stop(None), window(99, None)),
        (
            "a reset crossed since the stop",
            stop(None),
            window(40, Some(secs(120))),
        ),
        (
            "a 31-day fixed period, the stop on its first day",
            stop(None),
            RateLimitWindow {
                duration_mins: Some(30 * 24 * 60),
                fixed_period: true,
                ..window(
                    5,
                    Some(secs(-12 * 3_600) + SignedDuration::from_hours(31 * 24)),
                )
            },
        ),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(case, stop, window)| {
            let capacity = ProviderCapacity::from_windows(vec![window]);
            (case, capacity.confirms_refusal("fable", &stop))
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("a refill named, the window at 99%", false),
            ("a window begun after the stop", false),
            ("a window begun before the stop", true),
            ("a window not started", true),
            ("an undated window", true),
            ("a reset crossed since the stop", false),
            ("a 31-day fixed period, the stop on its first day", true),
        ]
    );
}

#[test]
fn a_limit_refills_at_the_later_of_the_stops_stated_refill_and_its_spent_windows() {
    let mut agent =
        crate::agents::AgentState::stub("antigravity", "agy", crate::agents::AgentStatus::Running);
    let at = agent.last_activity + SignedDuration::from_secs(1);
    let now = at + SignedDuration::from_secs(60);
    let secs = |secs: i64| now + SignedDuration::from_secs(secs);
    let window = |used, resets_at| {
        ProviderCapacity::from_windows(vec![RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(used),
            resets_at: Some(resets_at),
            ..Default::default()
        }])
    };
    let cases = [
        ("stated ahead, no reading", Some(secs(3_600)), None),
        (
            "stated ahead, a 99% read",
            Some(secs(3_600)),
            Some(window(99, secs(9_000))),
        ),
        (
            "stated before the spent window",
            Some(secs(3_600)),
            Some(window(100, secs(7_200))),
        ),
        (
            "stated after the spent window",
            Some(secs(7_200)),
            Some(window(100, secs(3_600))),
        ),
        (
            "stated passed, a window spent",
            Some(secs(-10)),
            Some(window(100, secs(3_600))),
        ),
        (
            "stated passed, no window spent",
            Some(secs(-10)),
            Some(window(99, secs(9_000))),
        ),
        (
            "none stated, a window spent",
            None,
            Some(window(100, secs(3_600))),
        ),
        ("none stated, no reading", None, None),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(case, refill_at, capacity)| {
            let mut context = crate::agents::AgentContext::new("antigravity", at);
            context.turn_error = Some(crate::agents::AgentTurnError {
                class: crate::agents::TurnErrorClass::PausedRateLimit,
                at,
                refill_at,
                ..Default::default()
            });
            agent.context = Some(context);
            (case, agent.limit_refill(capacity.as_ref(), None, now))
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("stated ahead, no reading", Some(secs(3_600))),
            ("stated ahead, a 99% read", Some(secs(3_600))),
            ("stated before the spent window", Some(secs(7_200))),
            ("stated after the spent window", Some(secs(7_200))),
            ("stated passed, a window spent", Some(secs(3_600))),
            ("stated passed, no window spent", None),
            ("none stated, a window spent", Some(secs(3_600))),
            ("none stated, no reading", None),
        ]
    );
}

#[test]
fn usage_keys_round_trip_legacy_and_scoped_text_and_reject_ambiguous_shapes() {
    for text in [
        "claude@work",
        "codex@default",
        "pi@default/anthropic/oauth",
        "pi@default/openai/oauth",
        "qwen@work/alibaba/international",
    ] {
        let parsed = text.parse::<AccountUsageKey>();
        assert!(parsed.is_ok(), "valid usage key {text}: {parsed:?}");
        let key = parsed.unwrap();
        assert_eq!(key.to_string(), text);
        let json = serde_json::to_string(&key).unwrap();
        assert_eq!(serde_json::from_str::<AccountUsageKey>(&json).unwrap(), key);
    }
    for text in [
        "pi",
        "@default",
        "pi@",
        "pi@default/anthropic",
        "pi@default//oauth",
        "pi@default/anthropic/",
        "pi@default/anthropic/oauth/extra",
    ] {
        assert!(
            text.parse::<AccountUsageKey>().is_err(),
            "invalid usage key {text}"
        );
    }
}

#[test]
fn rate_limit_paths_follow_the_cache_format_version() {
    let (_dir, runtime) = runtime();
    let version = RateLimitsCache::default().version;
    assert_eq!(
        RateLimitsCache::shared_path(&runtime),
        runtime.shared_rate_limits_path(version)
    );
    assert_eq!(
        RateLimitsCache::shared_lock(&runtime),
        runtime.shared_rate_limits_lock(version)
    );
}

#[test]
fn rate_limits_cache_skips_invalid_usage_keys_without_losing_valid_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rate_limits.json");
    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &serde_json::json!({
            "version": 7,
            "refreshed_at_ms": 123,
            "entries": {
                "pi@default/azure/openai/oauth": {"limits": {"windows": []}},
                "pi@default/anthropic/oauth": {"unknown_since_ms": 42}
            }
        }),
    )
    .unwrap();
    let cache = read_rate_limits_cache(&path);
    assert_eq!(cache.entries.len(), 1, "only the invalid key is discarded");
    assert_eq!(cache.refreshed_at_ms, 123);
    assert_eq!(
        cache.entries[&"pi@default/anthropic/oauth".parse().unwrap()].unknown_since_ms,
        Some(42)
    );
}

#[test]
fn version_six_rate_limits_are_cold_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rate_limits.json");
    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &serde_json::json!({
            "version": 6,
            "refreshed_at_ms": 123,
            "entries": {"claude@default": {"limits": {"windows": []}}}
        }),
    )
    .unwrap();
    let cache = read_rate_limits_cache(&path);
    assert!(
        cache.entries.is_empty(),
        "version 6 must not survive the scoped-key change"
    );
    assert_eq!(cache.version, 7);
}

#[test]
fn cached_usage_timestamp_reads_the_newest_scope_for_one_login() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let key: LoginKey = "pi@default".parse().unwrap();
    let limits = serde_json::json!({
        "version": 7,
        "refreshed_at_ms": 0,
        "entries": {
            "pi@default/anthropic/oauth": {
                "limits": {"windows": [{"observed_at": "2026-10-25T00:00:00Z"}]}
            },
            "pi@default/openai/oauth": {
                "limits": {"windows": [{"observed_at": "2026-10-26T00:00:00Z"}]}
            },
            "pi@work/openai/oauth": {
                "limits": {"windows": [{"observed_at": "2026-10-27T00:00:00Z"}]}
            }
        }
    });
    crate::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime),
        &limits,
    )
    .unwrap();
    assert_eq!(
        cached_usage_read_at(&runtime, &key),
        Some("2026-10-26T00:00:00Z".parse().unwrap())
    );
    std::fs::remove_file(RateLimitsCache::shared_path(&runtime)).unwrap();
    let entry = |observed_at_ms| serde_json::json!({"observed_at_ms": observed_at_ms, "ok": true});
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_credits_path(),
        &serde_json::json!({
            "refreshed_at_ms": 0,
            "logins": {"pi@default": entry(100)},
            "scoped": {
                "pi@default/anthropic/oauth": entry(200),
                "pi@default/openai/oauth": entry(300),
                "pi@work/openai/oauth": entry(400)
            }
        }),
    )
    .unwrap();
    assert_eq!(
        cached_usage_read_at(&runtime, &key),
        Some(Timestamp::from_millisecond(300).unwrap())
    );
}

#[test]
fn a_record_reads_its_recorded_login_and_an_ambiguous_legacy_shape_as_unknown() {
    use ProviderStatus::{LoggedIn, LoggedOut, Unavailable};
    use RecordedLogin as Login;
    let version_only = || {
        Some(AgentAccount {
            version: Some("2.1.0".to_owned()),
            ..Default::default()
        })
    };
    let planned = || {
        Some(AgentAccount {
            plan: Some("Max".to_owned()),
            version: Some("2.1.0".to_owned()),
            ..Default::default()
        })
    };
    for (ok, account, login, expected, why) in [
        (
            true,
            version_only(),
            Some(Login::LoggedOut),
            LoggedOut,
            "a logout that kept the version",
        ),
        (
            true,
            None,
            Some(Login::LoggedOut),
            LoggedOut,
            "a recorded logout",
        ),
        (
            true,
            version_only(),
            Some(Login::LoggedIn),
            LoggedIn,
            "a login with no facts but a version",
        ),
        (
            true,
            Some(AgentAccount::default()),
            Some(Login::LoggedIn),
            LoggedIn,
            "a login with no facts",
        ),
        (
            true,
            version_only(),
            None,
            Unavailable,
            "an older build's ambiguous record",
        ),
        (
            true,
            Some(AgentAccount::default()),
            None,
            LoggedIn,
            "an older build's login with no facts or version",
        ),
        (true, planned(), None, LoggedIn, "an older build's login"),
        (true, None, None, LoggedOut, "an older build's logout"),
        (false, planned(), None, Unavailable, "a failed probe"),
        (
            false,
            planned(),
            Some(Login::LoggedOut),
            Unavailable,
            "a failed probe behind a kept logout",
        ),
    ] {
        let record = ProviderRecord {
            consecutive_failures: 0,
            version_probed_at_ms: None,
            inputs_stamp: None,
            profile: None,
            probe_error: None,
            probed_at_ms: 1,
            ok,
            account,
            login,
            login_at_ms: None,
            stamps: Default::default(),
            live_credentials: Default::default(),
        };
        assert_eq!(
            ProviderStatus::from_record(Some(&record)),
            expected,
            "{why}"
        );
        assert_eq!(
            record.login_is_ambiguous(),
            why == "an older build's ambiguous record",
            "{why}"
        );
    }
    assert_eq!(ProviderStatus::from_record(None), Unavailable);

    let legacy: ProviderRecord =
        serde_json::from_str(r#"{"probed_at_ms":1,"ok":true,"account":null}"#).unwrap();
    assert_eq!(legacy.login, None);
    assert_eq!(legacy.probe_error, None);
    assert_eq!(
        legacy.inputs_stamp, None,
        "an older build's record has no stamp"
    );
    assert_eq!(
        serde_json::to_string(&legacy).unwrap(),
        r#"{"probed_at_ms":1,"ok":true,"account":null}"#,
        "an unrecorded login leaves the bytes an older build reads"
    );
    let stamped = ProviderRecord {
        version_probed_at_ms: None,
        inputs_stamp: Some(7),
        ..legacy.clone()
    };
    let stamped_json = r#"{"probed_at_ms":1,"ok":true,"inputs_stamp":7,"account":null}"#;
    assert_eq!(serde_json::to_string(&stamped).unwrap(), stamped_json);
    assert_eq!(
        serde_json::from_str::<ProviderRecord>(stamped_json).unwrap(),
        stamped
    );
    let recorded = ProviderRecord {
        version_probed_at_ms: None,
        probe_error: None,
        login: Some(Login::LoggedOut),
        ..legacy
    };
    assert_eq!(
        serde_json::to_string(&recorded).unwrap(),
        r#"{"probed_at_ms":1,"ok":true,"account":null,"login":"logged_out"}"#
    );
}

#[test]
fn a_failed_attempt_keeps_its_known_answer_and_launch_trusts_it_for_the_ttl() {
    use ProviderStatus::{LoggedIn, LoggedOut, Unavailable};
    use RecordedLogin as Login;
    let ttl = ACCOUNTS_TTL.as_millis() as u64;
    let record = |ok: bool, login, login_at_ms| ProviderRecord {
        consecutive_failures: u32::from(!ok),
        version_probed_at_ms: None,
        inputs_stamp: None,
        profile: None,
        probe_error: (!ok).then_some(AccountProbeError::SpawnFailed),
        probed_at_ms: 5_000,
        ok,
        account: None,
        login,
        login_at_ms,
        stamps: Default::default(),
        live_credentials: Default::default(),
    };
    let known = |login, at_ms| Some(KnownLogin { login, at_ms });

    let kept = record(false, Some(Login::LoggedOut), Some(1_000));
    assert_eq!(kept.known_login(), known(Login::LoggedOut, 1_000));
    assert_eq!(ProviderStatus::from_record(Some(&kept)), Unavailable);
    assert_eq!(
        ProviderStatus::at_launch(Some(&kept), 1_000 + ttl),
        LoggedOut
    );
    assert_eq!(
        ProviderStatus::at_launch(Some(&kept), 1_001 + ttl),
        Unavailable,
        "a kept answer older than the TTL is unknown"
    );
    let kept_in = record(false, Some(Login::LoggedIn), Some(1_000));
    assert_eq!(ProviderStatus::at_launch(Some(&kept_in), 1_000), LoggedIn);
    assert_eq!(
        record(false, Some(Login::LoggedOut), None).known_login(),
        known(Login::LoggedOut, 5_000),
        "an answer with no stamp dates from the attempt"
    );

    let never = record(false, None, None);
    assert_eq!(never.known_login(), None);
    assert_eq!(ProviderStatus::at_launch(Some(&never), 5_000), Unavailable);
    assert_eq!(ProviderStatus::at_launch(None, 5_000), Unavailable);

    let fresh = record(true, Some(Login::LoggedOut), Some(5_000));
    assert_eq!(fresh.known_login(), known(Login::LoggedOut, 5_000));
    assert_eq!(
        ProviderStatus::at_launch(Some(&fresh), 5_000 + 10 * ttl),
        LoggedOut,
        "a confident record reads as it always has, whatever its age"
    );
    let legacy_in = ProviderRecord {
        account: Some(AgentAccount::default()),
        ..record(true, None, None)
    };
    assert_eq!(legacy_in.known_login(), known(Login::LoggedIn, 5_000));
    let ambiguous = ProviderRecord {
        account: Some(AgentAccount {
            version: Some("2.1.0".to_owned()),
            ..Default::default()
        }),
        ..record(true, None, None)
    };
    assert_eq!(ambiguous.known_login(), None);

    assert_eq!(
        serde_json::to_string(&ProviderRecord {
            probe_error: None,
            ..fresh
        })
        .unwrap(),
        r#"{"probed_at_ms":5000,"ok":true,"account":null,"login":"logged_out","login_at_ms":5000}"#
    );
}

#[test]
fn launch_exhaustion_requires_positive_matching_evidence() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    for (reading, reset, duration, expected) in [
        (None, 3600, Some(300), false),
        (Some(99), 3600, Some(300), false),
        (Some(100), -1, Some(300), false),
        (Some(100), 3600, None, false),
        (Some(100), 3600, Some(300), true),
    ] {
        let capacity = ProviderCapacity::from_windows(vec![window(now, reading, reset, duration)]);
        assert_eq!(
            capacity.subscription_exhausted_for_model(now, Some("opus")),
            expected
        );
    }
    assert!(!ProviderCapacity::default().subscription_exhausted_for_model(now, Some("opus")));
    let mut model = window(now, Some(100), 3600, Some(300));
    model.scope = Some(crate::agents::RateLimitWindowScope {
        id: "model:opus".into(),
        label: "Opus".into(),
    });
    let capacity = ProviderCapacity::from_windows(vec![model]);
    assert!(capacity.subscription_exhausted_for_model(now, Some("claude-opus-4-6")));
    assert!(!capacity.subscription_exhausted_for_model(now, Some("gpt-6-astra")));
}

fn login_key(kind: &str) -> LoginKey {
    LoginKey::default_for(AgentKind::new_unchecked(kind))
}

fn window(
    now: Timestamp,
    used_percentage: Option<u8>,
    resets_in_secs: i64,
    duration_mins: Option<u32>,
) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage,
        resets_at: Some(now + SignedDuration::from_secs(resets_in_secs)),
        duration_mins,
        ..RateLimitWindow::default()
    }
}

fn runtime() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn write_cache(runtime: &RuntimePaths, cache: &RateLimitsCache) {
    crate::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(runtime),
        cache,
    )
    .unwrap();
}

#[test]
fn capacity_keeps_both_live_logins_separate() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let (_dir, runtime) = runtime();
    let accounts = toml::from_str("[claude.work]\nhome = '/srv/work'\n").unwrap();
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).unwrap();
    let mut agent = crate::agents::AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "root".into(),
        crate::agents::AgentStatus::Idle,
        now,
    );
    agent.login = Some("work".parse().unwrap());
    let logins = RoomLoginSet::new(Some(Default::default()), Some(catalog), BTreeMap::new())
        .with_agents(&[agent]);
    write_cache(
        &runtime,
        &RateLimitsCache {
            entries: [("claude@default", 0), ("claude@work", 100)]
                .into_iter()
                .map(|(key, used)| {
                    (
                        key.parse().unwrap(),
                        RateLimitCacheEntry {
                            limits: AgentRateLimits {
                                windows: vec![window(now, Some(used), 3600, Some(300))],
                            },
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            ..Default::default()
        },
    );
    let capacities = ProviderCapacity::read_all(&runtime, &logins);
    assert_eq!(capacities.len(), 2);
    let by_name: BTreeMap<_, _> = capacities
        .into_iter()
        .map(|(key, capacity)| {
            (
                key.to_string(),
                capacity.subscription_exhausted_for_model(now, None),
            )
        })
        .collect();
    assert!(!by_name["claude@default"]);
    assert!(by_name["claude@work"]);
}

#[test]
fn go_console_windows_do_not_feed_kind_wide_capacity() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let (_dir, runtime) = runtime();
    write_cache(
        &runtime,
        &RateLimitsCache {
            entries: BTreeMap::from([(
                AccountUsageKey::new(
                    login_key("opencode"),
                    ProviderAccountScope::sub_provider("opencode", "oauth"),
                ),
                RateLimitCacheEntry {
                    scope: ProviderAccountScope::sub_provider("opencode", "oauth"),
                    limits: AgentRateLimits {
                        windows: vec![window(now, Some(100), 3_600, Some(300))],
                    },
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    );
    assert!(ProviderCapacity::read(&runtime, &login_key("opencode")).is_none());
    assert!(ProviderCapacity::read_all(&runtime, &RoomLoginSet::native()).is_empty());
}

#[test]
fn display_label_asks_the_adapter_before_naming_raw_scope_parts() {
    let label = |kind: &str, scope: ProviderAccountScope| {
        ProviderAccountBinding::new(scope, "owner".to_owned())
            .unwrap()
            .display_label(kind)
    };
    let alibaba = |region| ProviderAccountScope::sub_provider("alibaba", region);
    assert_eq!(label("qwen", alibaba("china")), "Qwen Alibaba China");
    assert_eq!(
        label("qwen", alibaba("international")),
        "Qwen Alibaba International"
    );
    assert_eq!(
        label(
            "codex",
            ProviderAccountScope::sub_provider("openai", "oauth")
        ),
        "codex openai oauth"
    );
    assert_eq!(
        label("unregistered", ProviderAccountScope::KindWide),
        "unregistered"
    );
}

#[test]
fn sub_provider_windows_require_an_exact_binding_for_launch_controls() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let scope = ProviderAccountScope::sub_provider("alibaba", "international");
    let binding = ProviderAccountBinding::new(scope.clone(), "owner".to_owned()).unwrap();
    let other = ProviderAccountBinding::new(scope.clone(), "other".to_owned()).unwrap();
    let usage_key = AccountUsageKey::new(login_key("qwen"), scope.clone());
    let mut cache = RateLimitsCache {
        entries: BTreeMap::from([(
            usage_key.clone(),
            RateLimitCacheEntry {
                scope,
                reset_spotted_at_ms: None,
                account_key: Some("owner".to_owned()),
                limits: AgentRateLimits {
                    windows: vec![
                        window(now, Some(20), 3_600, Some(300)),
                        window(now, Some(50), 2 * 86_400, Some(7 * 24 * 60)),
                        window(now, Some(20), 20 * 86_400, Some(30 * 24 * 60)),
                    ],
                },
                bound_limits: Some(AgentRateLimits {
                    windows: vec![
                        window(now, Some(20), 3_600, Some(300)),
                        window(now, Some(50), 2 * 86_400, Some(7 * 24 * 60)),
                        window(now, Some(100), 20 * 86_400, Some(30 * 24 * 60)),
                    ],
                }),
                pending: Vec::new(),
                unknown_since_ms: None,
            },
        )]),
        ..Default::default()
    };
    let (_dir, runtime) = runtime();
    write_cache(&runtime, &cache);
    assert!(ProviderCapacity::read(&runtime, &login_key("qwen")).is_none());
    assert!(ProviderCapacity::read_all(&runtime, &RoomLoginSet::native()).is_empty());
    let capacity = ProviderCapacity::read_bound(&runtime, &login_key("qwen"), &binding).unwrap();
    assert!(capacity.spent_window(now).is_some());
    assert!(ProviderCapacity::read_bound(&runtime, &login_key("qwen"), &other).is_none());
    let reason = provider_budget_gate(&runtime, &login_key("qwen"), &binding, now).unwrap();
    assert!(reason.contains("Qwen Alibaba International mo window exhausted"));
    assert!(!reason.contains("owner"));

    let mut entry = cache.entries.remove(&usage_key).unwrap();
    entry.scope = ProviderAccountScope::KindWide;
    entry.account_key = None;
    cache.entries.insert(login_key("qwen").into(), entry);
    write_cache(&runtime, &cache);
    assert!(ProviderCapacity::read(&runtime, &login_key("qwen")).is_some());
    assert!(
        ProviderCapacity::read_all(&runtime, &RoomLoginSet::native())
            .contains_key(&login_key("qwen"))
    );
}

#[test]
fn temporal_policy_fails_closed_for_incomplete_or_durationless_readings() {
    let now = Timestamp::from_second(1_000_000).unwrap();
    let mut named = window(now, Some(100), 86_400, Some(60));
    named.scope = Some(crate::agents::RateLimitWindowScope {
        id: "build_minutes".to_owned(),
        label: "bld".to_owned(),
    });
    let capacity = ProviderCapacity::from_windows(vec![named]);
    assert_eq!(capacity.latest_spent_window_reset(now), None);
    assert!(!capacity.subscription_budget_available(now));

    let durationless = ProviderCapacity::from_windows(vec![window(now, Some(100), 86_400, None)]);
    assert_eq!(durationless.latest_spent_window_reset(now), None);
    assert!(!durationless.subscription_budget_available(now));
}

#[test]
fn cache_read_cold_drops_corrupt_and_unknown_versions() {
    let (_dir, runtime) = runtime();
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .is_empty()
    );
    std::fs::write(RateLimitsCache::shared_path(&runtime), b"not-json").unwrap();
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .is_empty()
    );
    let cache = RateLimitsCache {
        version: RateLimitsCache::default().version + 1,
        entries: BTreeMap::from([(login_key("claude").into(), Default::default())]),
        ..Default::default()
    };
    write_cache(&runtime, &cache);
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .is_empty()
    );
    write_cache(
        &runtime,
        &RateLimitsCache {
            version: 5,
            entries: BTreeMap::from([(login_key("qwen").into(), Default::default())]),
            ..Default::default()
        },
    );
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .is_empty(),
        "v5 caches are kind-keyed, so their schema must cold-drop"
    );
}

#[test]
fn usage_reading_age_uses_cache_readers_and_credits_fallback() {
    let (_dir, runtime) = runtime();
    let key = login_key("codex");
    let stamp = Timestamp::from_millisecond(2_000_000_000_000).unwrap();
    let credits = crate::agents::credits::CreditsCache {
        logins: BTreeMap::from([(
            key.clone(),
            crate::agents::credits::ProviderCreditsEntry {
                observed_at_ms: stamp.as_millisecond() as u64,
                ok: true,
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.shared_credits_path(), &credits)
        .unwrap();
    assert_eq!(cached_usage_read_at(&runtime, &key), Some(stamp));
    let newer = stamp + SignedDuration::from_secs(60);
    let mut cache = RateLimitsCache {
        entries: BTreeMap::from([(
            key.clone().into(),
            RateLimitCacheEntry {
                limits: crate::agents::AgentRateLimits {
                    windows: vec![RateLimitWindow {
                        observed_at: Some(newer),
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    write_cache(&runtime, &cache);
    assert_eq!(cached_usage_read_at(&runtime, &key), Some(newer));
    cache.version += 1;
    write_cache(&runtime, &cache);
    assert_eq!(cached_usage_read_at(&runtime, &key), Some(stamp));
    assert_eq!(cached_usage_read_at(&runtime, &login_key("claude")), None);
}

#[test]
fn usage_reading_age_takes_only_a_successful_credits_read_since_the_identity_floor() {
    let (_dir, runtime) = runtime();
    let key = login_key("codex");
    let floor_ms = 2_000_000_000_000;
    let accounts = AccountsCache {
        logins: BTreeMap::from([(
            key.clone(),
            ProviderRecord {
                stamps: AccountStamps {
                    floor_at_ms: Some(floor_ms),
                    ..Default::default()
                },
                ..Default::default()
            },
        )]),
    };
    let path = runtime.shared_accounts_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&accounts).unwrap()).unwrap();
    let read_at = |ok, observed_at_ms| {
        let credits = crate::agents::credits::CreditsCache {
            logins: BTreeMap::from([(
                key.clone(),
                crate::agents::credits::ProviderCreditsEntry {
                    observed_at_ms,
                    ok,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        crate::disk::atomic::write_temp_then_rename_cache(&runtime.shared_credits_path(), &credits)
            .unwrap();
        cached_usage_read_at(&runtime, &key).map(|at| at.as_millisecond() as u64)
    };
    assert_eq!(
        [
            ("claimed", read_at(false, 0)),
            ("failed", read_at(false, floor_ms + 1)),
            ("before the floor", read_at(true, floor_ms - 1)),
            ("at the floor", read_at(true, floor_ms)),
        ],
        [
            ("claimed", None),
            ("failed", None),
            ("before the floor", None),
            ("at the floor", Some(floor_ms)),
        ]
    );
}

#[test]
fn model_capacity_matches_only_the_model_family() {
    let now = Timestamp::from_second(1_000_000).unwrap();
    let reset = now + SignedDuration::from_secs(3_600);
    let mut scoped = window(now, Some(100), 3_600, Some(300));
    scoped.scope = Some(crate::agents::RateLimitWindowScope {
        id: "model:fable".to_owned(),
        label: "Fable".to_owned(),
    });
    let capacity =
        ProviderCapacity::from_windows(vec![window(now, Some(20), 3_600, Some(300)), scoped]);
    for (model, matches) in [
        (Some("claude-fable-5-1"), true),
        (Some("claude-fable-5-1[1m]"), true),
        (Some("claude-fable-5-1-20260801"), true),
        (Some("claude-opus-4-8"), false),
        (Some("Fable 5.1@high"), true),
        (Some("fable"), true),
        (Some("fable[1m]"), true),
        (Some("fAbLe"), true),
        (Some("Fablework"), false),
        (Some("Opus 4.6"), false),
        (Some("opus[1m]"), false),
        (None, false),
    ] {
        assert_eq!(
            capacity.latest_spent_window_reset_for_model(now, model),
            matches.then_some(reset),
            "{model:?}"
        );
        assert_eq!(
            capacity.subscription_budget_available_for_model(now, model),
            !matches,
            "{model:?}"
        );
        assert!(capacity.subscription_budget_available_for_model(reset, model));
    }
    assert_eq!(capacity.latest_spent_window_reset(now), None);
    assert!(capacity.subscription_budget_available(now));
}

#[test]
fn known_unused_counts_lifted_windows_but_requires_unused_enforced_windows() {
    let now = Timestamp::from_second(1_000_000).unwrap();
    let lifted = RateLimitWindow {
        duration_mins: Some(300),
        source: crate::agents::context::WindowSource::Authoritative,
        lifted: true,
        ..Default::default()
    };
    let unused = ProviderCapacity::from_windows(vec![
        lifted.clone(),
        window(now, Some(0), 86_400, Some(10_080)),
    ]);
    assert!(
        unused.known_unused(now),
        "a lifted window has no clock to start"
    );
    let observed = now - SignedDuration::from_mins(10);
    let aged_unstarted = ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(1),
        observed_at: Some(observed),
        resets_at: Some(observed + SignedDuration::from_secs(300 * 60)),
        duration_mins: Some(300),
        ..Default::default()
    }]);
    assert!(
        aged_unstarted.known_unused(now),
        "a cached unstarted window stays unused past the grace period"
    );
    for used in [Some(40), None] {
        let capacity = ProviderCapacity::from_windows(vec![
            lifted.clone(),
            window(now, used, 86_400, Some(10_080)),
        ]);
        assert!(!capacity.known_unused(now), "used or unknown 7d: {used:?}");
    }
    assert!(!ProviderCapacity::default().known_unused(now));
}

#[test]
fn spent_reset_and_available_capacity_use_projected_windows() {
    let now = Timestamp::from_second(1_000_000).unwrap();
    let spent = ProviderCapacity::from_windows(vec![window(now, Some(100), 3_600, Some(300))]);
    assert_eq!(
        spent.latest_spent_window_reset(now),
        Some(now + SignedDuration::from_secs(3_600))
    );
    assert!(!spent.subscription_budget_available(now));

    let available = ProviderCapacity::from_windows(vec![window(now, Some(20), 3_600, Some(300))]);
    assert_eq!(available.latest_spent_window_reset(now), None);
    assert!(available.subscription_budget_available(now));
}

#[test]
fn window_span_parses_displays_and_refuses_unknown_spans() {
    for (raw, span) in [("5h", WindowSpan::FiveHour), ("7d", WindowSpan::SevenDay)] {
        assert_eq!(raw.parse::<WindowSpan>(), Ok(span));
        assert_eq!(span.to_string(), raw);
    }
    assert_eq!(WindowSpan::FiveHour.minutes(), 5 * 60);
    assert_eq!(WindowSpan::SevenDay.minutes(), 7 * 24 * 60);
    for raw in ["1h", "5H", "", "300"] {
        let error = raw.parse::<WindowSpan>().unwrap_err();
        assert!(error.contains("use 5h or 7d"), "{raw}: {error}");
    }
}

#[test]
fn window_of_span_selects_the_unscoped_window_projected_at_now() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let five_hours = WindowSpan::FiveHour.minutes();
    let week = WindowSpan::SevenDay.minutes();
    let mut model = window(now, Some(90), 3_600, Some(five_hours));
    model.scope = Some(crate::agents::RateLimitWindowScope {
        id: "model:opus".into(),
        label: "Opus".into(),
    });
    let capacity = ProviderCapacity::from_windows(vec![
        model,
        window(now, Some(40), 3_600, Some(five_hours)),
        window(now, Some(70), -60, Some(week)),
    ]);
    let five = capacity.window_of_span(WindowSpan::FiveHour, now).unwrap();
    assert_eq!(
        five.used_percentage,
        Some(40),
        "the model sub-cap never matches"
    );
    assert_eq!(five.resets_at, Some(now + SignedDuration::from_secs(3_600)));
    let seven = capacity.window_of_span(WindowSpan::SevenDay, now).unwrap();
    assert_eq!(
        seven.used_percentage,
        Some(0),
        "a passed reset projects to a fresh window"
    );
    assert!(seven.not_started(now));
    let only_five =
        ProviderCapacity::from_windows(vec![window(now, Some(1), 60, Some(five_hours))]);
    assert_eq!(only_five.window_of_span(WindowSpan::SevenDay, now), None);
    assert_eq!(
        ProviderCapacity::default().window_of_span(WindowSpan::FiveHour, now),
        None
    );
    let twin_weeks = ProviderCapacity::from_windows(vec![
        window(now, Some(25), 3_600, Some(week)),
        window(now, Some(10), 3_600, Some(week)),
    ]);
    assert_eq!(
        twin_weeks
            .window_of_span(WindowSpan::SevenDay, now)
            .unwrap()
            .used_percentage,
        Some(10)
    );
}

#[test]
fn window_reading_projects_clocks_placeholders_and_longer_window_limits() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let at = |secs: i64| now + SignedDuration::from_secs(secs);
    let five_hours = WindowSpan::FiveHour.minutes();
    let week = WindowSpan::SevenDay.minutes();
    let month = 30 * 24 * 60;
    let raw = |mins: u32, used: Option<u8>, resets_at: Option<Timestamp>| RateLimitWindow {
        used_percentage: used,
        resets_at,
        duration_mins: Some(mins),
        observed_at: Some(at(-60)),
        ..RateLimitWindow::default()
    };
    let reading = |remaining, resets_at, lifted, clock| {
        Some(ProjectedWindow {
            remaining_percentage: remaining,
            resets_at,
            lifted,
            clock,
        })
    };

    let cases: Vec<(
        &str,
        Vec<RateLimitWindow>,
        WindowSpan,
        Option<ProjectedWindow>,
    )> = vec![
        (
            "active running",
            vec![raw(five_hours, Some(40), Some(at(3_600)))],
            WindowSpan::FiveHour,
            reading(Some(60), Some(at(3_600)), false, Some(WindowClock::Running)),
        ),
        (
            "spent running",
            vec![raw(five_hours, Some(100), Some(at(3_600)))],
            WindowSpan::FiveHour,
            reading(Some(0), Some(at(3_600)), false, Some(WindowClock::Running)),
        ),
        (
            "not started fresh sliding",
            vec![RateLimitWindow {
                observed_at: Some(at(-30)),
                ..raw(five_hours, Some(1), Some(at(-30 + 5 * 3_600)))
            }],
            WindowSpan::FiveHour,
            reading(Some(100), None, false, Some(WindowClock::NotStarted)),
        ),
        (
            "not started codex 99% placeholder",
            vec![raw(five_hours, Some(99), None)],
            WindowSpan::FiveHour,
            reading(Some(100), None, false, Some(WindowClock::NotStarted)),
        ),
        (
            "not started antigravity just_reset placeholder",
            vec![raw(five_hours, Some(0), None)],
            WindowSpan::FiveHour,
            reading(Some(100), None, false, Some(WindowClock::NotStarted)),
        ),
        (
            "lapsed sliding from spent",
            vec![raw(five_hours, Some(100), Some(at(-300)))],
            WindowSpan::FiveHour,
            reading(Some(100), None, false, Some(WindowClock::Lapsed)),
        ),
        (
            "lapsed sliding at exact boundary",
            vec![raw(week, Some(70), Some(now))],
            WindowSpan::SevenDay,
            reading(Some(100), None, false, Some(WindowClock::Lapsed)),
        ),
        (
            "lapsed fixed period steps forward",
            vec![RateLimitWindow {
                fixed_period: true,
                ..raw(week, Some(80), Some(at(-60)))
            }],
            WindowSpan::SevenDay,
            reading(
                Some(100),
                Some(at(-60 + 7 * 86_400)),
                false,
                Some(WindowClock::Lapsed),
            ),
        ),
        (
            "active fixed period at zero usage",
            vec![RateLimitWindow {
                fixed_period: true,
                ..raw(week, Some(0), Some(at(7 * 86_400)))
            }],
            WindowSpan::SevenDay,
            reading(
                Some(100),
                Some(at(7 * 86_400)),
                false,
                Some(WindowClock::Running),
            ),
        ),
        (
            "lifted ignores usage and reset",
            vec![RateLimitWindow {
                lifted: true,
                ..raw(five_hours, Some(100), Some(at(3_600)))
            }],
            WindowSpan::FiveHour,
            reading(Some(100), None, true, None),
        ),
        (
            "bare unknown without spent longer window",
            vec![
                raw(five_hours, None, None),
                raw(week, Some(40), Some(at(86_400))),
            ],
            WindowSpan::FiveHour,
            reading(None, None, false, None),
        ),
        (
            "unknown usage with future reset keeps reset without clock",
            vec![raw(week, None, Some(at(86_400)))],
            WindowSpan::SevenDay,
            reading(None, Some(at(86_400)), false, None),
        ),
        (
            "undated spent has zero remaining and no clock",
            vec![raw(five_hours, Some(100), None)],
            WindowSpan::FiveHour,
            reading(Some(0), None, false, None),
        ),
        (
            "antigravity bare 5h forced spent by spent 7d",
            vec![
                raw(five_hours, None, None),
                raw(week, Some(100), Some(at(3 * 86_400))),
            ],
            WindowSpan::FiveHour,
            reading(Some(0), None, false, None),
        ),
        (
            "antigravity bare 5h recovers to unknown once 7d lapses",
            vec![
                raw(five_hours, None, None),
                raw(week, Some(100), Some(at(-60))),
            ],
            WindowSpan::FiveHour,
            reading(None, None, false, None),
        ),
        (
            "unspent running 5h forced spent by spent 7d drops non-refilling reset",
            vec![
                raw(five_hours, Some(20), Some(at(3_600))),
                raw(week, Some(100), Some(at(3 * 86_400))),
            ],
            WindowSpan::FiveHour,
            reading(Some(0), None, false, Some(WindowClock::Running)),
        ),
        (
            "lapsed 5h forced spent by spent 7d keeps lapsed clock",
            vec![
                raw(five_hours, Some(80), Some(at(-300))),
                raw(week, Some(100), Some(at(3 * 86_400))),
            ],
            WindowSpan::FiveHour,
            reading(Some(0), None, false, Some(WindowClock::Lapsed)),
        ),
        (
            "not started 5h forced spent by spent 7d keeps not_started clock",
            vec![
                raw(five_hours, Some(99), None),
                raw(week, Some(100), Some(at(3 * 86_400))),
            ],
            WindowSpan::FiveHour,
            reading(Some(0), None, false, Some(WindowClock::NotStarted)),
        ),
        (
            "already spent 5h keeps its own later reset beside spent 7d",
            vec![
                raw(five_hours, Some(100), Some(at(3 * 3_600))),
                raw(week, Some(100), Some(at(3_600))),
            ],
            WindowSpan::FiveHour,
            reading(
                Some(0),
                Some(at(3 * 3_600)),
                false,
                Some(WindowClock::Running),
            ),
        ),
        (
            "spent 30d forces 7d spent",
            vec![
                raw(week, Some(30), Some(at(2 * 86_400))),
                raw(month, Some(100), Some(at(10 * 86_400))),
            ],
            WindowSpan::SevenDay,
            reading(Some(0), None, false, Some(WindowClock::Running)),
        ),
        (
            "lifted spent 7d does not force 5h spent",
            vec![
                raw(five_hours, Some(20), Some(at(3_600))),
                RateLimitWindow {
                    lifted: true,
                    ..raw(week, Some(100), Some(at(3 * 86_400)))
                },
            ],
            WindowSpan::FiveHour,
            reading(Some(80), Some(at(3_600)), false, Some(WindowClock::Running)),
        ),
        (
            "spent model sub-cap neither matches nor forces unscoped 5h",
            vec![
                raw(five_hours, Some(20), Some(at(3_600))),
                RateLimitWindow {
                    scope: Some(crate::agents::RateLimitWindowScope {
                        id: "model:opus".into(),
                        label: "Opus".into(),
                    }),
                    ..raw(week, Some(100), Some(at(3 * 86_400)))
                },
            ],
            WindowSpan::FiveHour,
            reading(Some(80), Some(at(3_600)), false, Some(WindowClock::Running)),
        ),
        (
            "duplicate unscoped span reads last",
            vec![
                raw(week, Some(80), Some(at(3_600))),
                raw(week, Some(15), Some(at(7_200))),
            ],
            WindowSpan::SevenDay,
            reading(Some(85), Some(at(7_200)), false, Some(WindowClock::Running)),
        ),
        (
            "absent span returns none",
            vec![raw(five_hours, Some(20), Some(at(3_600)))],
            WindowSpan::SevenDay,
            None,
        ),
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|(name, windows, span, _)| {
            (
                *name,
                ProviderCapacity::from_windows(windows.clone()).window_reading(*span, now),
            )
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(name, _, _, expected)| (*name, *expected))
        .collect();
    assert_eq!(actual, expected);

    let both = ProviderCapacity::from_windows(vec![
        raw(five_hours, None, None),
        raw(week, Some(100), Some(at(3 * 86_400))),
    ])
    .window_readings(now);
    assert_eq!(
        both,
        ProjectedWindows {
            five_hour: reading(Some(0), None, false, None),
            seven_day: reading(
                Some(0),
                Some(at(3 * 86_400)),
                false,
                Some(WindowClock::Running)
            ),
        }
    );
}

#[test]
fn from_rate_limits_cache_matches_scope_and_applies_identity_floor() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let key: LoginKey = "pi@default".parse().unwrap();
    let scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let before = now - SignedDuration::from_secs(120);
    let after = now - SignedDuration::from_secs(10);
    let floor_ms = (now - SignedDuration::from_secs(60)).as_millisecond() as u64;
    let stamped = |mins, used, obs| RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(now + SignedDuration::from_secs(3_600)),
        duration_mins: Some(mins),
        observed_at: Some(obs),
        ..RateLimitWindow::default()
    };
    let mut cache = RateLimitsCache::default();
    cache.entries.insert(
        AccountUsageKey::new(key.clone(), scope.clone()),
        RateLimitCacheEntry {
            scope: scope.clone(),
            limits: AgentRateLimits {
                windows: vec![stamped(300, 90, before), stamped(10_080, 25, after)],
            },
            ..Default::default()
        },
    );

    assert_eq!(
        ProviderCapacity::from_rate_limits_cache(
            &cache,
            &key,
            &ProviderAccountScope::KindWide,
            None,
        ),
        None
    );

    let capacity =
        ProviderCapacity::from_rate_limits_cache(&cache, &key, &scope, Some(floor_ms)).unwrap();
    assert_eq!(capacity.window_reading(WindowSpan::FiveHour, now), None);
    assert_eq!(
        capacity
            .window_reading(WindowSpan::SevenDay, now)
            .and_then(|reading| reading.remaining_percentage),
        Some(75)
    );

    let future_floor_ms = (now + SignedDuration::from_secs(60)).as_millisecond() as u64;
    let floored =
        ProviderCapacity::from_rate_limits_cache(&cache, &key, &scope, Some(future_floor_ms));
    assert_eq!(floored, Some(ProviderCapacity::default()));
}

#[test]
fn a_standing_refusal_vetoes_its_model_on_its_login_only() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let (_dir, runtime) = runtime();
    let unspent = |used| RateLimitCacheEntry {
        limits: AgentRateLimits {
            windows: vec![window(now, Some(used), 3_600, Some(300))],
        },
        ..Default::default()
    };
    write_cache(
        &runtime,
        &RateLimitsCache {
            entries: [("claude@default", 20), ("claude@work", 20)]
                .into_iter()
                .map(|(key, used)| (key.parse().unwrap(), unspent(used)))
                .collect(),
            ..Default::default()
        },
    );
    let refusals = |succeeded: &str| {
        format!(
            r#"{{"logins":{{"claude@default":{{"fable 5.2":{{"refused_at":"2033-05-18T03:00:00Z"{succeeded},"label":"Fable 5.2 requires usage credits."}}}}}}}}"#
        )
    };
    std::fs::write(runtime.shared_model_refusals_path(), refusals("")).unwrap();
    let default = login_key("claude");
    let capacity = ProviderCapacity::read(&runtime, &default).unwrap();
    for (model, refused) in [
        (Some("claude-fable-5-2"), true),
        (Some("claude-fable-5-2-20260801"), true),
        (Some("Fable 5.2 (1M context)"), true),
        (Some("fable"), true),
        (Some("claude-fable-5-5"), false),
        (Some("claude-opus-4-8"), false),
        (None, false),
    ] {
        assert_eq!(capacity.model_exhausted(now, model), refused, "{model:?}");
        assert_eq!(
            capacity.subscription_exhausted_for_model(now, model),
            refused,
            "{model:?}"
        );
        assert_eq!(
            capacity.subscription_budget_available_for_model(now, model),
            !refused,
            "{model:?}"
        );
        assert_eq!(
            capacity.latest_spent_window_reset_for_model(now, model),
            None
        );
    }
    assert_eq!(
        capacity
            .refusal(Some("claude-fable-5-2"))
            .and_then(|refusal| refusal.label.as_deref()),
        Some("Fable 5.2 requires usage credits.")
    );

    std::fs::write(
        runtime.shared_model_refusals_path(),
        r#"{"logins":{"claude@default":{"fable plan":{"refused_at":"2033-05-18T03:00:00Z"}}}}"#,
    )
    .unwrap();
    let unversioned = ProviderCapacity::read(&runtime, &default).unwrap();
    assert!(!unversioned.model_refused(Some("fable")));
    std::fs::write(runtime.shared_model_refusals_path(), refusals("")).unwrap();

    let mut agent = crate::agents::AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "root".into(),
        crate::agents::AgentStatus::Idle,
        now,
    );
    agent.model = Some("claude-opus-4-8".to_owned());
    agent.context = Some(crate::agents::AgentContext {
        model_id: Some("claude-fable-5-2".to_owned()),
        ..Default::default()
    });
    assert!(capacity.window_spent(&agent, now));
    assert!(capacity.compaction_blocked(&agent, now, || true));
    assert!(ProviderCapacity::login_window_spent(&runtime, &agent, now));
    assert!(ProviderCapacity::login_compaction_blocked(
        &runtime, &agent, now
    ));
    let mut moved = agent.clone();
    moved.context = None;
    assert!(!capacity.window_spent(&moved, now));
    assert!(!capacity.compaction_blocked(&moved, now, || false));

    let mut work = agent.clone();
    work.login = Some("work".parse().unwrap());
    assert!(!ProviderCapacity::login_window_spent(&runtime, &work, now));
    let accounts = toml::from_str("[claude.work]\nhome = '/srv/work'\n").unwrap();
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).unwrap();
    let logins = RoomLoginSet::new(Some(Default::default()), Some(catalog), BTreeMap::new())
        .with_agents(&[agent.clone(), work]);
    let all = ProviderCapacity::read_all(&runtime, &logins);
    assert!(all[&default].model_refused(Some("claude-fable-5-2")));
    assert!(!all[&"claude@work".parse().unwrap()].model_refused(Some("claude-fable-5-2")));

    std::fs::write(
        runtime.shared_model_refusals_path(),
        refusals(r#","succeeded_at":"2033-05-18T03:05:00Z""#),
    )
    .unwrap();
    let cleared = ProviderCapacity::read(&runtime, &default).unwrap();
    assert!(!cleared.model_refused(Some("claude-fable-5-2")));
    assert!(cleared.refusal(Some("claude-fable-5-2")).is_some());
    assert!(!cleared.window_spent(&agent, now));
    std::fs::write(runtime.shared_model_refusals_path(), "{not json").unwrap();
    let unreadable = ProviderCapacity::read(&runtime, &default).unwrap();
    assert!(!unreadable.model_refused(Some("claude-fable-5-2")));
    assert!(!unreadable.window_spent(&agent, now));
}

#[test]
fn a_bare_alias_reads_a_standing_version_ahead_of_its_own_cleared_record() {
    let (_dir, runtime) = runtime();
    write_cache(
        &runtime,
        &RateLimitsCache {
            entries: [(
                "claude@default".parse().unwrap(),
                RateLimitCacheEntry::default(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    std::fs::write(
        runtime.shared_model_refusals_path(),
        r#"{"logins":{"claude@default":{
            "fable":{"refused_at":"2033-05-18T03:00:00Z","succeeded_at":"2033-05-18T03:05:00Z"},
            "fable 5.2":{"refused_at":"2033-05-18T04:00:00Z","label":"refused again"}}}}"#,
    )
    .unwrap();
    let capacity = ProviderCapacity::read(&runtime, &login_key("claude")).unwrap();
    assert!(
        capacity.model_refused(Some("fable")),
        "the standing version wins"
    );
    assert_eq!(
        capacity
            .refusal(Some("fable"))
            .and_then(|refusal| refusal.label.as_deref()),
        Some("refused again")
    );
    assert!(capacity.model_refused(Some("claude-fable-5-2")));
    assert!(
        !capacity.model_refused(Some("claude-fable-5-5")),
        "a sibling version with neither its own record nor a standing family alias"
    );

    std::fs::write(
        runtime.shared_model_refusals_path(),
        r#"{"logins":{"claude@default":{
            "fable":{"refused_at":"2033-05-18T03:00:00Z","label":"alias refused"},
            "fable 5.2":{"refused_at":"2033-05-18T02:00:00Z","succeeded_at":"2033-05-18T02:30:00Z"}}}}"#,
    )
    .unwrap();
    let capacity = ProviderCapacity::read(&runtime, &login_key("claude")).unwrap();
    for model in ["claude-fable-5-2", "claude-fable-5-5"] {
        assert_eq!(
            capacity
                .refusal(Some(model))
                .filter(|refusal| refusal.stands())
                .and_then(|refusal| refusal.label.as_deref()),
            Some("alias refused"),
            "{model}"
        );
    }
}

#[test]
fn a_standing_refusal_vetoes_with_no_rate_limit_entry_for_its_login() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let (_dir, runtime) = runtime();
    std::fs::write(
        runtime.shared_model_refusals_path(),
        r#"{"logins":{"claude@default":{"fable 5.2":{"refused_at":"2033-05-18T03:00:00Z"}}}}"#,
    )
    .unwrap();
    let default = login_key("claude");
    let capacity = ProviderCapacity::read(&runtime, &default).expect("the record alone reads");
    assert!(capacity.model_exhausted(now, Some("claude-fable-5-2")));
    let agent = crate::agents::AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "root".into(),
        crate::agents::AgentStatus::Idle,
        now,
    );
    let logins =
        RoomLoginSet::new(Some(Default::default()), None, BTreeMap::new()).with_agents(&[agent]);
    let all = ProviderCapacity::read_all(&runtime, &logins);
    assert!(all[&default].model_refused(Some("claude-fable-5-2")));
}

#[test]
fn capacity_drops_windows_read_before_the_identity_floor() {
    let floor = Timestamp::from_second(2_000_000_000).unwrap();
    let (_dir, runtime) = runtime();
    let window = |mins: u32, observed: Timestamp| RateLimitWindow {
        duration_mins: Some(mins),
        used_percentage: Some(100),
        observed_at: Some(observed),
        resets_at: Some(floor + SignedDuration::from_hours(4)),
        ..Default::default()
    };
    write_cache(
        &runtime,
        &RateLimitsCache {
            entries: [(
                "claude@default".parse().unwrap(),
                RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![
                            window(300, floor - SignedDuration::from_hours(1)),
                            window(10_080, floor + SignedDuration::from_mins(1)),
                        ],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    let accounts = AccountsCache {
        logins: BTreeMap::from([(
            login_key("claude"),
            ProviderRecord {
                stamps: AccountStamps {
                    floor_at_ms: Some(floor.as_millisecond() as u64),
                    ..Default::default()
                },
                ..Default::default()
            },
        )]),
    };
    let path = runtime.shared_accounts_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&accounts).unwrap()).unwrap();
    let durations = |capacity: &ProviderCapacity| -> Vec<_> {
        capacity
            .windows
            .iter()
            .map(|window| window.duration_mins)
            .collect()
    };
    let capacity = ProviderCapacity::read(&runtime, &login_key("claude")).unwrap();
    assert_eq!(durations(&capacity), [Some(10_080)]);
    let all = ProviderCapacity::read_all(&runtime, &RoomLoginSet::native());
    assert_eq!(durations(&all[&login_key("claude")]), [Some(10_080)]);
    assert_eq!(
        cached_usage_read_at(&runtime, &login_key("claude")),
        Some(floor + SignedDuration::from_mins(1))
    );
}

#[test]
fn legacy_series_prefixed_refusal_record_still_vetoes_new_key() {
    let (_dir, runtime) = runtime();
    let codex = login_key("codex");
    std::fs::write(
        runtime.shared_model_refusals_path(),
        r#"{"logins":{"codex@default":{"gpt 6.2 sol":{"refused_at":"2033-05-18T03:00:00Z","label":"Sol 6.2 unavailable"}}}}"#,
    )
    .unwrap();
    let capacity = ProviderCapacity::read(&runtime, &codex).expect("legacy refusal reads");
    assert_eq!(
        crate::agents::model_refusal::model_key("gpt-6.2-sol"),
        "gpt 6.2 sol"
    );
    assert!(
        capacity.model_refused(Some("gpt-6.2-sol")),
        "legacy `gpt 6.2 sol` record must veto `gpt-6.2-sol`"
    );
    assert!(
        capacity.model_refused(Some("sol 6.2")),
        "legacy `gpt 6.2 sol` record must veto `sol 6.2`"
    );
    assert!(
        !capacity.model_refused(Some("gpt-6.3-sol")),
        "sibling version must not be vetoed by legacy `gpt 6.2 sol`"
    );

    let mut refusals =
        crate::agents::model_refusal::ModelRefusals::read(&runtime.shared_model_refusals_path());
    let cleared = refusals.raise_succeeded(
        &codex,
        &crate::agents::model_refusal::model_key("gpt-6.2-sol"),
        Timestamp::from_second(2_000_000_000).unwrap(),
    );
    assert!(
        cleared,
        "clean turn on `sol 6.2` clears legacy `gpt 6.2 sol`"
    );
    assert!(
        !refusals.logins[&codex]["gpt 6.2 sol"].stands(),
        "legacy record no longer stands after clean turn"
    );
}

#[test]
fn refusal_records_round_trip_veto_stand_and_clear_across_model_shapes() {
    use crate::agents::model_refusal::{ModelRefusals, model_key};
    use crate::agents::{AgentContext, AgentState, AgentStatus, AgentTurnError, TurnErrorClass};

    let t1 = Timestamp::from_second(2_000_000_100).unwrap();
    let t2 = Timestamp::from_second(2_000_000_200).unwrap();
    let t3 = Timestamp::from_second(2_000_000_300).unwrap();
    let now = Timestamp::from_second(2_000_000_350).unwrap();
    let login = login_key("claude");

    let limit_agent = |model: &str, at: Timestamp| {
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "root".into(),
            AgentStatus::Success,
            at - SignedDuration::from_secs(50),
        );
        agent.model = Some(model.to_owned());
        agent.ping_opened_at = Some(at - SignedDuration::from_secs(10));
        agent.context = Some(AgentContext {
            model_id: Some(model.to_owned()),
            turn_error: Some(AgentTurnError {
                model: Some(model.to_owned()),
                ended_turn: false,
                class: TurnErrorClass::PausedRateLimit,
                at,
                label: Some("model refused".to_owned()),
                refill_at: None,
            }),
            ..AgentContext::new("claude", at)
        });
        agent
    };

    let clean_agent = |model: &str, started: Timestamp| {
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "clean".into(),
            AgentStatus::Success,
            started + SignedDuration::from_secs(10),
        );
        agent.model = Some(model.to_owned());
        agent.turn_started_at = Some(started);
        agent.turn_ended_at = Some(started + SignedDuration::from_secs(10));
        agent
    };

    let ids = [
        "gpt-5.1-codex-max",
        "gemini-3-flash-preview",
        "gemini-3-pro-preview",
        "Gemini 3.8 Flash Lite",
        "grok-4.5-build-free",
        "gpt-oss-120b",
        "kimi-for-coding",
        "gemini-pro-orchestrator-neon",
        "claude-opus-4-8",
        "gpt-6.2-sol",
        "gpt-5.5",
        "grok-4.5",
        "deepseek-v4-pro",
        "kimi-k2.5",
        "MiniMax-M3.1-Flash-Preview",
        "o4-mini",
        "claude-3-5-haiku-20241022",
        "Orchestrator (Neon)",
        "Fable 5.2",
        "fable",
        "gemini-2.0-flash-001",
        "gemini-2.5-pro-preview-05-06",
        "claude-3-5-sonnet-v2",
    ];
    for id in ids {
        let mut refusals = ModelRefusals::default();
        assert!(
            refusals.raise_refused(&login, &model_key(id), t1, Some("refused")),
            "{id}: initial refusal raises"
        );
        let capacity = ProviderCapacity {
            refusals: refusals.login(&login),
            ..Default::default()
        };
        assert!(
            capacity.refusal(Some(id)).is_some_and(|r| r.stands()),
            "{id}: recorded key must veto its own model"
        );

        assert!(
            refusals.observe(&[limit_agent(id, t2)], &BTreeMap::new(), now),
            "{id}: standing record must raise on a newer marker without fresh capacity"
        );
        assert_eq!(
            refusals.login(&login).len(),
            1,
            "{id}: raising keeps one record"
        );
        let raised = ProviderCapacity {
            refusals: refusals.login(&login),
            ..Default::default()
        };
        assert_eq!(
            raised.refusal(Some(id)).map(|r| r.refused_at),
            Some(t2),
            "{id}: refusal stamp rose"
        );

        assert!(
            refusals.observe(&[clean_agent(id, t3)], &BTreeMap::new(), now),
            "{id}: clean turn clears standing record"
        );
        let cleared = ProviderCapacity {
            refusals: refusals.login(&login),
            ..Default::default()
        };
        assert!(
            !cleared.model_refused(Some(id)),
            "{id}: record no longer stands after clean turn"
        );
    }

    let mut legacy = ModelRefusals::default();
    legacy.raise_refused(&login, "gpt 5.1 codex max", t1, Some("legacy"));
    let cap = ProviderCapacity {
        refusals: legacy.login(&login),
        ..Default::default()
    };
    assert!(cap.model_refused(Some("gpt-5.1-codex-max")));
    assert!(legacy.observe(
        &[limit_agent("gpt-5.1-codex-max", t2)],
        &BTreeMap::new(),
        now
    ));
    assert_eq!(legacy.login(&login).len(), 1);
    assert!(legacy.observe(
        &[clean_agent("gpt-5.1-codex-max", t3)],
        &BTreeMap::new(),
        now
    ));
    assert!(
        !legacy
            .login(&login)
            .values()
            .any(crate::agents::ModelRefusal::stands)
    );

    let mut sibling = ModelRefusals::default();
    sibling.raise_refused(
        &login,
        &model_key("gemini-3-pro-preview"),
        t1,
        Some("pro refused"),
    );
    assert!(
        !sibling.observe(
            &[clean_agent("gemini-3-flash-preview", t3)],
            &BTreeMap::new(),
            now
        ),
        "flash preview clean turn must not clear pro preview refusal"
    );
    let cap = ProviderCapacity {
        refusals: sibling.login(&login),
        ..Default::default()
    };
    assert!(cap.model_refused(Some("gemini-3-pro-preview")));
    assert!(!cap.model_refused(Some("gemini-3-flash-preview")));

    for (legacy_key, model_id) in [
        ("kimi for coding", "kimi-for-coding"),
        ("gemini flash 3", "gemini-3-flash"),
    ] {
        let mut r = ModelRefusals::default();
        r.raise_refused(&login, legacy_key, t1, Some("legacy"));
        let cap = ProviderCapacity {
            refusals: r.login(&login),
            ..Default::default()
        };
        assert!(
            cap.model_refused(Some(model_id)),
            "{legacy_key} vetoes {model_id}"
        );
        assert!(r.observe(&[clean_agent(model_id, t3)], &BTreeMap::new(), now));
        assert!(
            !r.login(&login)
                .values()
                .any(crate::agents::ModelRefusal::stands),
            "{model_id} clears {legacy_key}"
        );
    }

    let mut dedup = ModelRefusals::default();
    assert!(dedup.raise_refused(&login, "opus 4.8", t1, Some("first")));
    assert!(dedup.raise_refused(&login, "claude opus 4.8", t2, Some("second")));
    assert_eq!(
        dedup.login(&login).len(),
        1,
        "two spellings of one match key must update one record, never create two"
    );
    assert_eq!(dedup.login(&login).values().next().unwrap().refused_at, t2);
}

#[test]
fn accounts_cache_in_use_filters_to_room_logins_and_maps_sign_in() {
    use crate::agents::context::SignIn;
    use crate::ids::LoginName;

    assert_eq!(
        AgentAccount {
            metered: Some(true),
            ..Default::default()
        }
        .sign_in(),
        Some(SignIn::Subscription)
    );
    assert_eq!(
        AgentAccount {
            metered: Some(false),
            ..Default::default()
        }
        .sign_in(),
        Some(SignIn::ApiKey)
    );
    assert_eq!(AgentAccount::default().sign_in(), None);

    let codex_default = LoginKey::default_for(AgentKind::new_unchecked("codex"));
    let claude_default = LoginKey::default_for(AgentKind::new_unchecked("claude"));
    let codex_work = LoginKey::new(
        AgentKind::new_unchecked("codex"),
        "work".parse::<LoginName>().unwrap(),
    );
    let record = |metered| ProviderRecord {
        ok: true,
        login: Some(RecordedLogin::LoggedIn),
        account: Some(AgentAccount {
            metered,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut cache = AccountsCache::default();
    cache
        .logins
        .insert(codex_default.clone(), record(Some(true)));
    cache.logins.insert(codex_work.clone(), record(Some(false)));
    cache.logins.insert(
        claude_default.clone(),
        ProviderRecord {
            ok: true,
            account: None,
            ..Default::default()
        },
    );

    let logins = RoomLoginSet::native();
    let in_use = cache.in_use(&logins);
    assert_eq!(
        in_use.get(&codex_default).and_then(AgentAccount::sign_in),
        Some(SignIn::Subscription)
    );
    assert!(!in_use.contains_key(&codex_work));
    assert!(!in_use.contains_key(&claude_default));
}

#[test]
fn reset_credit_redeemer_is_declared_only_for_claude_and_codex_and_refusals_preserve_kind() {
    let redeemers: Vec<_> = crate::agents::registry::BUILTINS
        .iter()
        .filter(|definition| definition.reset_credit_redeemer().is_some())
        .map(|definition| definition.spec().kind)
        .collect();
    assert_eq!(redeemers, ["claude", "codex"]);

    let env = BTreeMap::new();
    for (input, expected) in [
        ("pi", "pi does not support reset-credit redemption"),
        (
            "agy",
            "antigravity does not support reset-credit redemption",
        ),
        (
            "unknown-agent",
            "unknown-agent does not support reset-credit redemption",
        ),
    ] {
        let error = match prepare_reset_credit_redemption(input, &env) {
            Ok(_) => panic!("expected refusal for `{input}`"),
            Err(error) => error,
        };
        assert_eq!(error, expected, "{input}");
    }
}

#[test]
fn provider_account_binding_debug_redacts_account_key() {
    let scope = ProviderAccountScope::sub_provider("alibaba", "international");
    let binding = ProviderAccountBinding::new(scope, "secret-owner-key".to_owned()).unwrap();
    let debug = format!("{binding:?}");
    assert!(
        debug.contains("<redacted>"),
        "expected redacted marker in Debug output, got: {debug}"
    );
    assert!(
        !debug.contains("secret-owner-key"),
        "account_key leaked into Debug output: {debug}"
    );
}

#[test]
fn merge_account_reading_preserves_plan_name_on_same_tier_and_clears_on_tier_change() {
    let mut account = AgentAccount {
        plan: Some("max_20x".to_owned()),
        plan_name: Some("Ultra".to_owned()),
        ..Default::default()
    };
    let mut stamps = AccountStamps {
        plan_at_ms: Some(1_000),
        ..Default::default()
    };
    let same_tier_without_name = AgentAccount {
        plan: Some("max_20x".to_owned()),
        plan_name: None,
        ..Default::default()
    };
    assert!(!merge_account_reading(
        &mut account,
        &mut stamps,
        &same_tier_without_name,
        2_000,
        ReadingSource::Usage,
    ));
    assert_eq!(account.plan_name.as_deref(), Some("Ultra"));
    assert_eq!(stamps.plan_at_ms, Some(1_000));

    let other_tier_without_name = AgentAccount {
        plan: Some("pro".to_owned()),
        plan_name: None,
        ..Default::default()
    };
    assert!(merge_account_reading(
        &mut account,
        &mut stamps,
        &other_tier_without_name,
        3_000,
        ReadingSource::Usage,
    ));
    assert_eq!(account.plan.as_deref(), Some("pro"));
    assert_eq!(account.plan_name, None);
    assert_eq!(stamps.plan_at_ms, Some(3_000));
}

#[test]
fn display_account_keeps_empty_inventory_without_classifying_live_credentials() {
    let record = ProviderRecord {
        ok: true,
        login: Some(RecordedLogin::LoggedIn),
        account: Some(AgentAccount {
            sub_provider: Some("openai".to_owned()),
            ..Default::default()
        }),
        live_credentials: BTreeMap::from([(
            "anthropic".to_owned(),
            crate::utils::time::unix_now_ms(),
        )]),
        ..Default::default()
    };
    let displayed = record.display_account().expect("account is present");
    assert!(
        displayed.credentials.is_empty(),
        "empty inventory must not classify live credentials: {:?}",
        displayed.credentials
    );
}
