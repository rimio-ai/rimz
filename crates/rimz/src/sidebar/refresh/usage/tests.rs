use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::agents::account::{
    AccountsCache, ProviderRecord, RateLimitsCache, read_rate_limits_cache,
};
use crate::agents::{AgentAccount, AgentRateLimits, RateLimitWindow};
use crate::ids::WorkspaceId;
use crate::sidebar::refresh::credits::{CreditsCache, ProviderCreditsEntry};
use crate::sidebar::test_support::{provider_panel, snapshot_with_panels};

use super::*;

#[test]
fn usage_refresh_claims_every_metered_alternate_independently_of_selection() {
    let mut results = Vec::new();
    for top_metered in [false, true] {
        let (_dir, runtime) = account_usage_runtime();
        let mut top = provider_panel("pi", Vec::new());
        top.metered = top_metered;
        top.sub_provider = Some("openai-codex".to_owned());
        top.account_scope = ProviderAccountScope::sub_provider("openai", "oauth");
        let mut alternate = provider_panel("pi", Vec::new());
        alternate.sub_provider = Some("anthropic".to_owned());
        alternate.account_scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
        top.alternates.push(alternate);
        let snapshot = snapshot_with_panels(runtime.workspace_id.clone(), vec![top]);
        let mut spawned = Vec::new();
        for _ in 0..2 {
            refresh_account_usage_with(
                &snapshot,
                &runtime,
                &RoomLoginSet::native(),
                |_, _, _, provider| {
                    spawned.push(provider.unwrap().to_owned());
                    true
                },
            );
        }
        results.push(spawned);
    }
    assert_eq!(
        results,
        [vec!["anthropic"], vec!["openai-codex", "anthropic"]]
    );
}

#[test]
fn usage_claim_and_spawn_pin_the_panel_credential_instead_of_the_account_default() {
    let (_dir, runtime) = account_usage_runtime();
    let scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let account = AgentAccount {
        scope: ProviderAccountScope::sub_provider("openai", "oauth"),
        sub_provider: Some("openai-codex".to_owned()),
        credentials: BTreeMap::from([(
            "anthropic".to_owned(),
            AgentAccount {
                scope: scope.clone(),
                sub_provider: Some("anthropic".to_owned()),
                credentials_updated_at_ms: Some(9),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let accounts = serde_json::from_value(serde_json::json!({"logins": {
        "pi@default": {"probed_at_ms": 1, "ok": true, "account": account}
    }}))
    .unwrap();
    super::super::accounts::write_accounts_cache(&runtime.shared_accounts_path(), &accounts);
    let mut panel = provider_panel("pi", Vec::new());
    panel.sub_provider = Some("anthropic".to_owned());
    panel.account_scope = scope.clone();
    let snapshot = snapshot_with_panels(runtime.workspace_id.clone(), vec![panel]);
    let mut providers = Vec::new();
    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, _, _, provider| {
            providers.push(provider.map(ToOwned::to_owned));
            true
        },
    );
    assert_eq!(providers, [Some("anthropic".to_owned())]);
    let cache = serde_json::to_value(read_credits_cache(&runtime.shared_credits_path())).unwrap();
    let claim = &cache["scoped"]["pi@default/anthropic/oauth"]["direct_query_claim"];
    assert_eq!(
        claim["requested_scope"],
        serde_json::to_value(scope).unwrap()
    );
    assert_eq!(claim["credentials_stamp"], 9);
}

#[test]
fn claimed_helper_passes_its_pinned_credential_to_the_direct_probe() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let identity = AccountUsageIdentity {
        scope: ProviderAccountScope::sub_provider("anthropic", "oauth"),
        ..Default::default()
    };
    let claim = claim_provider_account_usage(&runtime, &key, Some(identity.clone()))
        .saved()
        .unwrap();
    assert!(refresh_claimed_account_usage_with(
        &runtime,
        &key,
        claim,
        Some("anthropic"),
        &RoomLoginSet::native(),
        |_, _, _| None,
        |_, _, provider| {
            assert_eq!(
                provider,
                Some("anthropic"),
                "a newer session cannot reselect this read"
            );
            crate::agents::AccountUsageProbe::Found {
                identity,
                snapshot: AccountUsageSnapshot::default(),
            }
        },
    ));
}

#[test]
fn entitlement_marker_creates_an_entry_and_keeps_first_seen() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "claude@work".parse().unwrap();
    mark_entitlement_lapsed(&runtime, &key, 100);
    let cache = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
    let entry = cache
        .logins
        .get(&key)
        .expect("marker creates the login entry");
    assert_eq!(
        serde_json::to_value(entry).unwrap()["entitlement"],
        serde_json::json!({"lapsed":{"since_ms":100}})
    );
    assert_eq!(entry.oauth_read_at_ms, 0);
    assert!(!entry.auth_settled);
    assert_eq!(entry.direct_query_claim, None);
    let mut entry = entry.clone();
    entry.plan = Some("max".to_owned());
    entry.ok = true;
    entry.oauth_read_at_ms = 50;
    entry.auth_settled = true;
    entry.direct_query_claim = Some(super::super::credits::DirectQueryClaim {
        nonce: Uuid::from_u128(1),
        claimed_at_ms: 50,
        hint: None,
        requested_scope: Default::default(),
        credentials_stamp: Some(7),
        preflight_account_key: Some("owner".to_owned()),
    });
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(key.clone(), entry)]),
            ..Default::default()
        },
    )
    .unwrap();
    mark_entitlement_lapsed(&runtime, &key, 200);
    let cache = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
    assert_eq!(cache.logins[&key].plan.as_deref(), Some("max"));
    assert!(cache.logins[&key].ok);
    assert_eq!(cache.logins[&key].oauth_read_at_ms, 0);
    assert_eq!(cache.logins[&key].oauth_floor_at_ms, 50);
    assert!(!cache.logins[&key].auth_settled);
    assert_eq!(
        cache.logins[&key]
            .direct_query_claim
            .as_ref()
            .map(|claim| claim.nonce),
        Some(Uuid::from_u128(1))
    );
    assert_eq!(
        serde_json::to_value(&cache.logins[&key]).unwrap()["entitlement"],
        serde_json::json!({"lapsed":{"since_ms":100}})
    );
}

#[test]
fn published_usage_preserves_identity_and_only_writes_present_credits() {
    for with_credits in [true, false] {
        let (_dir, runtime) = account_usage_runtime();
        let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"));
        let identity = crate::agents::AccountUsageIdentity {
            scope: crate::agents::ProviderAccountScope::sub_provider("alibaba", "international"),
            account_key: Some("opaque-fingerprint".to_owned()),
            credentials_stamp: None,
        };
        publish_account_usage_snapshot(
            &runtime,
            &key,
            None,
            identity.clone(),
            AccountUsageSnapshot {
                rate_limits: Some(AgentRateLimits {
                    windows: vec![RateLimitWindow {
                        used_percentage: Some(25),
                        duration_mins: Some(10_080),
                        ..Default::default()
                    }],
                }),
                reset_credits: with_credits.then_some(crate::agents::ResetCredits {
                    count: 1,
                    soonest_expiry: None,
                    expiries: Vec::new(),
                    effect: crate::agents::RedeemEffect::RestartsWindow,
                    grants: Vec::new(),
                }),
                ..Default::default()
            },
            1,
        );

        let cache =
            crate::agents::account::read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        let usage_key = AccountUsageKey::new(key.clone(), identity.scope.clone());
        let entry = cache.entries.get(&usage_key).unwrap();
        assert_eq!(entry.scope, identity.scope);
        assert_eq!(entry.account_key, identity.account_key);
        let cache = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
        if with_credits {
            assert_eq!(cache.get(&usage_key).unwrap().scope, identity.scope);
        } else {
            assert!(cache.get(&usage_key).is_none());
        }
    }
}

fn complete_realtime() -> AccountUsageSnapshot {
    AccountUsageSnapshot {
        plan: Some("pro".to_owned()),
        extra_credits: Some(crate::agents::ExtraCredits::Disabled),
        rate_limits: Some(AgentRateLimits::default()),
        reset_credits: None,
        balance: None,
    }
}

fn account_usage_runtime() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn spare_room() -> (LoginKey, RoomLoginSet) {
    let accounts = toml::from_str("[codex.spare]\nhome = '/srv/spare'\n").unwrap();
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).unwrap();
    let set = RoomLoginSet::new(Some(Default::default()), Some(catalog), BTreeMap::new());
    ("codex@spare".parse().unwrap(), set)
}

#[test]
fn claimed_usage_refuses_and_cancels_a_login_outside_the_catalog() {
    let (_dir, runtime) = account_usage_runtime();
    let (_, set) = spare_room();
    for refused in ["codex@gone", "claude@work"] {
        let refused: LoginKey = refused.parse().unwrap();
        let claim = claim_provider_account_usage(&runtime, &refused, None)
            .saved()
            .unwrap();
        assert!(!refresh_claimed_account_usage_with(
            &runtime,
            &refused,
            claim,
            None,
            &set,
            |_, _, _| unreachable!("an undeclared login must not be probed"),
            |_, _, _| unreachable!("an undeclared login must not be probed"),
        ));
        assert!(!account_usage_claim_matches(&runtime, &refused, claim));
        assert!(
            claim_provider_account_usage(&runtime, &refused, None)
                .saved()
                .is_some()
        );
    }
}

#[test]
fn claimed_usage_reads_an_idle_account_by_the_direct_probe_alone() {
    let (_dir, runtime) = account_usage_runtime();
    let (spare, set) = spare_room();
    let claim = claim_provider_account_usage(&runtime, &spare, None)
        .saved()
        .unwrap();
    let credits = crate::agents::ResetCredits {
        count: 2,
        soonest_expiry: None,
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    assert!(refresh_claimed_account_usage_with(
        &runtime,
        &spare,
        claim,
        None,
        &set,
        |_, _, _| unreachable!("the room's app server speaks for the room's own login"),
        |_, env, _| {
            assert_eq!(
                env.get("CODEX_HOME").map(String::as_str),
                Some("/srv/spare")
            );
            crate::agents::AccountUsageProbe::Found {
                identity: Default::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(usage_windows(12)),
                    reset_credits: Some(credits.clone()),
                    ..Default::default()
                },
            }
        },
    ));
    let entry = super::super::credits::read_credits_cache(&runtime.shared_credits_path()).logins
        [&spare]
        .clone();
    assert_eq!(entry.reset_credits, Some(credits));
    assert_eq!(entry.direct_query_claim, None);
    assert_ne!(entry.oauth_read_at_ms, 0);
    assert_eq!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
            [&spare.clone().into()]
            .limits
            .windows[0]
            .used_percentage,
        Some(12)
    );
}

#[test]
fn idle_accounts_are_claimed_on_their_own_floor_beside_the_in_use_cadence() {
    let (_dir, runtime) = account_usage_runtime();
    let (spare, set) = spare_room();
    let default_key: LoginKey = "codex@default".parse().unwrap();
    let hour_ms = 60 * 60 * 1_000;
    let attempted = |ago_ms: u64| ProviderCreditsEntry {
        oauth_read_at_ms: crate::utils::time::unix_now_ms() - ago_ms,
        ok: true,
        ..Default::default()
    };
    let snapshot = snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![provider_panel("codex", Vec::new())],
    );
    let spawned = |spare_entry: Option<ProviderCreditsEntry>| {
        let mut logins = BTreeMap::from([(default_key.clone(), attempted(hour_ms))]);
        logins.extend(spare_entry.map(|entry| (spare.clone(), entry)));
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins,
                ..Default::default()
            },
        )
        .unwrap();
        let mut spawned = Vec::new();
        refresh_account_usage_with(&snapshot, &runtime, &set, |_, key, _, _| {
            spawned.push(key.to_string());
            true
        });
        spawned
    };

    assert_eq!(spawned(None), ["codex@default", "codex@spare"]);
    assert_eq!(
        spawned(Some(attempted(hour_ms))),
        ["codex@default"],
        "an hour-old read is due for the in-use login alone"
    );
    assert_eq!(
        spawned(Some(attempted(4 * hour_ms))),
        ["codex@default", "codex@spare"]
    );
}

#[test]
fn claimed_usage_keeps_refreshing_a_live_agents_old_login() {
    let (_dir, runtime) = account_usage_runtime();
    let work: LoginKey = "claude@work".parse().unwrap();
    let accounts = toml::from_str("[claude.work]\nhome = '/srv/work'\n").unwrap();
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).unwrap();
    let mut agent = crate::agents::AgentState::seed(
        work.kind.clone(),
        "root".into(),
        crate::agents::AgentStatus::Idle,
        Timestamp::UNIX_EPOCH,
    );
    agent.login = Some(work.name.clone());
    let set = RoomLoginSet::new(Some(Default::default()), Some(catalog), BTreeMap::new())
        .with_agents(&[agent]);
    let claim = claim_provider_account_usage(&runtime, &work, None)
        .saved()
        .unwrap();
    assert!(refresh_claimed_account_usage_with(
        &runtime,
        &work,
        claim,
        None,
        &set,
        |adapter, runtime, env| adapter.probe_realtime_account_usage(runtime, env),
        |_, env, _| {
            assert_eq!(
                env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
                Some("/srv/work")
            );
            crate::agents::AccountUsageProbe::Found {
                identity: Default::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(usage_windows(12)),
                    ..Default::default()
                },
            }
        },
    ));
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache.entries[&work.clone().into()].limits.windows[0].used_percentage,
        Some(12)
    );
}

#[test]
fn claimed_usage_probes_default_under_the_native_home() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "codex@default".parse().unwrap();
    let accounts = toml::from_str("[codex.spare]\nhome = '/srv/spare'\n").unwrap();
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).unwrap();
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), "/home/u".to_owned()),
        ("CODEX_HOME".to_owned(), "/srv/spare".to_owned()),
    ]);
    let set = RoomLoginSet::new(Some(Default::default()), Some(catalog), ambient);
    let claim = claim_provider_account_usage(&runtime, &key, None)
        .saved()
        .unwrap();
    let mut realtime_env = None;
    let mut direct_env = None;
    assert!(refresh_claimed_account_usage_with(
        &runtime,
        &key,
        claim,
        None,
        &set,
        |_, _, env| {
            realtime_env = Some(env.clone());
            None
        },
        |_, env, _| {
            direct_env = Some(env.clone());
            crate::agents::AccountUsageProbe::Found {
                identity: Default::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(usage_windows(12)),
                    ..Default::default()
                },
            }
        },
    ));
    for env in [realtime_env, direct_env] {
        let env = env.expect("each usage leg probes once");
        assert!(!env.contains_key("CODEX_HOME"), "{env:?}");
        assert_eq!(env.get("HOME").map(String::as_str), Some("/home/u"));
    }
}

#[test]
fn forced_account_usage_refresh_invalidates_throttle_before_direct_claim() {
    let (_dir, runtime) = account_usage_runtime();
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: 123,
                    oauth_floor_at_ms: 123,
                    auth_settled: true,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let mut called = false;

    assert!(refresh_provider_usage_with(
        &runtime,
        &ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        true,
        |runtime, kind| {
            called = true;
            assert_eq!(kind.kind().as_str(), "claude");
            let cache = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
            let entry = &cache.logins[&kind.key()];
            assert_eq!(entry.oauth_read_at_ms, 0);
            assert_eq!(entry.oauth_floor_at_ms, 0);
            assert!(!entry.auth_settled);
            assert_eq!(entry.direct_query_claim, None);
            true
        }
    ));
    assert!(called);
}

#[test]
fn usage_pass_queues_each_kind_in_order_while_kinds_overlap() {
    let (_dir, runtime) = account_usage_runtime();
    let logins = crate::sidebar::test_support::kind_queue_logins();
    let probes = crate::sidebar::test_support::KindProbes::new(&logins);

    refresh_logins_usage_with(&runtime, &logins, |login| {
        probes.probe(login);
        true
    });

    probes.assert_queued(&logins);
}

fn usage_windows(percent: u8) -> AgentRateLimits {
    AgentRateLimits {
        windows: vec![RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(percent),
            source: crate::agents::context::WindowSource::Authoritative,
            ..Default::default()
        }],
    }
}

#[test]
fn account_usage_completion_publishes_complete_realtime_without_fallback() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "codex@default".parse().unwrap();
    let mut entry = serde_json::to_value(ProviderCreditsEntry::default()).unwrap();
    entry["entitlement"] = serde_json::json!({"lapsed":{"since_ms":100}});
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(key.clone(), serde_json::from_value(entry).unwrap())]),
            ..Default::default()
        },
    )
    .unwrap();
    let mut realtime = complete_realtime();
    realtime.rate_limits = Some(usage_windows(12));

    let wrote = complete_realtime_account_usage_with(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        (AccountUsageIdentity::default(), realtime),
        1,
        |_, _| unreachable!("complete realtime usage needs no direct fallback"),
    );

    assert!(wrote);
    let credits = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
    assert_eq!(
        serde_json::to_value(&credits.logins[&key]).unwrap()["entitlement"],
        serde_json::json!({"lapsed":{"since_ms":100}})
    );
    assert_eq!(
        credits.logins
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))]
            .plan
            .as_deref(),
        Some("pro")
    );
    assert_eq!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))
                .into()]
            .limits
            .windows[0]
            .used_percentage,
        Some(12)
    );
}

#[test]
fn account_usage_completion_combines_realtime_credits_with_direct_windows() {
    let (_dir, runtime) = account_usage_runtime();
    let realtime = AccountUsageSnapshot {
        plan: Some("pro".to_owned()),
        ..Default::default()
    };

    let wrote = complete_realtime_account_usage_with(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        (AccountUsageIdentity::default(), realtime),
        1,
        |runtime, kind| {
            publish_account_usage_snapshot(
                runtime,
                kind,
                None,
                AccountUsageIdentity::default(),
                AccountUsageSnapshot {
                    rate_limits: Some(usage_windows(34)),
                    ..Default::default()
                },
                1,
            )
        },
    );

    assert!(wrote);
    let credits = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
    assert_eq!(
        credits.logins
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))]
            .plan
            .as_deref(),
        Some("pro")
    );
    assert_eq!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))
                .into()]
            .limits
            .windows[0]
            .used_percentage,
        Some(34)
    );
}

fn owner_identity() -> AccountUsageIdentity {
    AccountUsageIdentity {
        account_key: Some("owner".to_owned()),
        credentials_stamp: Some(7),
        ..Default::default()
    }
}

fn assert_published_under_owner(runtime: &RuntimePaths, key: &LoginKey, used: u8) {
    let credits = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
    assert_eq!(credits.logins[key].account_key.as_deref(), Some("owner"));
    assert_eq!(credits.logins[key].credentials_stamp, Some(7));
    assert_eq!(credits.logins[key].plan.as_deref(), Some("pro"));
    let windows = &read_rate_limits_cache(&RateLimitsCache::shared_path(runtime)).entries
        [&key.clone().into()];
    assert_eq!(windows.account_key.as_deref(), Some("owner"));
    assert_eq!(windows.limits.windows[0].used_percentage, Some(used));
}

fn same_account_direct_read() -> crate::agents::AccountUsageProbe {
    crate::agents::AccountUsageProbe::Found {
        identity: owner_identity(),
        snapshot: AccountUsageSnapshot::default(),
    }
}

#[test]
fn claimed_realtime_reading_publishes_under_its_own_identity_and_survives_the_direct_read() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "codex@default".parse().unwrap();
    let set = RoomLoginSet::new(Some(Default::default()), None, BTreeMap::new());
    let claim = claim_provider_account_usage(&runtime, &key, None)
        .saved()
        .unwrap();
    let mut realtime = complete_realtime();
    realtime.rate_limits = Some(usage_windows(12));
    assert!(refresh_claimed_account_usage_with(
        &runtime,
        &key,
        claim,
        None,
        &set,
        |_, _, _| Some((owner_identity(), realtime)),
        |_, _, _| same_account_direct_read(),
    ));
    assert_published_under_owner(&runtime, &key, 12);
}

#[test]
fn completed_realtime_reading_publishes_under_its_own_identity_and_survives_the_direct_read() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "codex@default".parse().unwrap();
    let mut realtime = complete_realtime();
    realtime.rate_limits = Some(usage_windows(12));
    assert!(complete_realtime_account_usage_with(
        &runtime,
        &key,
        (owner_identity(), realtime),
        1,
        |_, _| unreachable!("a complete reading needs no direct read"),
    ));
    assert_published_under_owner(&runtime, &key, 12);

    let claim = claim_provider_account_usage(&runtime, &key, None)
        .saved()
        .unwrap();
    assert!(
        complete_direct_account_usage(&runtime, &key, claim, same_account_direct_read(), 1,)
            .is_saved()
    );
    assert_published_under_owner(&runtime, &key, 12);
}

#[test]
fn account_usage_completion_offline_skips_publication_and_probe() {
    if !crate::agents::credits::oauth_usage_offline() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sidebar::refresh::usage::tests::account_usage_completion_offline_skips_publication_and_probe",
                "--nocapture",
            ])
            .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let (_dir, runtime) = account_usage_runtime();
    let called = std::cell::Cell::new(false);
    let wrote = complete_realtime_account_usage_with(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        (AccountUsageIdentity::default(), complete_realtime()),
        1,
        |_, _| {
            called.set(true);
            true
        },
    );

    assert!(!wrote);
    assert!(!called.get());
    assert!(
        !super::super::credits::read_credits_cache(&runtime.shared_credits_path())
            .logins
            .contains_key(&crate::ids::LoginKey::default_for(
                crate::ids::AgentKind::new_unchecked("codex")
            ))
    );
}

#[test]
fn authoritative_direct_completion_survives_live_session_exit() {
    let (_dir, runtime) = account_usage_runtime();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    let identity = AccountUsageIdentity {
        account_key: Some("claude-account".to_owned()),
        ..Default::default()
    };
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderCreditsEntry {
                    account_key: identity.account_key.clone(),
                    ok: true,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    super::super::rate_limits::merge_account_rate_limits(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        identity.clone(),
        AgentRateLimits {
            windows: vec![
                RateLimitWindow {
                    duration_mins: Some(300),
                    used_percentage: Some(0),
                    source: crate::agents::context::WindowSource::Authoritative,
                    ..Default::default()
                },
                RateLimitWindow {
                    duration_mins: Some(10_080),
                    used_percentage: Some(0),
                    source: crate::agents::context::WindowSource::Authoritative,
                    ..Default::default()
                },
            ],
        },
    );
    let claim = claim_provider_account_usage(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        Some(identity.clone()),
    )
    .saved()
    .unwrap();
    assert!(
        complete_direct_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            claim,
            crate::agents::AccountUsageProbe::Found {
                identity,
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(AgentRateLimits {
                        windows: vec![
                            RateLimitWindow {
                                duration_mins: Some(300),
                                used_percentage: Some(36),
                                resets_at: Some(future),
                                source: crate::agents::context::WindowSource::Authoritative,
                                ..Default::default()
                            },
                            RateLimitWindow {
                                duration_mins: Some(10_080),
                                used_percentage: Some(4),
                                resets_at: Some(future),
                                source: crate::agents::context::WindowSource::Authoritative,
                                ..Default::default()
                            },
                        ],
                    }),
                    ..Default::default()
                },
            },
            1,
        )
        .is_saved()
    );

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache.entries[&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
            "claude"
        ))
        .into()]
            .limits
            .windows[0]
            .used_percentage,
        Some(36)
    );
    assert_eq!(
        cache.entries[&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
            "claude"
        ))
        .into()]
            .limits
            .windows[1]
            .used_percentage,
        Some(4)
    );

    let mut idle = snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![provider_panel("claude", Vec::new())],
    );
    super::super::rate_limits::apply_cached_rate_limits(
        &mut idle,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
    );
    assert_eq!(
        idle.providers[0]
            .windows
            .iter()
            .map(|window| (window.used_percentage, window.resets_at))
            .collect::<Vec<_>>(),
        [(Some(36), Some(future)), (Some(4), Some(future))]
    );
}

fn owned_usage_runtime(owner: &str) -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                    "antigravity",
                )),
                ProviderCreditsEntry {
                    account_key: Some(owner.to_owned()),
                    plan: Some("old plan".to_owned()),
                    ok: true,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    super::super::rate_limits::merge_account_rate_limits(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
        usage_identity(Some(owner)),
        AgentRateLimits {
            windows: vec![RateLimitWindow {
                duration_mins: Some(300),
                used_percentage: Some(88),
                resets_at: Some(Timestamp::now() + jiff::SignedDuration::from_secs(3_600)),
                source: crate::agents::context::WindowSource::Authoritative,
                ..Default::default()
            }],
        },
    );
    (dir, runtime)
}

fn usage_identity(owner: Option<&str>) -> AccountUsageIdentity {
    AccountUsageIdentity {
        account_key: owner.map(ToOwned::to_owned),
        ..Default::default()
    }
}

fn claim(runtime: &RuntimePaths) -> Uuid {
    claim_provider_account_usage(
        runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
        None,
    )
    .saved()
    .unwrap()
}

fn windows(runtime: &RuntimePaths) -> Vec<RateLimitWindow> {
    read_rate_limits_cache(&RateLimitsCache::shared_path(runtime))
        .entries
        .get(
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity"))
                .into(),
        )
        .map(|entry| entry.limits.windows.clone())
        .unwrap_or_default()
}

#[test]
fn direct_account_usage_completion_replaces_or_drops_windows_only_for_a_known_new_owner() {
    let (_dir, runtime) = owned_usage_runtime("owner-a");
    let reset = windows(&runtime)[0].resets_at;
    assert!(
        complete_direct_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
            claim(&runtime),
            crate::agents::AccountUsageProbe::Found {
                identity: usage_identity(Some("owner-b")),
                snapshot: AccountUsageSnapshot {
                    plan: Some("new plan".to_owned()),
                    rate_limits: Some(AgentRateLimits {
                        windows: vec![RateLimitWindow {
                            duration_mins: Some(300),
                            used_percentage: Some(12),
                            resets_at: reset,
                            source: crate::agents::context::WindowSource::Authoritative,
                            ..Default::default()
                        }],
                    }),
                    ..Default::default()
                },
            },
            1,
        )
        .is_saved()
    );
    assert_eq!(windows(&runtime)[0].used_percentage, Some(12));
    let entry = &read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
        [&"antigravity@default".parse().unwrap()];
    assert_eq!(entry.account_key.as_deref(), Some("owner-b"));
    assert!(
        entry.reset_spotted_at_ms.is_some(),
        "a usage drop across a credential-key change still stamps the login"
    );
    assert_eq!(
        super::super::credits::read_credits_cache(&runtime.shared_credits_path()).logins
            [&"antigravity@default".parse().unwrap()]
            .account_key
            .as_deref(),
        Some("owner-b")
    );

    let (_dir, runtime) = owned_usage_runtime("owner-a");
    assert!(
        complete_direct_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
            claim(&runtime),
            crate::agents::AccountUsageProbe::Failed(usage_identity(Some("owner-b"))),
            1,
        )
        .is_saved()
    );
    assert!(windows(&runtime).is_empty());

    for failed_identity in [usage_identity(None), usage_identity(Some("owner-a"))] {
        let (_dir, runtime) = owned_usage_runtime("owner-a");
        assert!(
            complete_direct_account_usage(
                &runtime,
                &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                    "antigravity"
                )),
                claim(&runtime),
                crate::agents::AccountUsageProbe::Failed(failed_identity),
                1,
            )
            .is_saved()
        );
        assert_eq!(windows(&runtime)[0].used_percentage, Some(88));
    }
}

#[test]
fn unknown_owner_source_reuses_same_scope_owner_until_ttl() {
    let (_dir, runtime) = owned_usage_runtime("owner-a");
    assert!(
        complete_direct_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
            claim(&runtime),
            crate::agents::AccountUsageProbe::Found {
                identity: usage_identity(Some("owner-a")),
                snapshot: AccountUsageSnapshot::default(),
            },
            1,
        )
        .is_saved()
    );

    assert_eq!(
        claim_provider_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
            None
        )
        .saved(),
        None
    );
}

#[test]
fn lagging_published_hint_spawns_once_until_it_moves() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "claude@default".parse().unwrap();
    let mut accounts = AccountsCache {
        logins: BTreeMap::from([(
            key.clone(),
            ProviderRecord {
                consecutive_failures: 0,
                version_probed_at_ms: None,
                inputs_stamp: None,
                probed_at_ms: crate::utils::time::unix_now_ms(),
                ok: true,
                account: Some(AgentAccount {
                    metered: Some(true),
                    credentials_updated_at_ms: Some(7),
                    ..Default::default()
                }),
                login: None,
                profile: None,
                probe_error: None,
                login_at_ms: None,
                stamps: Default::default(),
                live_credentials: Default::default(),
            },
        )]),
    };
    super::super::accounts::write_accounts_cache(&runtime.shared_accounts_path(), &accounts);
    let snapshot = snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![provider_panel("claude", Vec::new())],
    );
    let set = RoomLoginSet::native();
    let mut claims = Vec::new();
    refresh_account_usage_with(&snapshot, &runtime, &set, |_, _, claim, _| {
        claims.push(claim);
        true
    });
    assert_eq!(claims.len(), 1, "pass 1: {claims:?}");
    assert!(refresh_claimed_account_usage_with(
        &runtime,
        &key,
        claims[0],
        None,
        &set,
        |_, _, _| None,
        |_, _, _| crate::agents::AccountUsageProbe::NoCredentials(AccountUsageIdentity {
            credentials_stamp: Some(8),
            ..Default::default()
        }),
    ));

    claims.clear();
    refresh_account_usage_with(&snapshot, &runtime, &set, |_, _, claim, _| {
        claims.push(claim);
        true
    });
    assert_eq!(
        claims.len(),
        0,
        "pass 2: unchanged published hint: {claims:?}"
    );

    accounts
        .logins
        .get_mut(&key)
        .unwrap()
        .account
        .as_mut()
        .unwrap()
        .credentials_updated_at_ms = Some(8);
    super::super::accounts::write_accounts_cache(&runtime.shared_accounts_path(), &accounts);
    refresh_account_usage_with(&snapshot, &runtime, &set, |_, _, claim, _| {
        claims.push(claim);
        true
    });
    assert_eq!(
        claims.len(),
        0,
        "pass 3: moved published stamp stays behind the 10m floor: {claims:?}"
    );

    // Age past the 10m floor while still well inside the 1h settled TTL:
    // the moved hint now opens a claim while the unchanged hint would wait.
    let mut credits = super::super::credits::read_credits_cache(&runtime.shared_credits_path());
    let past_floor = crate::utils::time::unix_now_ms()
        - crate::sidebar::timing::OAUTH_USAGE_TTL.as_millis() as u64
        - 1_000;
    let entry = credits.logins.get_mut(&key).unwrap();
    entry.oauth_read_at_ms = past_floor;
    entry.oauth_floor_at_ms = past_floor;
    super::super::credits::write_credits_cache(&runtime.shared_credits_path(), &credits).unwrap();
    refresh_account_usage_with(&snapshot, &runtime, &set, |_, _, claim, _| {
        claims.push(claim);
        true
    });
    assert_eq!(
        claims.len(),
        1,
        "pass 4: moved published hint past the 10m floor: {claims:?}"
    );
}

#[test]
fn fresh_cached_account_usage_gates_helper_and_synchronous_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    super::super::accounts::write_accounts_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: None,
                    probed_at_ms: 1,
                    ok: true,
                    account: Some(AgentAccount {
                        metered: Some(true),
                        credentials_updated_at_ms: Some(7),
                        ..Default::default()
                    }),
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]),
        },
    );
    let now = crate::utils::time::unix_now_ms();
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: now,
                    oauth_floor_at_ms: now,
                    oauth_read_hint: Some(AccountUsageIdentity {
                        credentials_stamp: Some(7),
                        ..Default::default()
                    }),
                    credentials_stamp: Some(7),
                    account_key: Some("owner".to_owned()),
                    ok: true,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let snapshot = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    let mut spawn_attempts = 0;

    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, _, _, _| {
            spawn_attempts += 1;
            true
        },
    );

    assert_eq!(spawn_attempts, 0);
    assert!(!merge_account_usage_if_due(
        &runtime,
        &ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        &RoomLoginSet::native(),
    ));
    assert_eq!(
        super::super::credits::read_credits_cache(&runtime.shared_credits_path()).logins
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"))]
            .direct_query_claim,
        None
    );
}

#[test]
fn account_usage_changed_cached_credentials_claim_once_without_rereading_owner() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    super::super::accounts::write_accounts_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: None,
                    probed_at_ms: 1,
                    ok: true,
                    account: Some(AgentAccount {
                        metered: Some(true),
                        credentials_updated_at_ms: Some(8),
                        ..Default::default()
                    }),
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]),
        },
    );
    let past_floor = crate::utils::time::unix_now_ms()
        - crate::sidebar::timing::OAUTH_USAGE_TTL.as_millis() as u64
        - 1_000;
    super::super::credits::write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: past_floor,
                    oauth_floor_at_ms: past_floor,
                    oauth_read_hint: Some(AccountUsageIdentity {
                        credentials_stamp: Some(7),
                        ..Default::default()
                    }),
                    auth_settled: true,
                    credentials_stamp: Some(7),
                    account_key: Some("owner".to_owned()),
                    ok: true,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let snapshot = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    let mut spawn_attempts = 0;

    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, _, _, _| {
            spawn_attempts += 1;
            true
        },
    );

    assert_eq!(spawn_attempts, 1);
    let claim = super::super::credits::read_credits_cache(&runtime.shared_credits_path()).logins
        [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"))]
        .direct_query_claim
        .clone()
        .unwrap();
    assert_eq!(claim.credentials_stamp, Some(8));
    assert_eq!(claim.preflight_account_key.as_deref(), Some("owner"));
    assert_eq!(
        claim.hint,
        Some(AccountUsageIdentity {
            credentials_stamp: Some(8),
            ..Default::default()
        })
    );
}

#[test]
fn undecided_account_creates_no_synchronous_usage_claim_or_probe() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: BTreeMap::from([(
                key.clone(),
                ProviderRecord {
                    ok: true,
                    consecutive_failures: 0,
                    account: Some(AgentAccount {
                        provisional: true,
                        ..Default::default()
                    }),
                    probed_at_ms: 1,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: None,
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]),
        },
    )
    .unwrap();
    let logins = RoomLoginSet::native();
    assert!(
        !merge_account_usage_if_due(&runtime, &ProviderLogin::default_for(key.kind), &logins),
        "an undecided account must not complete a synchronous usage probe"
    );
    assert!(
        !runtime.shared_credits_path().exists(),
        "no claim was published"
    );
}

#[test]
fn undecided_account_creates_no_usage_claim_or_helper() {
    let (dir, runtime) = account_usage_runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let probed = BTreeMap::from([(
        key.clone(),
        AgentAccount {
            provisional: true,
            ..Default::default()
        },
    )]);
    let mut agent = crate::sidebar::test_support::root_agent("pi", "pi-session", None);
    agent.context = Some(crate::agents::AgentContext {
        rate_limits: Some(usage_windows(70)),
        ..Default::default()
    });
    let snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(dir.path()),
        vec![agent],
        Timestamp::now(),
    );
    let snapshot = snapshot.with_provider_aggregates(
        &Default::default(),
        &probed,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &std::collections::BTreeSet::from([key.clone()]),
    );
    let mut attempts = 0;
    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, _, _, _| {
            attempts += 1;
            true
        },
    );
    assert_eq!(attempts, 0);
    assert!(
        !super::super::credits::read_credits_cache(&runtime.shared_credits_path())
            .logins
            .contains_key(&key)
    );
}

#[test]
fn metered_adapter_without_usage_source_creates_no_claim_or_helper() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let snapshot = snapshot_with_panels(workspace, vec![provider_panel("amp", Vec::new())]);
    let mut spawn_attempts = 0;
    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, _, _, _| {
            spawn_attempts += 1;
            true
        },
    );
    assert_eq!(spawn_attempts, 0);
    assert!(
        !super::super::credits::read_credits_cache(&runtime.shared_credits_path())
            .logins
            .contains_key(&"amp@default".parse().unwrap())
    );
}

#[test]
fn failed_spawn_cancels_claim_for_immediate_retry() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    super::super::accounts::write_accounts_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: std::collections::BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: None,
                    probed_at_ms: 1,
                    ok: true,
                    account: Some(AgentAccount {
                        metered: Some(true),
                        credentials_updated_at_ms: Some(7),
                        ..Default::default()
                    }),
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]),
        },
    );
    let snapshot = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    let mut spawn_attempts = 0;
    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, _, _, _| {
            spawn_attempts += 1;
            false
        },
    );
    assert_eq!(spawn_attempts, 1);
    assert_eq!(
        super::super::credits::read_credits_cache(&runtime.shared_credits_path()).logins
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"))]
            .direct_query_claim,
        None
    );
    assert!(
        claim_provider_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            Some(AccountUsageIdentity {
                credentials_stamp: Some(7),
                ..Default::default()
            })
        )
        .saved()
        .is_some()
    );
}

#[test]
fn simultaneous_schedulers_spawn_once_per_provider_kind() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    super::super::accounts::write_accounts_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: None,
                    probed_at_ms: 1,
                    ok: true,
                    account: Some(AgentAccount {
                        metered: Some(true),
                        ..Default::default()
                    }),
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]),
        },
    );
    let snapshot = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    let spawns = std::sync::atomic::AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                refresh_account_usage_with(
                    &snapshot,
                    &runtime,
                    &RoomLoginSet::native(),
                    |_, _, _, _| {
                        spawns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        true
                    },
                );
            });
        }
    });

    assert_eq!(spawns.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn account_usage_segments_fit_strictly_inside_the_renewed_lease() {
    let realtime_segment = crate::agents::runtime_control::max_realtime_account_usage_duration()
        + crate::disk::lock::LOCK_TIMEOUT;
    let direct_segment =
        crate::agents::credits::OAUTH_HTTP_MAX_DURATION * 2 + crate::disk::lock::LOCK_TIMEOUT;

    assert!(realtime_segment < crate::sidebar::timing::ACCOUNT_USAGE_CLAIM_TTL);
    assert!(direct_segment < crate::sidebar::timing::ACCOUNT_USAGE_CLAIM_TTL);
}

fn metered_claude_room() -> (tempfile::TempDir, RuntimePaths, SidebarSnapshot) {
    let (dir, runtime) = account_usage_runtime();
    super::super::accounts::write_accounts_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: BTreeMap::from([(
                LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: None,
                    probed_at_ms: 1,
                    ok: true,
                    account: Some(AgentAccount {
                        metered: Some(true),
                        ..Default::default()
                    }),
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]),
        },
    );
    let snapshot = snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![provider_panel("claude", Vec::new())],
    );
    (dir, runtime, snapshot)
}

#[test]
fn an_unsaved_claim_spawns_no_helper() {
    let (_dir, runtime, snapshot) = metered_claude_room();
    std::fs::create_dir(runtime.shared_credits_path()).unwrap();
    let mut spawns = Vec::new();
    for _ in 0..2 {
        let mut spawned = 0;
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        spawns.push(spawned);
    }
    assert_eq!(
        spawns,
        [0, 0],
        "each pass retries the claim and spawns nothing"
    );
}

#[test]
fn an_unsaved_renewal_skips_the_direct_probe() {
    let (_dir, runtime) = account_usage_runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let identity = AccountUsageIdentity {
        scope: ProviderAccountScope::sub_provider("anthropic", "oauth"),
        ..Default::default()
    };
    let claim = claim_provider_account_usage(&runtime, &key, Some(identity.clone()))
        .saved()
        .unwrap();
    let mut probes = 0;
    super::super::credits::fail_credits_writes(true);
    let wrote = refresh_claimed_account_usage_with(
        &runtime,
        &key,
        claim,
        Some("anthropic"),
        &RoomLoginSet::native(),
        |_, _, _| None,
        |_, _, _| {
            probes += 1;
            crate::agents::AccountUsageProbe::Found {
                identity,
                snapshot: AccountUsageSnapshot::default(),
            }
        },
    );
    super::super::credits::fail_credits_writes(false);
    assert_eq!((wrote, probes), (false, 0));
}

#[test]
fn an_unsaved_completion_publishes_no_windows() {
    let (_dir, runtime) = owned_usage_runtime("owner-a");
    let claim = claim(&runtime);
    super::super::credits::fail_credits_writes(true);
    let wrote = complete_direct_account_usage(
        &runtime,
        &LoginKey::default_for(crate::ids::AgentKind::new_unchecked("antigravity")),
        claim,
        crate::agents::AccountUsageProbe::Found {
            identity: usage_identity(Some("owner-a")),
            snapshot: AccountUsageSnapshot {
                rate_limits: Some(usage_windows(12)),
                ..Default::default()
            },
        },
        1,
    );
    super::super::credits::fail_credits_writes(false);
    let used = windows(&runtime)
        .iter()
        .map(|window| window.used_percentage)
        .collect::<Vec<_>>();
    assert_eq!((wrote, used), (CreditsWrite::Failed, vec![Some(88)]));
}

fn plan_only() -> AccountUsageSnapshot {
    AccountUsageSnapshot {
        plan: Some("pro".to_owned()),
        ..Default::default()
    }
}

fn windows_only() -> AccountUsageSnapshot {
    AccountUsageSnapshot {
        rate_limits: Some(usage_windows(40)),
        ..Default::default()
    }
}

#[test]
fn an_unsaved_credits_merge_is_not_reported_as_published() {
    let (_dir, runtime) = account_usage_runtime();
    std::fs::create_dir(runtime.shared_credits_path()).unwrap();
    let key: LoginKey = "codex@default".parse().unwrap();
    assert!(!publish_account_usage_snapshot(
        &runtime,
        &key,
        None,
        AccountUsageIdentity::default(),
        plan_only(),
        1
    ));
}

#[test]
fn publication_reports_only_a_saved_merge() {
    let key: LoginKey = "codex@default".parse().unwrap();
    let mut published = Vec::new();
    for (blocked, snapshot) in [
        (true, windows_only()),
        (false, windows_only()),
        (false, plan_only()),
    ] {
        let (_dir, runtime) = account_usage_runtime();
        if blocked {
            std::fs::create_dir(RateLimitsCache::shared_path(&runtime)).unwrap();
        }
        published.push(publish_account_usage_snapshot(
            &runtime,
            &key,
            None,
            AccountUsageIdentity::default(),
            snapshot,
            1,
        ));
    }
    assert_eq!(published, [false, true, true]);
}

#[test]
fn published_usage_plan_merges_into_the_record_and_a_delegated_plan_only_fills() {
    let mut actual = Vec::new();
    for (scope, stored) in [
        (ProviderAccountScope::KindWide, Some("plus")),
        (ProviderAccountScope::KindWide, None),
        (
            ProviderAccountScope::sub_provider("openai", "oauth"),
            Some("OpenAI OAuth"),
        ),
        (ProviderAccountScope::sub_provider("openai", "oauth"), None),
    ] {
        let (_dir, runtime) = account_usage_runtime();
        let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"));
        let account = AgentAccount {
            scope: scope.clone(),
            plan: stored.map(str::to_owned),
            ..Default::default()
        };
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderRecord {
                        probed_at_ms: 1,
                        consecutive_failures: 0,
                        version_probed_at_ms: None,
                        ok: true,
                        inputs_stamp: None,
                        account: Some(account),
                        login: None,
                        login_at_ms: None,
                        probe_error: None,
                        profile: None,
                        stamps: Default::default(),
                        live_credentials: Default::default(),
                    },
                )]),
            },
        )
        .unwrap();
        publish_account_usage_snapshot(
            &runtime,
            &key,
            None,
            crate::agents::AccountUsageIdentity {
                scope,
                account_key: None,
                credentials_stamp: None,
            },
            AccountUsageSnapshot {
                plan: Some("pro".to_owned()),
                ..Default::default()
            },
            1,
        );
        let cache = crate::agents::account::read_accounts_cache(&runtime.shared_accounts_path());
        actual.push(cache.logins[&key].account.as_ref().unwrap().plan.clone());
    }
    let some = |plan: &str| Some(plan.to_owned());
    assert_eq!(
        actual,
        [some("pro"), some("pro"), some("OpenAI OAuth"), some("pro")]
    );
}

#[test]
fn entitlement_marker_and_forced_refresh_honor_or_bypass_the_ten_minute_floor() {
    let key: LoginKey = "claude@default".parse().unwrap();
    let ten_min = 10 * 60 * 1_000_u64;
    let mut results = Vec::new();

    // 1. mark_entitlement_lapsed right after a completed read latches the 10m floor
    // so both sidebar producer and synchronous merge stay blocked inside 10m.
    {
        let (_dir, runtime, snapshot) = metered_claude_room();
        let now = crate::utils::time::unix_now_ms();
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        auth_settled: true,
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        mark_entitlement_lapsed(&runtime, &key, now);
        let entry = super::super::credits::read_credits_cache(&runtime.shared_credits_path())
            .logins[&key]
            .clone();
        let mut spawned = 0;
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        let sync_ran = merge_account_usage_if_due(
            &runtime,
            &ProviderLogin::default_for(key.kind.clone()),
            &RoomLoginSet::native(),
        );
        results.push((
            "lapse-inside-floor",
            entry.oauth_read_at_ms == 0
                && entry.oauth_floor_at_ms == now
                && spawned == 0
                && !sync_ran,
        ));
    }

    // 2. mark_entitlement_lapsed past the 10m floor shortens a 1h settled wait so the
    // next pass claims immediately.
    {
        let (_dir, runtime, snapshot) = metered_claude_room();
        let past = crate::utils::time::unix_now_ms() - ten_min - 5_000;
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: past,
                        oauth_floor_at_ms: past,
                        auth_settled: true,
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        mark_entitlement_lapsed(&runtime, &key, past + 1);
        let mut spawned = 0;
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        results.push(("lapse-past-floor", spawned == 1));
    }

    // 3. Forced CLI refresh (force == true) clears oauth_floor_at_ms and claims inside 10m.
    {
        let (_dir, runtime, _snapshot) = metered_claude_room();
        let now = crate::utils::time::unix_now_ms();
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        auth_settled: true,
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let claimed = refresh_provider_usage_with(
            &runtime,
            &ProviderLogin::default_for(key.kind.clone()),
            true,
            |runtime, login| {
                let entry =
                    super::super::credits::read_credits_cache(&runtime.shared_credits_path())
                        .logins[&login.key()]
                        .clone();
                entry.oauth_floor_at_ms == 0
                    && claim_provider_account_usage(runtime, &login.key(), None)
                        .saved()
                        .is_some()
            },
        );
        results.push(("forced-bypasses-floor", claimed));
    }

    let expected: Vec<_> = results.iter().map(|(case, _)| (*case, true)).collect();
    assert_eq!(results, expected);
}

#[test]
fn published_owner_switch_in_accounts_cache_bypasses_ten_minute_floor_end_to_end() {
    let claude_key: LoginKey = "claude@default".parse().unwrap();
    let ten_min = crate::sidebar::timing::OAUTH_USAGE_TTL.as_millis() as u64;
    let now = crate::utils::time::unix_now_ms();
    let mut results = Vec::new();

    let account_record = |stamp: Option<u64>, owner: Option<&str>| ProviderRecord {
        consecutive_failures: 0,
        version_probed_at_ms: None,
        inputs_stamp: None,
        profile: None,
        probe_error: None,
        login: None,
        probed_at_ms: 1,
        ok: true,
        account: Some(AgentAccount {
            metered: Some(true),
            credentials_updated_at_ms: stamp,
            account_key: owner.map(ToOwned::to_owned),
            ..Default::default()
        }),
        login_at_ms: None,
        stamps: Default::default(),
        live_credentials: Default::default(),
    };

    // 1. Published owner switch in accounts.json bypasses the 10m floor through
    // refresh_account_usage_with both when credentials_stamp moves and when it is None.
    for (case, prior_stamp, new_stamp) in [
        ("refresh-owner-switch-moved-stamp", Some(7), Some(8)),
        ("refresh-owner-switch-no-stamp", None, None),
    ] {
        let (_dir, runtime, snapshot) = metered_claude_room();
        super::super::accounts::write_accounts_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: BTreeMap::from([(
                    claude_key.clone(),
                    account_record(new_stamp, Some("owner-b")),
                )]),
            },
        );
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    claude_key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(AccountUsageIdentity {
                            credentials_stamp: prior_stamp,
                            account_key: Some("owner-a".to_owned()),
                            ..Default::default()
                        }),
                        credentials_stamp: prior_stamp,
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let mut spawned = 0;
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        let claim = super::super::credits::read_credits_cache(&runtime.shared_credits_path())
            .logins[&claude_key]
            .direct_query_claim
            .clone();
        let claim_ok = claim.as_ref().is_some_and(|claim| {
            claim.preflight_account_key.as_deref() == Some("owner-b")
                && claim
                    .hint
                    .as_ref()
                    .and_then(|hint| hint.account_key.as_deref())
                    == Some("owner-b")
        });
        results.push((case, spawned == 1 && claim_ok));
    }

    // 2. Synchronous merge_account_usage_if_due also bypasses the 10m floor on a
    // published owner switch (using an isolated empty CODEX_HOME for a local NoCredentials probe).
    {
        let (dir, runtime) = account_usage_runtime();
        let codex_home = dir.path().join("empty-codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let config_toml = format!("[codex.work]\nhome = {:?}\n", codex_home);
        let accounts_cfg: crate::config::AccountsConfig = toml::from_str(&config_toml).unwrap();
        let catalog = crate::agents::LoginCatalog::from_config(&accounts_cfg).unwrap();
        let logins = RoomLoginSet::new(Some(Default::default()), Some(catalog), BTreeMap::new());
        let login = ProviderLogin::named(
            crate::ids::AgentKind::new_unchecked("codex"),
            "work".parse().unwrap(),
            codex_home,
        )
        .unwrap();
        let key = login.key();
        super::super::accounts::write_accounts_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: BTreeMap::from([(key.clone(), account_record(None, Some("owner-b")))]),
            },
        );
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(AccountUsageIdentity {
                            account_key: Some("owner-a".to_owned()),
                            ..Default::default()
                        }),
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let ran = merge_account_usage_if_due(&runtime, &login, &logins);
        let entry = super::super::credits::read_credits_cache(&runtime.shared_credits_path())
            .logins[&key]
            .clone();
        results.push((
            "sync-merge-owner-switch",
            ran && entry.account_key.as_deref() == Some("owner-b"),
        ));
    }

    // 3. Same-owner credential stamp move stays behind the 10m floor.
    {
        let (_dir, runtime, snapshot) = metered_claude_room();
        super::super::accounts::write_accounts_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: BTreeMap::from([(
                    claude_key.clone(),
                    account_record(Some(8), Some("owner-a")),
                )]),
            },
        );
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    claude_key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(AccountUsageIdentity {
                            credentials_stamp: Some(7),
                            account_key: Some("owner-a".to_owned()),
                            ..Default::default()
                        }),
                        credentials_stamp: Some(7),
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let mut spawned = 0;
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        results.push(("same-owner-stamp-holds-floor", spawned == 0));
    }

    // 4. An older/pre-probe oauth_read_hint with account_key: None stays fresh
    // past the 10m floor when accounts.json publishes the same entry.account_key.
    {
        let (_dir, runtime, snapshot) = metered_claude_room();
        let past_floor = now - ten_min - 5_000;
        super::super::accounts::write_accounts_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: BTreeMap::from([(
                    claude_key.clone(),
                    account_record(Some(7), Some("owner-a")),
                )]),
            },
        );
        super::super::credits::write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    claude_key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: past_floor,
                        oauth_floor_at_ms: past_floor,
                        oauth_read_hint: Some(AccountUsageIdentity {
                            credentials_stamp: Some(7),
                            account_key: None,
                            ..Default::default()
                        }),
                        auth_settled: true,
                        credentials_stamp: Some(7),
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let mut spawned = 0;
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        results.push(("ownerless-hint-matches-entry-owner", spawned == 0));
    }

    let expected: Vec<_> = results.iter().map(|(case, _)| (*case, true)).collect();
    assert_eq!(results, expected);
}

fn read_quota_records(runtime: &RuntimePaths) -> Vec<crate::agents::spending::quota::QuotaRecord> {
    let dir = runtime.spending_history.quota_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    let mut records = Vec::new();
    for path in paths {
        let bytes = std::fs::read(path).unwrap();
        for line in bytes.split(|byte| *byte == b'\n').filter(|l| !l.is_empty()) {
            records.push(serde_json::from_slice(line).unwrap());
        }
    }
    records
}

fn quota_window(
    duration_mins: u32,
    used_percentage: Option<u8>,
    resets_at: Option<Timestamp>,
    observed_at: Timestamp,
) -> RateLimitWindow {
    RateLimitWindow {
        duration_mins: Some(duration_mins),
        used_percentage,
        resets_at,
        observed_at: Some(observed_at),
        source: crate::agents::context::WindowSource::Authoritative,
        ..Default::default()
    }
}

fn seed_account_record(
    runtime: &RuntimePaths,
    key: &LoginKey,
    account_id: Option<&str>,
    plan: Option<&str>,
) {
    let account = AgentAccount {
        account_id: account_id.map(str::to_owned),
        plan: plan.map(str::to_owned),
        ..Default::default()
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache {
            logins: BTreeMap::from([(
                key.clone(),
                ProviderRecord {
                    probed_at_ms: 1,
                    ok: true,
                    account: Some(account),
                    ..Default::default()
                },
            )]),
        },
    )
    .unwrap();
}

#[test]
fn quota_ledger_records_snapshots_through_publish_and_direct_completion() {
    let (dir, runtime) = account_usage_runtime();
    let key: LoginKey = "codex@default".parse().unwrap();
    let login = ProviderLogin::default_for(key.kind.clone());
    let env = BTreeMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
    let resolved = Some((&login, &env));
    seed_account_record(&runtime, &key, Some("acct-1"), Some("pro"));
    let t0: Timestamp = "2026-06-01T10:00:00Z".parse().unwrap();
    let reset_5h = t0 + jiff::SignedDuration::from_hours(4);
    let reset_7d = t0 + jiff::SignedDuration::from_hours(120);

    // 1. First reading via publish_account_usage_snapshot writes with plan/capacity.
    assert!(publish_account_usage_snapshot(
        &runtime,
        &key,
        resolved,
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![
                    quota_window(300, Some(20), Some(reset_5h), t0),
                    quota_window(10_080, Some(10), Some(reset_7d), t0),
                ],
            }),
            ..Default::default()
        },
        t0.as_millisecond() as u64,
    ));
    let records = read_quota_records(&runtime);
    assert_eq!(records.len(), 1);
    let crate::agents::spending::quota::QuotaRecordBody::Snapshot(first) = &records[0].body else {
        panic!("expected snapshot");
    };
    assert_eq!(first.at, t0);
    assert_eq!(first.account_id.as_deref(), Some("acct-1"));
    assert_eq!(first.plan.as_deref(), Some("pro"));
    assert_eq!(first.plan_key.as_deref(), Some("pro_200"));
    assert_eq!(first.capacity.as_ref().map(|c| c.units), Some(2000));

    // 2. Identical reading inside the hour writes nothing (via direct completion).
    let t1 = t0 + jiff::SignedDuration::from_mins(20);
    let claim = claim_provider_account_usage(&runtime, &key, None)
        .saved()
        .unwrap();
    assert_eq!(
        complete_direct_account_usage_with_login(
            &runtime,
            &key,
            resolved,
            claim,
            crate::agents::AccountUsageProbe::Found {
                identity: AccountUsageIdentity::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(AgentRateLimits {
                        windows: vec![
                            quota_window(300, Some(20), Some(reset_5h), t1),
                            quota_window(10_080, Some(10), Some(reset_7d), t1),
                        ],
                    }),
                    ..Default::default()
                },
            },
            t1.as_millisecond() as u64,
        ),
        CreditsWrite::Saved(())
    );
    assert_eq!(read_quota_records(&runtime).len(), 1);

    // 3. Plan/capacity/account_id change alone inside the hour writes nothing.
    seed_account_record(&runtime, &key, Some("acct-2"), Some("plus"));
    let t2 = t0 + jiff::SignedDuration::from_mins(30);
    assert!(publish_account_usage_snapshot(
        &runtime,
        &key,
        resolved,
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![
                    quota_window(300, Some(20), Some(reset_5h), t2),
                    quota_window(10_080, Some(10), Some(reset_7d), t2),
                ],
            }),
            ..Default::default()
        },
        t2.as_millisecond() as u64,
    ));
    assert_eq!(read_quota_records(&runtime).len(), 1);

    // 4. Older reading is skipped even if windows differ.
    let earlier = t0 - jiff::SignedDuration::from_mins(5);
    assert!(publish_account_usage_snapshot(
        &runtime,
        &key,
        resolved,
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![
                    quota_window(300, Some(99), Some(reset_5h), earlier),
                    quota_window(10_080, Some(10), Some(reset_7d), earlier),
                ],
            }),
            ..Default::default()
        },
        earlier.as_millisecond() as u64,
    ));
    assert_eq!(read_quota_records(&runtime).len(), 1);

    // 5. Same reading one hour later writes an hourly anchor (via direct completion).
    let t3 = t0 + jiff::SignedDuration::from_hours(1);
    super::super::credits::force_invalidate_oauth_read(&runtime, &key.clone().into());
    let claim = claim_provider_account_usage(&runtime, &key, None)
        .saved()
        .unwrap();
    assert_eq!(
        complete_direct_account_usage_with_login(
            &runtime,
            &key,
            resolved,
            claim,
            crate::agents::AccountUsageProbe::Found {
                identity: AccountUsageIdentity::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(AgentRateLimits {
                        windows: vec![
                            quota_window(300, Some(20), Some(reset_5h), t3),
                            quota_window(10_080, Some(10), Some(reset_7d), t3),
                        ],
                    }),
                    ..Default::default()
                },
            },
            t3.as_millisecond() as u64,
        ),
        CreditsWrite::Saved(())
    );
    assert_eq!(read_quota_records(&runtime).len(), 2);

    // 6. Omitted window does not stamp synthesized lifted markers into the ledger; key-set change
    //    itself writes the raw incoming reading (only the 7d window).
    let t4 = t3 + jiff::SignedDuration::from_mins(5);
    assert!(publish_account_usage_snapshot(
        &runtime,
        &key,
        resolved,
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![quota_window(10_080, Some(10), Some(reset_7d), t4)],
            }),
            ..Default::default()
        },
        t4.as_millisecond() as u64,
    ));
    let records = read_quota_records(&runtime);
    assert_eq!(records.len(), 3);
    let crate::agents::spending::quota::QuotaRecordBody::Snapshot(omitted) = &records[2].body
    else {
        panic!("expected snapshot");
    };
    assert_eq!(
        omitted.windows.len(),
        1,
        "ledger stores raw incoming reading without synthesized lifted markers"
    );
    assert_eq!(omitted.windows[0].duration_mins, Some(10_080));
    assert!(!omitted.windows[0].lifted);

    // 7. Used percentage change writes.
    let t5 = t4 + jiff::SignedDuration::from_mins(5);
    assert!(publish_account_usage_snapshot(
        &runtime,
        &key,
        resolved,
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![quota_window(10_080, Some(25), Some(reset_7d), t5)],
            }),
            ..Default::default()
        },
        t5.as_millisecond() as u64,
    ));
    assert_eq!(read_quota_records(&runtime).len(), 4);
}

#[test]
fn quota_ledger_skips_unsaved_merge_and_survives_append_failure() {
    let key: LoginKey = "codex@default".parse().unwrap();
    let login = ProviderLogin::default_for(key.kind.clone());
    let t0: Timestamp = "2026-06-01T10:00:00Z".parse().unwrap();
    let reset = t0 + jiff::SignedDuration::from_hours(4);

    // Unsaved merge (cache path blocked by directory) writes nothing to the ledger.
    let (blocked_dir, blocked) = account_usage_runtime();
    let blocked_env =
        BTreeMap::from([("HOME".to_owned(), blocked_dir.path().display().to_string())]);
    std::fs::create_dir(RateLimitsCache::shared_path(&blocked)).unwrap();
    assert!(!publish_account_usage_snapshot(
        &blocked,
        &key,
        Some((&login, &blocked_env)),
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![quota_window(300, Some(20), Some(reset), t0)],
            }),
            ..Default::default()
        },
        t0.as_millisecond() as u64,
    ));
    assert!(read_quota_records(&blocked).is_empty());

    // Ledger append failure (quota dir blocked by a regular file) warns and leaves
    // publication result true.
    let (dir, runtime) = account_usage_runtime();
    let env = BTreeMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
    std::fs::create_dir_all(&runtime.spending_history.history_root).unwrap();
    std::fs::write(runtime.spending_history.quota_dir(), b"not-a-dir").unwrap();
    assert!(publish_account_usage_snapshot(
        &runtime,
        &key,
        Some((&login, &env)),
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![quota_window(300, Some(20), Some(reset), t0)],
            }),
            ..Default::default()
        },
        t0.as_millisecond() as u64,
    ));
}

#[test]
fn two_homes_sharing_accounts_with_different_login_names_write_one_identity() {
    let dir = tempfile::tempdir().unwrap();
    let shared_accounts = dir.path().join("shared-accounts");
    let credential_dir = shared_accounts.join("codex/corp");
    std::fs::create_dir_all(&credential_dir).unwrap();
    let history = crate::disk::paths::SpendingHistoryPaths::under(&shared_accounts);

    let mut home_a = RuntimePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("home-a"),
    )
    .unwrap();
    home_a.spending_history = history.clone();
    home_a.ensure_shared_dirs().unwrap();

    let mut home_b = RuntimePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("home-b"),
    )
    .unwrap();
    home_b.spending_history = history;
    home_b.ensure_shared_dirs().unwrap();

    let mut config_a = crate::config::MachineConfig::default();
    config_a.accounts.codex.insert(
        "work".parse().unwrap(),
        crate::config::NamedAccount {
            home: Some(credential_dir.clone()),
            ..Default::default()
        },
    );
    let mut config_b = crate::config::MachineConfig::default();
    config_b.accounts.codex.insert(
        "team".parse().unwrap(),
        crate::config::NamedAccount {
            home: Some(credential_dir),
            ..Default::default()
        },
    );
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    let login_a = crate::agents::LoginCatalog::from_config(&config_a.accounts)
        .unwrap()
        .select(&codex, &"work".parse().unwrap())
        .unwrap();
    let login_b = crate::agents::LoginCatalog::from_config(&config_b.accounts)
        .unwrap()
        .select(&codex, &"team".parse().unwrap())
        .unwrap();
    let t0: Timestamp = "2026-06-01T10:00:00Z".parse().unwrap();
    let t1 = t0 + jiff::SignedDuration::from_mins(15);
    let t2 = t0 + jiff::SignedDuration::from_mins(30);
    let reset = t0 + jiff::SignedDuration::from_hours(4);

    let env = BTreeMap::new();
    // Home A writes under login name `work`.
    assert!(publish_account_usage_snapshot(
        &home_a,
        &login_a.key(),
        Some((&login_a, &env)),
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![quota_window(300, Some(25), Some(reset), t0)],
            }),
            ..Default::default()
        },
        t0.as_millisecond() as u64,
    ));
    assert_eq!(read_quota_records(&home_a).len(), 1);

    // Home B writes identical windows under login name `team` inside the hour:
    // dedupes against Home A's snapshot because both map to one identity.
    let key_b = login_b.key();
    let claim_b = claim_provider_account_usage(&home_b, &key_b, None)
        .saved()
        .unwrap();
    assert_eq!(
        complete_direct_account_usage_with_login(
            &home_b,
            &key_b,
            Some((&login_b, &env)),
            claim_b,
            crate::agents::AccountUsageProbe::Found {
                identity: AccountUsageIdentity::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(AgentRateLimits {
                        windows: vec![quota_window(300, Some(25), Some(reset), t1)],
                    }),
                    ..Default::default()
                },
            },
            t1.as_millisecond() as u64,
        ),
        CreditsWrite::Saved(())
    );
    assert_eq!(read_quota_records(&home_a).len(), 1);

    // Home B sees a change and writes with the exact same relative identity.
    assert!(publish_account_usage_snapshot(
        &home_b,
        &key_b,
        Some((&login_b, &env)),
        AccountUsageIdentity::default(),
        AccountUsageSnapshot {
            rate_limits: Some(AgentRateLimits {
                windows: vec![quota_window(300, Some(40), Some(reset), t2)],
            }),
            ..Default::default()
        },
        t2.as_millisecond() as u64,
    ));
    let records = read_quota_records(&home_a);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].identity(), records[1].identity());
    assert_eq!(
        records[0].identity().home,
        std::path::Path::new("codex/corp")
    );
}

#[test]
fn quota_ledger_files_default_reading_under_native_home_when_declared_home_is_exported() {
    let dir = tempfile::tempdir().unwrap();
    let home_root = dir.path().join("user-home");
    let native_codex = home_root.join(".codex");
    let work_codex = dir.path().join("accounts/codex/work");
    std::fs::create_dir_all(&native_codex).unwrap();
    std::fs::create_dir_all(&work_codex).unwrap();

    let mut runtime = RuntimePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("rimz-home"),
    )
    .unwrap();
    runtime.spending_history =
        crate::disk::paths::SpendingHistoryPaths::under(&dir.path().join("accounts"));
    runtime.ensure_shared_dirs().unwrap();

    let mut config = crate::config::MachineConfig::default();
    config.accounts.codex.insert(
        "work".parse().unwrap(),
        crate::config::NamedAccount {
            home: Some(work_codex.clone()),
            ..Default::default()
        },
    );
    let (catalog, errors) = crate::agents::LoginCatalog::room_view(&config.accounts);
    assert!(errors.is_empty());
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), home_root.display().to_string()),
        ("CODEX_HOME".to_owned(), work_codex.display().to_string()),
    ]);
    let set = RoomLoginSet::new(
        Some(crate::agents::RoomAccounts::default()),
        Some(catalog),
        ambient,
    );

    let key: LoginKey = "codex@default".parse().unwrap();
    let claim = claim_provider_account_usage(&runtime, &key, None)
        .saved()
        .unwrap();
    let t0: Timestamp = "2026-06-01T10:00:00Z".parse().unwrap();
    let reset = t0 + jiff::SignedDuration::from_hours(4);

    let mut probed_codex_home = None;
    let wrote = refresh_claimed_account_usage_with(
        &runtime,
        &key,
        claim,
        None,
        &set,
        |_, _, _| None,
        |_, env, _| {
            probed_codex_home = env.get("CODEX_HOME").cloned();
            crate::agents::AccountUsageProbe::Found {
                identity: AccountUsageIdentity::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(AgentRateLimits {
                        windows: vec![quota_window(300, Some(33), Some(reset), t0)],
                    }),
                    ..Default::default()
                },
            }
        },
    );
    assert!(wrote);
    assert_eq!(
        probed_codex_home, None,
        "default probe must strip exported declared CODEX_HOME"
    );

    let records = read_quota_records(&runtime);
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].identity().home,
        std::fs::canonicalize(&native_codex).unwrap(),
        "default reading must file under native home, not exported declared home or process HOME"
    );
}

#[test]
fn usage_refresh_claims_unmetered_deepseek_only_and_skips_undecided_and_api_key_panels() {
    let (_dir, runtime) = account_usage_runtime();
    let unmetered_panel = |kind: &str, undecided: bool| {
        let mut p = provider_panel(kind, Vec::new());
        p.metered = false;
        p.undecided = undecided;
        p.logged_in = true;
        p
    };
    let snapshot = snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![
            unmetered_panel("deepseek", false),
            unmetered_panel("claude", false),
            unmetered_panel("pi", false),
            unmetered_panel("opencode", false),
            unmetered_panel("grok", false),
            unmetered_panel("qwen", false),
        ],
    );
    let mut spawned = Vec::new();
    refresh_account_usage_with(
        &snapshot,
        &runtime,
        &RoomLoginSet::native(),
        |_, key, _, _| {
            spawned.push(key.kind.as_str().to_owned());
            true
        },
    );
    assert_eq!(spawned, vec!["deepseek"]);

    // An undecided DeepSeek panel must not schedule a direct read.
    let (_dir2, runtime2) = account_usage_runtime();
    let undecided = snapshot_with_panels(
        runtime2.workspace_id.clone(),
        vec![unmetered_panel("deepseek", true)],
    );
    let mut spawned_undecided = Vec::new();
    refresh_account_usage_with(
        &undecided,
        &runtime2,
        &RoomLoginSet::native(),
        |_, key, _, _| {
            spawned_undecided.push(key.kind.as_str().to_owned());
            true
        },
    );
    assert!(spawned_undecided.is_empty());
}

#[test]
fn signed_out_deepseek_panel_schedules_no_unmetered_usage_read() {
    use crate::agents::{AgentAccount, SpendTally, SpendWindow};
    use std::collections::{BTreeMap, BTreeSet};

    let ds_key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("deepseek"));
    let logins = BTreeSet::from([ds_key.clone()]);
    let spending = BTreeMap::from([(
        ds_key.clone(),
        SpendTally {
            year: SpendWindow {
                usd: 5.0,
                sessions: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let run_for = |probed: BTreeMap<LoginKey, AgentAccount>| {
        let (_dir, runtime) = account_usage_runtime();
        let mut snapshot = SidebarSnapshot::build(
            runtime.workspace_id.clone(),
            Vec::new(),
            jiff::Timestamp::UNIX_EPOCH,
        );
        snapshot.agents = vec![crate::testkit::agent_state(
            "deepseek",
            "s1",
            jiff::Timestamp::UNIX_EPOCH,
        )]
        .into();
        let snapshot = snapshot.with_provider_aggregates(
            &crate::config::AccountsConfig::default(),
            &probed,
            &BTreeMap::new(),
            &spending,
            &logins,
        );
        let mut spawned = Vec::new();
        refresh_account_usage_with(
            &snapshot,
            &runtime,
            &RoomLoginSet::native(),
            |_, key, _, _| {
                spawned.push(key.kind.as_str().to_owned());
                true
            },
        );
        spawned
    };

    // Absent account record (signed out or API-key only) starts no read.
    assert!(run_for(BTreeMap::new()).is_empty());
    // Logged-out version-only stub with historical spend starts no read.
    assert!(
        run_for(BTreeMap::from([(
            ds_key.clone(),
            AgentAccount {
                version: Some("0.20.2".to_owned()),
                ..Default::default()
            },
        )]))
        .is_empty()
    );
    // Probed signed-in unmetered DeepSeek account still schedules a read.
    assert_eq!(
        run_for(BTreeMap::from([(
            ds_key,
            AgentAccount {
                metered: Some(false),
                account_key: Some("hash-a".to_owned()),
                ..Default::default()
            },
        )])),
        vec!["deepseek"]
    );
}
