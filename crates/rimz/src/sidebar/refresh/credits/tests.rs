use std::time::Duration;

use uuid::Uuid;

use super::*;
use crate::SpendWindow;
use crate::agents::SpendTally;
use crate::ids::WorkspaceId;
use crate::store::snapshot::{ProviderPlan, SidebarProviderPanel};

mod cadence;

fn runtime() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn identity(
    stamp: Option<u64>,
    key: Option<&str>,
    scope: ProviderAccountScope,
) -> AccountUsageIdentity {
    AccountUsageIdentity {
        credentials_stamp: stamp,
        account_key: key.map(ToOwned::to_owned),
        scope,
    }
}

fn nonce(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

fn cache_with_reading(key: LoginKey, entry: ProviderCreditsEntry) -> CreditsCache {
    let Some(hint) = entry
        .oauth_read_hint
        .as_ref()
        .filter(|hint| hint.scope != entry.scope)
    else {
        return CreditsCache {
            logins: BTreeMap::from([(key, entry)]),
            ..Default::default()
        };
    };
    let mut cache = CreditsCache::default();
    *cache.entry_mut(&AccountUsageKey::new(key.clone(), hint.scope.clone())) =
        ProviderCreditsEntry {
            scope: hint.scope.clone(),
            oauth_read_at_ms: entry.oauth_read_at_ms,
            oauth_floor_at_ms: entry.oauth_floor_at_ms,
            oauth_read_hint: Some(hint.clone()),
            auth_settled: entry.auth_settled,
            consecutive_failures: entry.consecutive_failures,
            ..Default::default()
        };
    let usage_key = AccountUsageKey::new(key, entry.scope.clone());
    *cache.entry_mut(&usage_key) = entry;
    cache
}

#[test]
fn scoped_claims_leases_and_published_hints_do_not_interfere() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let now = unix_now_ms();
    let anthropic = identity(
        Some(7),
        Some("a"),
        ProviderAccountScope::sub_provider("anthropic", "oauth"),
    );
    let openai = identity(
        Some(7),
        Some("o"),
        ProviderAccountScope::sub_provider("openai", "oauth"),
    );
    let claim_a = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(anthropic.clone()),
        now,
        nonce(1),
    )
    .saved()
    .unwrap();
    let claim_o = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(openai.clone()),
        now,
        nonce(2),
    )
    .saved();
    assert_eq!(
        claim_o,
        Some(nonce(2)),
        "another credential must have its own lease"
    );
    let claim_o = claim_o.unwrap();
    assert!(account_usage_claim_matches(&runtime, &key, claim_a));
    assert!(account_usage_claim_matches(&runtime, &key, claim_o));
    assert!(cancel_provider_account_usage_claim(&runtime, &key, claim_a));
    assert!(account_usage_claim_matches(&runtime, &key, claim_o));
    let claim_a = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(anthropic.clone()),
        now,
        nonce(3),
    )
    .saved()
    .unwrap();
    assert!(!renew_provider_account_usage_claim_at(
        &runtime,
        &key,
        nonce(1),
        now + 1
    ));
    assert!(renew_provider_account_usage_claim_at(
        &runtime,
        &key,
        claim_o,
        now + 1
    ));
    for (claim, reading, plan) in [
        (claim_a, &anthropic, "Anthropic"),
        (claim_o, &openai, "OpenAI"),
    ] {
        assert!(
            complete_provider_account_usage(
                &runtime,
                &key,
                claim,
                AccountUsageProbe::Found {
                    identity: reading.clone(),
                    snapshot: AccountUsageSnapshot {
                        plan: Some(plan.to_owned()),
                        ..Default::default()
                    },
                }
            )
            .saved()
            .is_some()
        );
    }
    let cache = read_credits_cache(&runtime.shared_credits_path());
    let json = serde_json::to_value(cache).unwrap();
    assert!(
        json["logins"].as_object().unwrap().is_empty(),
        "sub-provider writers never use legacy logins"
    );
    assert_eq!(
        json["scoped"]["pi@default/anthropic/oauth"]["plan"],
        "Anthropic"
    );
    assert_eq!(json["scoped"]["pi@default/openai/oauth"]["plan"], "OpenAI");
    for hint in [&anthropic, &openai] {
        assert_eq!(
            claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(hint.clone()),
                now + 2,
                nonce(4)
            )
            .saved(),
            None
        );
    }
    let same_owner_moved = AccountUsageIdentity {
        credentials_stamp: Some(8),
        ..anthropic.clone()
    };
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(same_owner_moved),
            now + 2,
            nonce(4)
        )
        .saved(),
        None,
        "same-owner stamp rewrite waits out the 10m floor"
    );
    let moved_owner = AccountUsageIdentity {
        account_key: Some("a2".to_owned()),
        credentials_stamp: Some(8),
        ..anthropic
    };
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_owner),
            now + 2,
            nonce(4)
        )
        .saved(),
        Some(nonce(4))
    );
    assert_eq!(
        claim_provider_account_usage_with_hint_at(&runtime, &key, Some(openai), now + 2, nonce(5))
            .saved(),
        None
    );
}

#[test]
fn a_scope_change_during_completion_keeps_the_other_scopes_live_lease() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let now = unix_now_ms();
    let prior = identity(Some(7), None, ProviderAccountScope::KindWide);
    let current = identity(
        Some(8),
        Some("owner"),
        ProviderAccountScope::sub_provider("openai", "oauth"),
    );
    let old_claim = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(prior.clone()),
        now,
        nonce(1),
    )
    .saved()
    .unwrap();
    let current_claim = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(current.clone()),
        now,
        nonce(2),
    )
    .saved()
    .unwrap();
    complete_provider_account_usage(
        &runtime,
        &key,
        old_claim,
        AccountUsageProbe::Found {
            identity: current,
            snapshot: AccountUsageSnapshot::default(),
        },
    )
    .saved()
    .unwrap();
    assert!(
        account_usage_claim_matches(&runtime, &key, current_claim),
        "publishing the newly resolved scope must not revoke its other worker"
    );
    assert_eq!(
        claim_provider_account_usage_with_hint_at(&runtime, &key, Some(prior), now + 1, nonce(3))
            .saved(),
        None,
        "the original hint still waits its own attempt floor"
    );
}

#[test]
fn changed_scope_completions_preserve_the_target_scopes_partial_display() {
    for (failed, repeats_identity) in [(false, true), (true, true), (true, false)] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "pi@default".parse().unwrap();
        let current = identity(
            Some(8),
            Some("owner"),
            ProviderAccountScope::sub_provider("openai", "oauth"),
        );
        let credits = ExtraCredits::known(None, Some(12.0), None);
        merge_provider_realtime_usage(
            &runtime,
            &key,
            current.clone(),
            AccountUsageSnapshot {
                plan: Some("pro".to_owned()),
                extra_credits: Some(credits.clone()),
                ..Default::default()
            },
        );
        let claim = claim_provider_account_usage(
            &runtime,
            &key,
            Some(identity(
                Some(7),
                Some("old-owner"),
                ProviderAccountScope::KindWide,
            )),
        )
        .saved()
        .unwrap();
        let usage_key = AccountUsageKey::new(key.clone(), current.scope.clone());
        let mut probe_identity = current.clone();
        if !repeats_identity {
            probe_identity.account_key = None;
            probe_identity.credentials_stamp = None;
        }
        let probe = if failed {
            AccountUsageProbe::Failed(probe_identity)
        } else {
            AccountUsageProbe::Found {
                identity: probe_identity,
                snapshot: AccountUsageSnapshot::default(),
            }
        };
        let completion = complete_provider_account_usage(&runtime, &key, claim, probe)
            .saved()
            .unwrap();
        let cache = read_credits_cache(&runtime.shared_credits_path());
        let entry = cache.get(&usage_key).unwrap();
        assert_eq!(entry.plan.as_deref(), Some("pro"), "failed={failed}");
        assert_eq!(entry.extra_credits, Some(credits), "failed={failed}");
        assert!(entry.ok);
        assert_eq!(completion.identity, current);
        assert!(!completion.account_changed);
    }
}

#[test]
fn a_kind_wide_claim_does_not_wait_on_a_legacy_scoped_lease() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let now = unix_now_ms();
    let scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let mut prior = claimed_entry(nonce(1), scope);
    prior.oauth_read_at_ms = 0;
    prior.direct_query_claim.as_mut().unwrap().claimed_at_ms = now;
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(key.clone(), prior)]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(Default::default()),
            now,
            nonce(2)
        )
        .saved(),
        Some(nonce(2)),
        "a matching-scope legacy fallback must not block another scope"
    );
    assert!(account_usage_claim_matches(&runtime, &key, nonce(1)));
}

#[test]
fn scoped_credits_prefer_the_new_map_and_migrate_matching_legacy_readings() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "pi@default".parse().unwrap();
    let scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let now = unix_now_ms();
    let entry = |remaining| ProviderCreditsEntry {
        scope: scope.clone(),
        observed_at_ms: now,
        ok: true,
        extra_credits: Some(ExtraCredits::known(None, Some(remaining), None)),
        ..Default::default()
    };
    let mut json = serde_json::json!({
        "refreshed_at_ms": now,
        "logins": {"pi@default": entry(5.0)},
        "scoped": {"pi@default/anthropic/oauth": entry(9.0)}
    });
    for (scoped, expected) in [(true, Some(9.0)), (false, Some(5.0))] {
        if !scoped {
            json["scoped"] = serde_json::json!({});
        }
        let cache = serde_json::from_value(json.clone()).unwrap();
        let mut panel = crate::sidebar::test_support::provider_panel("pi", Vec::new());
        panel.account_scope = scope.clone();
        let mut snapshot = crate::sidebar::test_support::snapshot_with_panels(
            runtime.workspace_id.clone(),
            vec![panel],
        );
        apply_credits_cache_with(
            &mut snapshot,
            &cache,
            &AccountsConfig::default(),
            &RoomLoginSet::native(),
            now,
        );
        assert_eq!(
            snapshot.providers[0]
                .extra_credits
                .as_ref()
                .and_then(ExtraCredits::remaining_usd_left),
            expected,
            "scoped={scoped}"
        );
    }
    let cache = serde_json::from_value(json).unwrap();
    write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();
    merge_provider_realtime_usage(
        &runtime,
        &key,
        identity(None, None, scope),
        AccountUsageSnapshot {
            plan: Some("new".to_owned()),
            ..Default::default()
        },
    );
    let json = serde_json::to_value(read_credits_cache(&runtime.shared_credits_path())).unwrap();
    assert!(json["logins"].get("pi@default").is_none());
    assert_eq!(json["scoped"]["pi@default/anthropic/oauth"]["plan"], "new");
}

#[test]
fn alternate_credits_and_entitlement_follow_their_own_scope() {
    let (_dir, runtime) = runtime();
    let now = unix_now_ms();
    let scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let mut top = panel("pi", false);
    let mut alternate = panel("pi", true);
    alternate.account_scope = scope.clone();
    alternate.plan = Some(ProviderPlan {
        tier: "Anthropic OAuth".to_owned(),
        name: None,
    });
    top.alternates = vec![alternate];
    let key = AccountUsageKey::new("pi@default".parse().unwrap(), scope.clone());
    let mut results = Vec::new();
    for entitlement in [Entitlement::Ok, Entitlement::Lapsed { since_ms: now }] {
        let mut cache = CreditsCache::default();
        *cache.entry_mut(&key) = ProviderCreditsEntry {
            scope: scope.clone(),
            entitlement,
            observed_at_ms: now,
            ok: true,
            plan: Some("Anthropic OAuth".to_owned()),
            extra_credits: Some(ExtraCredits::known(None, Some(9.0), None)),
            ..Default::default()
        };
        let mut snapshot = crate::sidebar::test_support::snapshot_with_panels(
            runtime.workspace_id.clone(),
            vec![top.clone()],
        );
        apply_credits_cache_with(
            &mut snapshot,
            &cache,
            &AccountsConfig::default(),
            &RoomLoginSet::native(),
            now,
        );
        let panel = &snapshot.providers[0];
        assert_eq!(panel.entitlement, Entitlement::Ok);
        let alternate = &panel.alternates[0];
        results.push((
            alternate.entitlement,
            alternate.plan_label(),
            alternate
                .extra_credits
                .as_ref()
                .and_then(ExtraCredits::remaining_usd_left),
        ));
    }
    assert_eq!(
        results,
        [
            (
                Entitlement::Ok,
                Some("Anthropic OAuth".to_owned()),
                Some(9.0)
            ),
            (Entitlement::Lapsed { since_ms: now }, None, None),
        ]
    );
}

#[test]
fn unchanged_published_hint_brakes_reads_despite_a_different_probe_identity() {
    let hint = identity(Some(7), None, ProviderAccountScope::KindWide);
    let sub = ProviderAccountScope::sub_provider("openai", "oauth");
    for probe_identity in [
        identity(Some(8), None, ProviderAccountScope::KindWide),
        identity(Some(7), None, sub.clone()),
        identity(Some(8), None, sub.clone()),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "codex@default".parse().unwrap();
        let now = 1_000_000;
        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            now - 1,
            nonce(1),
        )
        .saved()
        .unwrap();
        let (entry, _) = read_credits_cache(&runtime.shared_credits_path()).logins[&key]
            .clone()
            .complete_account_usage(
                claim,
                AccountUsageProbe::Found {
                    identity: probe_identity.clone(),
                    snapshot: AccountUsageSnapshot::default(),
                },
                now,
            )
            .unwrap();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &cache_with_reading(key.clone(), entry),
        )
        .unwrap();
        let floor = OAUTH_USAGE_TTL.as_millis() as u64;
        let sub_is_fresh = probe_identity.scope == sub;
        for (at, current_hint, due) in [
            (now + 1, Some(hint.clone()), false),
            (now + floor, Some(hint.clone()), false),
            (now + floor + 1, Some(hint.clone()), true),
            (
                now + 1,
                Some(identity(Some(8), None, hint.scope.clone())),
                false,
            ),
            (
                now + floor,
                Some(identity(Some(8), None, hint.scope.clone())),
                true,
            ),
            (
                now + 1,
                Some(identity(Some(7), None, sub.clone())),
                !sub_is_fresh,
            ),
            (
                now + floor,
                Some(identity(Some(7), None, sub.clone())),
                true,
            ),
            (now + 1, None, false),
            (now + floor, None, true),
        ] {
            let claim = claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                current_hint.clone(),
                at,
                nonce(2),
            )
            .saved();
            assert_eq!(
                claim.is_some(),
                due,
                "probe={probe_identity:?}, hint={current_hint:?}, elapsed={}",
                at - now,
            );
            if let Some(claim) = claim {
                assert!(cancel_provider_account_usage_claim(&runtime, &key, claim));
            }
        }
    }
}

#[test]
fn absent_recorded_hint_preserves_the_prechange_read_cadence() {
    let hint = identity(Some(7), None, ProviderAccountScope::KindWide);
    let floor = OAUTH_USAGE_TTL.as_millis() as u64;
    for (case, reading, due_at_1, due_at_floor) in [
        (
            "agreeing reading",
            identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
            false,
            false,
        ),
        (
            "stamp lag",
            identity(Some(8), Some("owner"), ProviderAccountScope::KindWide),
            false,
            true,
        ),
        (
            "scope lag",
            identity(
                Some(7),
                Some("owner"),
                ProviderAccountScope::sub_provider("openai", "oauth"),
            ),
            true,
            true,
        ),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "codex@default".parse().unwrap();
        let now = 1_000_000;
        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            now - 1,
            nonce(1),
        )
        .saved()
        .unwrap();
        let mut cache = read_credits_cache(&runtime.shared_credits_path());
        let (mut entry, _) = cache
            .logins
            .remove(&key)
            .unwrap()
            .complete_account_usage(
                claim,
                AccountUsageProbe::Found {
                    identity: reading.clone(),
                    snapshot: AccountUsageSnapshot::default(),
                },
                now,
            )
            .unwrap();
        assert_eq!(entry.oauth_read_hint, Some(hint.clone()));
        entry.oauth_read_hint = None;
        cache.logins.insert(key.clone(), entry);
        write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();

        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            now + 1,
            nonce(2),
        )
        .saved();
        assert_eq!(claim.is_some(), due_at_1, "{case}, elapsed=1");
        let (at, claim) = if let Some(claim) = claim {
            (now + 1, claim)
        } else {
            let at_floor = claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(hint.clone()),
                now + floor,
                nonce(2),
            )
            .saved();
            assert_eq!(at_floor.is_some(), due_at_floor, "{case}, elapsed=floor");
            if let Some(claim) = at_floor {
                (now + floor, claim)
            } else {
                let at = now + floor + 1;
                let claim = claim_provider_account_usage_with_hint_at(
                    &runtime,
                    &key,
                    Some(hint.clone()),
                    at,
                    nonce(2),
                )
                .saved()
                .unwrap();
                (at, claim)
            }
        };
        let mut cache = read_credits_cache(&runtime.shared_credits_path());
        let (entry, _) = cache
            .logins
            .remove(&key)
            .unwrap()
            .complete_account_usage(
                claim,
                AccountUsageProbe::Found {
                    identity: reading,
                    snapshot: AccountUsageSnapshot::default(),
                },
                at + 1,
            )
            .unwrap();
        assert_eq!(entry.oauth_read_hint, Some(hint.clone()));
        write_credits_cache(
            &runtime.shared_credits_path(),
            &cache_with_reading(key.clone(), entry),
        )
        .unwrap();
        assert_eq!(
            claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(hint.clone()),
                at + 2,
                nonce(3),
            )
            .saved(),
            None,
            "{case}, hint recorded again",
        );
    }
}

#[test]
fn unchanged_published_hint_brakes_settled_reads_with_a_newer_probe_stamp() {
    let hint = identity(Some(7), None, ProviderAccountScope::KindWide);
    let newer = identity(Some(8), None, ProviderAccountScope::KindWide);
    for probe in [
        AccountUsageProbe::NoCredentials(newer.clone()),
        AccountUsageProbe::NotEntitled(newer.clone()),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "claude@default".parse().unwrap();
        let now = 1_000_000;
        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            now - 1,
            nonce(1),
        )
        .saved()
        .unwrap();
        let (entry, _) = read_credits_cache(&runtime.shared_credits_path()).logins[&key]
            .clone()
            .complete_account_usage(claim, probe, now)
            .unwrap();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(key.clone(), entry)]),
                ..Default::default()
            },
        )
        .unwrap();
        for (at, current_hint, due) in [
            (
                now + OAUTH_USAGE_TTL.as_millis() as u64 + 1,
                hint.clone(),
                false,
            ),
            (
                now + OAUTH_USAGE_SETTLED_TTL.as_millis() as u64,
                hint.clone(),
                false,
            ),
            (
                now + OAUTH_USAGE_SETTLED_TTL.as_millis() as u64 + 1,
                hint.clone(),
                true,
            ),
            (now + 1, newer.clone(), false),
            (
                now + OAUTH_USAGE_TTL.as_millis() as u64,
                newer.clone(),
                true,
            ),
        ] {
            let claim = claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(current_hint),
                at,
                nonce(2),
            )
            .saved();
            assert_eq!(claim.is_some(), due, "elapsed={}", at - now);
            if let Some(claim) = claim {
                assert!(cancel_provider_account_usage_claim(&runtime, &key, claim));
            }
        }
    }
}

#[test]
fn unfinished_claim_does_not_absorb_a_published_hint_move() {
    for cancel in [true, false] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "claude@default".parse().unwrap();
        let hint = identity(Some(7), Some("old"), ProviderAccountScope::KindWide);
        let moved = identity(Some(8), Some("new"), ProviderAccountScope::KindWide);
        let now = 1_000_000;
        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            now,
            nonce(1),
        )
        .saved()
        .unwrap();
        let mut cache = read_credits_cache(&runtime.shared_credits_path());
        let (entry, _) = cache
            .logins
            .remove(&key)
            .unwrap()
            .complete_account_usage(
                claim,
                AccountUsageProbe::Found {
                    identity: hint,
                    snapshot: AccountUsageSnapshot::default(),
                },
                now,
            )
            .unwrap();
        cache.logins.insert(key.clone(), entry);
        write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();
        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved.clone()),
            now + 1,
            nonce(2),
        )
        .saved()
        .unwrap();
        if cancel {
            assert!(cancel_provider_account_usage_claim(&runtime, &key, claim));
        }
        let at = now + ACCOUNT_USAGE_CLAIM_TTL.as_millis() as u64 + 2;
        assert_eq!(
            claim_provider_account_usage_with_hint_at(&runtime, &key, Some(moved), at, nonce(3))
                .saved(),
            Some(nonce(3)),
            "cancelled={cancel}",
        );
    }
}

#[test]
fn account_usage_cache_derived_claim_identity_uses_only_same_scope_fallbacks() {
    let prior_scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let entry = ProviderCreditsEntry {
        scope: prior_scope.clone(),
        credentials_stamp: Some(7),
        account_key: Some("owner".to_owned()),
        ..Default::default()
    };
    for (hint, expected) in [
        (None, identity(Some(7), Some("owner"), prior_scope.clone())),
        (
            Some(identity(None, None, prior_scope.clone())),
            identity(Some(7), Some("owner"), prior_scope.clone()),
        ),
        (
            Some(identity(Some(8), None, prior_scope.clone())),
            identity(Some(8), Some("owner"), prior_scope.clone()),
        ),
        (
            Some(identity(None, None, ProviderAccountScope::KindWide)),
            identity(None, None, ProviderAccountScope::KindWide),
        ),
        (
            Some(identity(Some(9), None, ProviderAccountScope::KindWide)),
            identity(Some(9), None, ProviderAccountScope::KindWide),
        ),
    ] {
        assert_eq!(cache_derived_claim_identity(&entry, hint), expected);
    }
}

fn claimed_entry(nonce: Uuid, scope: ProviderAccountScope) -> ProviderCreditsEntry {
    ProviderCreditsEntry {
        scope: scope.clone(),
        observed_at_ms: 10,
        oauth_read_at_ms: 1,
        oauth_read_hint: Some(identity(Some(7), None, scope.clone())),
        credentials_stamp: Some(7),
        account_key: Some("owner".to_owned()),
        plan: Some("pro".to_owned()),
        ok: true,
        extra_credits: Some(ExtraCredits::known(None, Some(12.0), None)),
        reset_credits: Some(ResetCredits {
            count: 3,
            soonest_expiry: None,
            expiries: Vec::new(),
            effect: crate::agents::RedeemEffect::RestartsWindow,
            grants: Vec::new(),
        }),
        direct_query_claim: Some(DirectQueryClaim {
            nonce,
            claimed_at_ms: 100,
            hint: Some(identity(Some(7), None, scope.clone())),
            requested_scope: scope,
            credentials_stamp: Some(7),
            preflight_account_key: Some("owner".to_owned()),
        }),
        ..Default::default()
    }
}

fn with_lapse(entry: ProviderCreditsEntry, since_ms: u64) -> ProviderCreditsEntry {
    let mut value = serde_json::to_value(entry).unwrap();
    value["entitlement"] = serde_json::json!({"lapsed":{"since_ms":since_ms}});
    serde_json::from_value(value).unwrap()
}

fn entitlement(entry: &ProviderCreditsEntry) -> serde_json::Value {
    serde_json::to_value(entry).unwrap()["entitlement"].clone()
}

#[test]
fn not_entitled_completion_keeps_first_seen_until_direct_recovery() {
    let claim_nonce = nonce(201);
    let owner = identity(Some(7), Some("owner"), ProviderAccountScope::KindWide);
    let prior = claimed_entry(claim_nonce, owner.scope.clone());
    let (mut next, _) = prior
        .clone()
        .complete_account_usage(
            claim_nonce,
            AccountUsageProbe::NotEntitled(owner.clone()),
            500,
        )
        .unwrap();
    assert_eq!(
        entitlement(&next),
        serde_json::json!({"lapsed":{"since_ms":500}})
    );
    assert!(next.auth_settled);
    assert_eq!(next.plan, prior.plan);
    next.direct_query_claim = prior.direct_query_claim.clone();
    let (mut next, _) = next
        .complete_account_usage(
            claim_nonce,
            AccountUsageProbe::NotEntitled(owner.clone()),
            600,
        )
        .unwrap();
    assert_eq!(
        entitlement(&next),
        serde_json::json!({"lapsed":{"since_ms":500}})
    );
    next.direct_query_claim = prior.direct_query_claim;
    let (next, _) = next
        .complete_account_usage(
            claim_nonce,
            AccountUsageProbe::Found {
                identity: owner,
                snapshot: AccountUsageSnapshot::default(),
            },
            700,
        )
        .unwrap();
    assert_eq!(entitlement(&next), serde_json::json!("ok"));
}

#[test]
fn non_authoritative_completions_preserve_lapse_but_account_change_resets_it() {
    let claim_nonce = nonce(202);
    let owner = identity(Some(7), Some("owner"), ProviderAccountScope::KindWide);
    let prior = with_lapse(claimed_entry(claim_nonce, owner.scope.clone()), 100);
    for probe in [
        AccountUsageProbe::NoCredentials(owner.clone()),
        AccountUsageProbe::Failed(owner),
        AccountUsageProbe::Unsupported,
    ] {
        let (next, _) = prior
            .clone()
            .complete_account_usage(claim_nonce, probe, 500)
            .unwrap();
        assert_eq!(
            entitlement(&next),
            serde_json::json!({"lapsed":{"since_ms":100}})
        );
    }
    for (probe, expected) in [
        (
            AccountUsageProbe::NoCredentials(identity(
                Some(8),
                Some("other"),
                ProviderAccountScope::KindWide,
            )),
            serde_json::json!("ok"),
        ),
        (
            AccountUsageProbe::NotEntitled(identity(
                Some(8),
                Some("other"),
                ProviderAccountScope::KindWide,
            )),
            serde_json::json!({"lapsed":{"since_ms":500}}),
        ),
    ] {
        let (next, completion) = prior
            .clone()
            .complete_account_usage(claim_nonce, probe, 500)
            .unwrap();
        assert!(completion.account_changed);
        assert_eq!(entitlement(&next), expected);
    }
}

#[test]
fn concurrent_in_process_credits_edits_all_land() {
    let (_dir, runtime) = runtime();
    let kinds: Vec<_> = (0..6).map(|index| format!("kind-{index}")).collect();
    let barrier = std::sync::Barrier::new(kinds.len());
    let writes: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = kinds
            .iter()
            .map(|kind| {
                let (runtime, barrier) = (&runtime, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    edit_credits_cache(runtime, |cache| {
                        // Hold the edit open while every other thread arrives.
                        std::thread::sleep(Duration::from_millis(50));
                        let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked(kind));
                        cache.entry_mut(&key.into()).observed_at_ms = 1;
                        Some(())
                    })
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });

    assert_eq!(
        writes,
        kinds
            .iter()
            .map(|_| CreditsWrite::Saved(()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        read_credits_cache(&runtime.shared_credits_path())
            .logins
            .len(),
        kinds.len()
    );
}

#[test]
fn a_credits_edit_skips_without_waiting_while_another_process_holds_the_lock() {
    let (_dir, runtime) = runtime();
    // A second open handle conflicts with the edit's own, as another process's would.
    let _held = crate::disk::lock::WorkspaceLock::acquire(&runtime.shared_credits_lock()).unwrap();
    let started = std::time::Instant::now();
    let mut edited = false;
    let write = edit_credits_cache(&runtime, |_| {
        edited = true;
        Some(())
    });

    assert_eq!(write, CreditsWrite::Skipped);
    assert!(!edited, "a skipped edit never reads the cache");
    // A blocking acquire would wait out the lock's 30 s timeout.
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!runtime.shared_credits_path().exists());
}

#[test]
fn realtime_invalidation_and_claim_writers_preserve_lapse() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "claude@default".parse().unwrap();
    let path = runtime.shared_credits_path();
    let prior = with_lapse(
        claimed_entry(nonce(203), ProviderAccountScope::KindWide),
        100,
    );
    let mut invalidated = prior.clone();
    invalidated.invalidate_oauth_read();
    assert_eq!(invalidated.oauth_read_hint, None);
    write_credits_cache(
        &path,
        &CreditsCache {
            refreshed_at_ms: 100,
            logins: BTreeMap::from([(key.clone(), prior)]),
            ..Default::default()
        },
    )
    .unwrap();
    let check = || {
        assert_eq!(
            entitlement(&read_credits_cache(&path).logins[&key]),
            serde_json::json!({"lapsed":{"since_ms":100}})
        )
    };
    merge_provider_realtime_usage(
        &runtime,
        &key,
        identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
        AccountUsageSnapshot {
            plan: Some("max".to_owned()),
            ..Default::default()
        },
    );
    check();
    invalidate_oauth_read(&runtime, &key.clone().into());
    check();
    assert_eq!(read_credits_cache(&path).logins[&key].oauth_read_hint, None);
    let claim_nonce = nonce(204);
    let claim_at = 1 + OAUTH_USAGE_TTL.as_millis() as u64;
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &key,
            AccountUsageIdentity::default(),
            claim_at,
            claim_nonce
        )
        .saved(),
        Some(claim_nonce)
    );
    check();
    assert!(renew_provider_account_usage_claim_at(
        &runtime,
        &key,
        claim_nonce,
        claim_at + 100
    ));
    check();
    assert!(cancel_provider_account_usage_claim(
        &runtime,
        &key,
        claim_nonce
    ));
    check();
}

#[test]
fn credits_projection_leaves_the_record_plan_whatever_the_reading() {
    // The plan reaches the panel from the account record alone: a usage read
    // merges its plan there when it publishes, so the credits overlay keeps
    // the panel's plan whether the reading is new, stale past 24 h, failed,
    // or from another login or scope. Only a lapse hides it.
    let now_ms = 2 * CREDITS_DISPLAY_MAX_AGE.as_millis() as u64;
    let record_plan = Some(ProviderPlan {
        tier: "pro".to_owned(),
        name: Some("Session plan".to_owned()),
    });
    for case in [
        "changed tier",
        "stale reading",
        "failed reading",
        "other scope",
        "missing reading",
        "unmetered",
    ] {
        let mut panel = panel("codex", true);
        panel.plan.clone_from(&record_plan);
        let mut entry = ProviderCreditsEntry {
            observed_at_ms: now_ms,
            ok: true,
            plan: Some("prolite".to_owned()),
            ..Default::default()
        };
        match case {
            "stale reading" => {
                entry.observed_at_ms -= CREDITS_DISPLAY_MAX_AGE.as_millis() as u64 + 1;
            }
            "failed reading" => entry.ok = false,
            "other scope" => entry.scope = ProviderAccountScope::sub_provider("openai", "oauth"),
            "unmetered" => panel.metered = false,
            _ => {}
        }
        let mut cache = CreditsCache::default();
        if case != "missing reading" {
            let key = AccountUsageKey::new(panel.login_key(), entry.scope.clone());
            *cache.entry_mut(&key) = entry;
        }
        let mut snapshot = crate::sidebar::test_support::snapshot_with_panels(
            WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
            vec![panel],
        );
        apply_credits_cache_with(
            &mut snapshot,
            &cache,
            &AccountsConfig::default(),
            &RoomLoginSet::native(),
            now_ms,
        );
        assert_eq!(snapshot.providers[0].plan, record_plan, "{case}");
    }
}

#[test]
fn credits_projection_suppresses_stale_plan_windows_and_credits_only_in_use() {
    let key: LoginKey = "claude@default".parse().unwrap();
    let cache = CreditsCache {
        refreshed_at_ms: 1,
        scoped: Default::default(),
        logins: BTreeMap::from([(
            key,
            with_lapse(
                claimed_entry(nonce(205), ProviderAccountScope::KindWide),
                100,
            ),
        )]),
    };
    let mut panel = panel("claude", true);
    panel.plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "max".to_owned(),
        name: None,
    });
    panel.windows = vec![crate::agents::RateLimitWindow {
        used_percentage: Some(7),
        ..Default::default()
    }];
    let (_dir, runtime) = runtime();
    let mut snapshot = crate::sidebar::test_support::snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![panel.clone()],
    );
    apply_credits_cache_with(
        &mut snapshot,
        &cache,
        &AccountsConfig::default(),
        &RoomLoginSet::native(),
        u64::MAX,
    );
    let projected = &snapshot.providers[0];
    assert_eq!(projected.plan, None);
    assert!(projected.windows.is_empty());
    assert_eq!(projected.extra_credits, None);
    assert_eq!(projected.reset_credits, None);
    assert_eq!(
        serde_json::to_value(projected).unwrap()["entitlement"],
        serde_json::json!({"lapsed":{"since_ms":100}})
    );
    snapshot.providers[0] = panel.clone();
    apply_credits_cache_with(
        &mut snapshot,
        &cache,
        &AccountsConfig::default(),
        &RoomLoginSet::new(None, None, BTreeMap::new()),
        u64::MAX,
    );
    assert_eq!(snapshot.providers[0].plan, panel.plan);
    assert_eq!(snapshot.providers[0].windows, panel.windows);
}

#[test]
fn unmetered_projection_ignores_cached_entitlement_and_keeps_api_spend_unless_undecided() {
    let key: LoginKey = "claude@default".parse().unwrap();
    let cache = CreditsCache {
        logins: BTreeMap::from([(
            key,
            with_lapse(
                claimed_entry(nonce(207), ProviderAccountScope::KindWide),
                100,
            ),
        )]),
        ..Default::default()
    };
    let mut panel = panel("claude", false);
    panel.entitlement = Entitlement::Lapsed { since_ms: 100 };
    panel.plan = Some(crate::store::snapshot::ProviderPlan {
        tier: "api".to_owned(),
        name: Some("API".to_owned()),
    });
    let (_dir, runtime) = runtime();
    let mut snapshot = crate::sidebar::test_support::snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![panel.clone()],
    );
    let mut accounts = AccountsConfig::default();
    accounts.usage_limit_usd.insert(
        "claude".to_owned(),
        crate::config::UsageLimitUsd::from_usd(25.0),
    );
    apply_credits_cache_with(
        &mut snapshot,
        &cache,
        &accounts,
        &RoomLoginSet::native(),
        u64::MAX,
    );
    let projected = &snapshot.providers[0];
    assert_eq!(projected.entitlement, Entitlement::Ok);
    assert!(!projected.metered);
    assert_eq!(projected.plan, panel.plan);
    assert_eq!(projected.spending, panel.spending);
    assert_eq!(
        projected.extra_credits,
        Some(ExtraCredits::known(Some(12.5), None, Some(25.0)))
    );

    let mut undecided = panel;
    undecided.undecided = true;
    snapshot.providers = vec![undecided];
    apply_credits_cache_with(
        &mut snapshot,
        &cache,
        &accounts,
        &RoomLoginSet::native(),
        u64::MAX,
    );
    let projected = &snapshot.providers[0];
    assert_eq!(
        (&projected.extra_credits, &projected.reset_credits),
        (&None, &None)
    );
}

#[test]
fn non_found_completion_preserves_identityless_turn_death_lapse() {
    let owner = identity(Some(7), Some("owner"), ProviderAccountScope::KindWide);
    for probe in [
        AccountUsageProbe::Failed(owner.clone()),
        AccountUsageProbe::NoCredentials(owner.clone()),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "claude@work".parse().unwrap();
        super::super::usage::mark_entitlement_lapsed(&runtime, &key, 100);
        let claim_nonce = nonce(208);
        assert_eq!(
            claim_provider_account_usage_at(&runtime, &key, owner.clone(), 200, claim_nonce)
                .saved(),
            Some(claim_nonce)
        );
        assert!(
            complete_provider_account_usage(&runtime, &key, claim_nonce, probe)
                .saved()
                .is_some()
        );
        let cache = read_credits_cache(&runtime.shared_credits_path());
        assert_eq!(
            cache.logins[&key].entitlement,
            Entitlement::Lapsed { since_ms: 100 }
        );
    }
}

#[test]
fn old_credits_json_defaults_entitlement_to_ok() {
    let mut value =
        serde_json::to_value(claimed_entry(nonce(206), ProviderAccountScope::KindWide)).unwrap();
    value.as_object_mut().unwrap().remove("entitlement");
    let entry: ProviderCreditsEntry = serde_json::from_value(value).unwrap();
    assert_eq!(entitlement(&entry), serde_json::json!("ok"));
}

#[test]
fn no_credentials_completion_preserves_same_account_display_and_settles_auth() {
    let claim_nonce = nonce(41);
    let scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let prior = claimed_entry(claim_nonce, scope.clone());
    let (next, completion) = prior
        .clone()
        .complete_account_usage(
            claim_nonce,
            AccountUsageProbe::NoCredentials(identity(Some(7), Some("owner"), scope)),
            500,
        )
        .expect("matching claim completes");

    assert_eq!(next.direct_query_claim, None);
    assert_eq!(next.oauth_read_at_ms, 500);
    assert!(next.auth_settled);
    assert_eq!(next.observed_at_ms, prior.observed_at_ms);
    assert_eq!(next.ok, prior.ok);
    assert_eq!(next.plan, prior.plan);
    assert_eq!(next.extra_credits, prior.extra_credits);
    assert_eq!(next.reset_credits, prior.reset_credits);
    assert_eq!(completion.snapshot, None);
    assert!(!completion.account_changed);
}

#[test]
fn no_credentials_completion_adopts_preflight_scope_and_settles_cadence() {
    let (_dir, runtime) = runtime();
    let claim_nonce = nonce(43);
    let now = 500;
    let scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let prior = ProviderCreditsEntry {
        oauth_read_at_ms: 1,
        direct_query_claim: Some(DirectQueryClaim {
            nonce: claim_nonce,
            claimed_at_ms: 100,
            hint: Some(identity(Some(7), None, scope.clone())),
            requested_scope: scope.clone(),
            credentials_stamp: Some(7),
            preflight_account_key: None,
        }),
        ..Default::default()
    };
    let (next, completion) = prior
        .complete_account_usage(
            claim_nonce,
            AccountUsageProbe::NoCredentials(identity(
                Some(7),
                None,
                ProviderAccountScope::KindWide,
            )),
            now,
        )
        .expect("matching claim completes");

    assert_eq!(next.scope, scope.clone());
    assert_eq!(next.oauth_read_at_ms, now);
    assert_eq!(
        next.oauth_read_hint,
        Some(identity(Some(7), None, scope.clone()))
    );
    assert!(next.auth_settled);
    assert!(completion.account_changed);
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([("pi@default".parse().unwrap(), next)]),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &"pi@default".parse().unwrap(),
            Some(identity(Some(7), None, scope)),
            now + 1,
            nonce(44),
        )
        .saved(),
        None,
        "the settled no-credentials attempt must not reopen on the next producer fold",
    );
}

#[test]
fn unsupported_completion_uses_claim_identity_and_preserves_same_account_display() {
    let claim_nonce = nonce(42);
    let scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let prior = claimed_entry(claim_nonce, scope.clone());
    let (next, completion) = prior
        .clone()
        .complete_account_usage(claim_nonce, AccountUsageProbe::Unsupported, 600)
        .expect("matching claim completes");

    assert_eq!(next.direct_query_claim, None);
    assert_eq!(next.oauth_read_at_ms, 600);
    assert!(!next.auth_settled);
    assert_eq!(next.observed_at_ms, prior.observed_at_ms);
    assert_eq!(next.plan, prior.plan);
    assert_eq!(next.extra_credits, prior.extra_credits);
    assert_eq!(next.reset_credits, prior.reset_credits);
    assert_eq!(completion.identity.scope, scope);
    assert_eq!(completion.identity.account_key.as_deref(), Some("owner"));
    assert_eq!(completion.identity.credentials_stamp, Some(7));
    assert_eq!(completion.snapshot, None);
    assert!(!completion.account_changed);
}

fn panel(kind: &str, metered: bool) -> SidebarProviderPanel {
    SidebarProviderPanel {
        account: Default::default(),
        kind: kind.to_owned(),
        sub_provider: None,
        account_scope: Default::default(),
        entitlement: Default::default(),
        account_key: None,
        product_name: kind.to_owned(),
        art: Vec::new(),
        art_tints: Vec::new(),
        color: 1,
        color_rgb: None,
        color_role: None,
        version: None,
        plan: None,
        metered,
        undecided: false,
        logged_in: false,
        alternates: Vec::new(),
        remote_control: Default::default(),
        active_sessions: 0,
        spending: Some(
            SpendTally {
                month: SpendWindow {
                    usd: 12.5,
                    ..Default::default()
                },
                ..Default::default()
            }
            .into(),
        ),
        day_budget: None,
        month_budget: None,
        extra_credits: None,
        reset_credits: None,
        balance: None,
        redeem_forecast: None,
        window_placeholders: Vec::new(),
        windows: Vec::new(),
    }
}

#[test]
fn credits_cache_skips_invalid_usage_keys_without_losing_valid_entries() {
    let (dir, _) = runtime();
    let path = dir.path().join("credits.json");
    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &serde_json::json!({
            "refreshed_at_ms": 123,
            "logins": {"claude@default": {"observed_at_ms": 41, "ok": true}},
            "scoped": {
                "pi@default/azure/openai/oauth": {"observed_at_ms": 42, "ok": true},
                "pi@default/anthropic/oauth": {"observed_at_ms": 43, "ok": true}
            }
        }),
    )
    .unwrap();
    let cache = read_credits_cache(&path);
    assert_eq!(cache.scoped.len(), 1, "only the invalid key is discarded");
    assert_eq!(cache.refreshed_at_ms, 123);
    assert_eq!(
        cache.logins[&"claude@default".parse().unwrap()].observed_at_ms,
        41
    );
    assert_eq!(
        cache.scoped[&"pi@default/anthropic/oauth".parse().unwrap()].observed_at_ms,
        43
    );
}

#[test]
fn legacy_cache_defaults_missing_claim() {
    let cache: CreditsCache = serde_json::from_str(
        r#"{"refreshed_at_ms":1,"logins":{"codex@default":{"observed_at_ms":1,"ok":true}}}"#,
    )
    .unwrap();
    assert_eq!(
        cache.logins
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))]
            .direct_query_claim,
        None
    );
    assert_eq!(
        cache.logins[&"codex@default".parse().unwrap()].oauth_read_hint,
        None
    );
    let claim: DirectQueryClaim = serde_json::from_value(serde_json::json!({
        "nonce": nonce(1),
        "claimed_at_ms": 1,
        "requested_scope": {"kind": "kind_wide"},
    }))
    .unwrap();
    assert_eq!(claim.hint, None);
    let (dir, _) = runtime();
    let path = dir.path().join("credits.json");
    std::fs::write(&path, r#"{"refreshed_at_ms":1,"entries":{}}"#).unwrap();
    assert!(read_credits_cache(&path).logins.is_empty());
}

#[test]
fn account_usage_hints_round_trip_with_optional_wire_members() {
    for (hint, expected) in [
        (
            identity(None, None, ProviderAccountScope::KindWide),
            serde_json::json!({"scope": {"kind": "kind_wide"}}),
        ),
        (
            identity(
                Some(7),
                Some("owner"),
                ProviderAccountScope::sub_provider("openai", "oauth"),
            ),
            serde_json::json!({
                "scope": {"kind": "sub_provider", "provider": "openai", "variant": "oauth"},
                "account_key": "owner",
                "credentials_stamp": 7,
            }),
        ),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "codex@default".parse().unwrap();
        let mut entry = claimed_entry(nonce(1), ProviderAccountScope::KindWide);
        entry.oauth_read_hint = Some(hint.clone());
        entry.direct_query_claim.as_mut().unwrap().hint = Some(hint);
        let path = runtime.shared_credits_path();
        write_credits_cache(
            &path,
            &CreditsCache {
                logins: BTreeMap::from([(key.clone(), entry.clone())]),
                ..Default::default()
            },
        )
        .unwrap();
        let wire: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(wire["logins"][key.to_string()]["oauth_read_hint"], expected);
        assert_eq!(
            wire["logins"][key.to_string()]["direct_query_claim"]["hint"],
            expected
        );
        assert_eq!(read_credits_cache(&path).logins[&key], entry);
    }
}

#[test]
fn credits_projection_selects_the_room_login_and_never_falls_back() {
    let (_dir, runtime) = runtime();
    let work_key: LoginKey = "claude@work".parse().unwrap();
    let default_key: LoginKey = "claude@default".parse().unwrap();
    let accounts = toml::from_str("[claude.work]\nhome = \"/srv/rimz-test-work\"\n").unwrap();
    let work = RoomLoginSet::new(
        Some(crate::ids::RoomLogins::from([(work_key.kind.clone(), work_key.name.clone())]).into()),
        Some(crate::agents::LoginCatalog::from_config(&accounts).unwrap()),
        BTreeMap::new(),
    );
    let cache = CreditsCache {
        logins: [(default_key, 7.0), (work_key, 19.0)]
            .into_iter()
            .map(|(key, used)| {
                (
                    key,
                    ProviderCreditsEntry {
                        observed_at_ms: unix_now_ms(),
                        ok: true,
                        extra_credits: Some(ExtraCredits::known(Some(used), None, None)),
                        ..Default::default()
                    },
                )
            })
            .collect(),
        ..Default::default()
    };
    write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();
    let mut snapshot = crate::sidebar::test_support::snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![panel("claude", true)],
    );
    snapshot.providers[0].account = "work".parse().unwrap();
    snapshot.providers.push(panel("claude", true));
    let work = work.with_agents(&[crate::sidebar::test_support::root_agent(
        "claude", "native", None,
    )]);
    apply_credits_cache(&mut snapshot, &runtime, &accounts, &work);
    assert_eq!(
        snapshot.providers[0].extra_credits,
        Some(ExtraCredits::known(Some(19.0), None, None))
    );
    assert_eq!(
        snapshot.providers[1].extra_credits,
        Some(ExtraCredits::known(Some(7.0), None, None))
    );
    let unresolved = RoomLoginSet::new(None, None, BTreeMap::new());
    apply_credits_cache(&mut snapshot, &runtime, &accounts, &unresolved);
    assert_eq!(snapshot.providers[0].extra_credits, None);
}

#[test]
fn fold_applies_cached_credits_and_api_spend_ceiling() {
    let mut snapshot = SidebarSnapshot::build(
        WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        Vec::new(),
        jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    );
    snapshot.providers = vec![panel("claude", true), panel("codex", false)];
    let cache = CreditsCache {
        logins: BTreeMap::from([(
            crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            ProviderCreditsEntry {
                observed_at_ms: 100,
                ok: true,
                extra_credits: Some(ExtraCredits::known(Some(7.0), None, None)),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let mut accounts = AccountsConfig::default();
    accounts.usage_limit_usd.insert(
        "claude".to_owned(),
        crate::config::UsageLimitUsd::from_usd(50.0),
    );
    accounts.usage_limit_usd.insert(
        "codex".to_owned(),
        crate::config::UsageLimitUsd::from_usd(25.0),
    );

    apply_credits_cache_with(
        &mut snapshot,
        &cache,
        &accounts,
        &RoomLoginSet::native(),
        100,
    );
    assert_eq!(
        snapshot.providers[0].extra_credits,
        Some(ExtraCredits::known(Some(7.0), None, Some(50.0)))
    );
    assert_eq!(
        snapshot.providers[1].extra_credits,
        Some(ExtraCredits::known(Some(12.5), None, Some(25.0)))
    );
}

#[test]
fn fold_keeps_unlimited_codex_credits_under_display_ceiling() {
    let mut snapshot = SidebarSnapshot::build(
        WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        Vec::new(),
        jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    );
    snapshot.providers = vec![panel("codex", true)];
    let cache = CreditsCache {
        logins: BTreeMap::from([(
            snapshot.providers[0].login_key(),
            ProviderCreditsEntry {
                observed_at_ms: 100,
                ok: true,
                extra_credits: Some(ExtraCredits::Unlimited),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let mut accounts = AccountsConfig::default();
    accounts.usage_limit_usd.insert(
        "codex".to_owned(),
        crate::config::UsageLimitUsd::from_usd(25.0),
    );

    apply_credits_cache_with(
        &mut snapshot,
        &cache,
        &accounts,
        &RoomLoginSet::native(),
        100,
    );
    assert_eq!(
        snapshot.providers[0].extra_credits,
        Some(ExtraCredits::Unlimited)
    );
}

#[test]
fn account_usage_fresh_attempt_blocks_claim_but_hint_changes_are_due() {
    let (_dir, runtime) = runtime();
    let now = 1_000_000;
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                ProviderCreditsEntry {
                    scope: ProviderAccountScope::KindWide,
                    oauth_read_at_ms: now,
                    oauth_read_hint: Some(identity(
                        Some(7),
                        Some("owner"),
                        ProviderAccountScope::KindWide,
                    )),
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
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
            now + 1,
            nonce(1),
        )
        .saved(),
        None
    );
    let floor = OAUTH_USAGE_TTL.as_millis() as u64;
    for (index, (stamp, key, scope, immediate)) in [
        (
            Some(8),
            Some("owner"),
            ProviderAccountScope::KindWide,
            false,
        ),
        (Some(7), Some("other"), ProviderAccountScope::KindWide, true),
        (None, None, ProviderAccountScope::KindWide, false),
        (
            Some(7),
            Some("owner"),
            ProviderAccountScope::sub_provider("openai", "oauth"),
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                        "codex",
                    )),
                    ProviderCreditsEntry {
                        scope: ProviderAccountScope::KindWide,
                        oauth_read_at_ms: now,
                        oauth_read_hint: Some(identity(
                            Some(7),
                            Some("owner"),
                            ProviderAccountScope::KindWide,
                        )),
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
        let claim_id = nonce(index as u128 + 2);
        let hint = identity(stamp, key, scope);
        let at_2 = claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            hint.clone(),
            now + 2,
            claim_id,
        )
        .saved();
        assert_eq!(at_2.is_some(), immediate, "case {index} inside floor");
        if let Some(claim_id) = at_2 {
            cancel_provider_account_usage_claim(
                &runtime,
                &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                claim_id,
            );
        } else {
            let at_floor = claim_provider_account_usage_at(
                &runtime,
                &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                hint,
                now + floor,
                claim_id,
            )
            .saved();
            assert!(at_floor.is_some(), "case {index} at floor");
            cancel_provider_account_usage_claim(
                &runtime,
                &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                claim_id,
            );
        }
    }

    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: now,
                    oauth_read_hint: Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
                    credentials_stamp: Some(7),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
            now + 2,
            nonce(9),
        )
        .saved(),
        None,
        "an unknown prior owner cannot prove an owner switch inside the 10m floor"
    );
    assert!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
            now + floor,
            nonce(9),
        )
        .saved()
        .is_some()
    );
}

#[test]
fn account_usage_cache_derived_claim_suppresses_fresh_reads_and_reopens_on_published_changes() {
    let now = 1_000_000;
    let floor = OAUTH_USAGE_TTL.as_millis() as u64;
    let prior_scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let prior_hint = Some(identity(Some(7), None, prior_scope.clone()));
    let unstamped = Some(identity(None, None, prior_scope.clone()));
    let lagging = Some(identity(Some(6), None, ProviderAccountScope::KindWide));
    for (recorded_hint, hint, expected_at_1, expected_at_floor) in [
        (None, None, false, false),
        (unstamped.clone(), unstamped, false, false),
        (prior_hint.clone(), prior_hint.clone(), false, false),
        (
            prior_hint.clone(),
            Some(identity(Some(8), None, prior_scope.clone())),
            false,
            true,
        ),
        (
            prior_hint.clone(),
            Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
            true,
            true,
        ),
        (lagging.clone(), lagging, false, false),
        (None, prior_hint.clone(), false, false),
        (prior_hint, None, false, true),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &cache_with_reading(
                "codex@default".parse().unwrap(),
                ProviderCreditsEntry {
                    scope: prior_scope.clone(),
                    oauth_read_at_ms: now,
                    oauth_read_hint: recorded_hint,
                    credentials_stamp: Some(7),
                    account_key: Some("owner".to_owned()),
                    ok: true,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
        let at_1 = claim_provider_account_usage_with_hint_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            hint.clone(),
            now + 1,
            nonce(11),
        )
        .saved();
        assert_eq!(at_1.is_some(), expected_at_1, "inside floor, hint={hint:?}");
        if let Some(claim) = at_1 {
            assert!(cancel_provider_account_usage_claim(
                &runtime,
                &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                claim,
            ));
        }
        assert_eq!(
            claim_provider_account_usage_with_hint_at(
                &runtime,
                &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                hint.clone(),
                now + floor,
                nonce(12),
            )
            .saved()
            .is_some(),
            expected_at_floor,
            "at floor, hint={hint:?}"
        );
    }
}

#[test]
fn settled_attempt_waits_for_long_ttl_unless_credentials_change() {
    let (_dir, runtime) = runtime();
    let now = 1_000_000;
    let floor = OAUTH_USAGE_TTL.as_millis() as u64;
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: now,
                    oauth_read_hint: Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
                    auth_settled: true,
                    credentials_stamp: Some(7),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            identity(Some(7), None, ProviderAccountScope::KindWide),
            now + floor + 1,
            nonce(1),
        )
        .saved(),
        None
    );
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            identity(Some(8), None, ProviderAccountScope::KindWide),
            now + 1,
            nonce(2),
        )
        .saved(),
        None,
        "a credential-stamp move without a proven owner switch waits out the 10m floor"
    );
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            identity(Some(8), None, ProviderAccountScope::KindWide),
            now + floor,
            nonce(2),
        )
        .saved(),
        Some(nonce(2))
    );
}

#[test]
fn account_usage_cache_derived_settled_attempt_waits_for_long_ttl() {
    let (_dir, runtime) = runtime();
    let now = 1_000_000;
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: now,
                    oauth_read_hint: Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
                    auth_settled: true,
                    credentials_stamp: Some(7),
                    account_key: Some("owner".to_owned()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            Some(identity(Some(7), None, ProviderAccountScope::KindWide,)),
            now + OAUTH_USAGE_TTL.as_millis() as u64 + 1,
            nonce(1),
        )
        .saved(),
        None
    );
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            Some(identity(Some(7), None, ProviderAccountScope::KindWide,)),
            now + OAUTH_USAGE_SETTLED_TTL.as_millis() as u64 + 1,
            nonce(2),
        )
        .saved(),
        Some(nonce(2))
    );
}

#[test]
fn completion_detects_symmetric_owner_and_scope_changes() {
    let sub = ProviderAccountScope::sub_provider("openai", "oauth");
    for (prior_key, current_key, prior_scope, current_scope, expected) in [
        (
            None,
            Some("owner"),
            ProviderAccountScope::KindWide,
            ProviderAccountScope::KindWide,
            true,
        ),
        (
            Some("owner"),
            None,
            ProviderAccountScope::KindWide,
            ProviderAccountScope::KindWide,
            true,
        ),
        (
            Some("old"),
            Some("new"),
            ProviderAccountScope::KindWide,
            ProviderAccountScope::KindWide,
            true,
        ),
        (
            Some("owner"),
            Some("owner"),
            ProviderAccountScope::KindWide,
            sub.clone(),
            true,
        ),
        (Some("owner"), Some("owner"), sub.clone(), sub, false),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                        "codex",
                    )),
                    ProviderCreditsEntry {
                        scope: prior_scope,
                        account_key: prior_key.map(ToOwned::to_owned),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let current = identity(None, current_key, current_scope);
        let claim = claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            current.clone(),
            100,
            nonce(1),
        )
        .saved()
        .unwrap();
        let completion = complete_provider_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            claim,
            AccountUsageProbe::Found {
                identity: current,
                snapshot: AccountUsageSnapshot::default(),
            },
        )
        .saved()
        .unwrap();
        assert_eq!(completion.account_changed, expected);
    }
}

#[test]
fn competing_claim_waits_and_expired_claim_is_replaced() {
    let (_dir, runtime) = runtime();
    let first = nonce(1);
    let second = nonce(2);
    let hint = identity(None, None, ProviderAccountScope::KindWide);
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            hint.clone(),
            100,
            first
        )
        .saved(),
        Some(first)
    );
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            hint.clone(),
            101,
            second
        )
        .saved(),
        None
    );
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            hint.clone(),
            100 + ACCOUNT_USAGE_CLAIM_TTL.as_millis() as u64,
            second,
        )
        .saved(),
        None,
        "the lease remains live at its exact boundary"
    );
    let expired = 100 + ACCOUNT_USAGE_CLAIM_TTL.as_millis() as u64 + 1;
    assert_eq!(
        claim_provider_account_usage_at(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            hint,
            expired,
            second
        )
        .saved(),
        Some(second)
    );
    assert!(!account_usage_claim_matches(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        first
    ));
    assert!(account_usage_claim_matches(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        second
    ));
}

#[test]
fn renewal_requires_the_matching_live_nonce() {
    let (_dir, runtime) = runtime();
    let first = nonce(1);
    claim_provider_account_usage_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        Default::default(),
        100,
        first,
    )
    .saved()
    .unwrap();

    assert!(renew_provider_account_usage_claim_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        first,
        200
    ));
    assert_eq!(
        read_credits_cache(&runtime.shared_credits_path()).logins
            [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))]
            .direct_query_claim
            .as_ref()
            .map(|claim| claim.claimed_at_ms),
        Some(200)
    );
    assert!(!renew_provider_account_usage_claim_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        nonce(2),
        300
    ));

    let second = nonce(2);
    claim_provider_account_usage_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        Default::default(),
        200 + ACCOUNT_USAGE_CLAIM_TTL.as_millis() as u64 + 1,
        second,
    )
    .saved()
    .unwrap();
    assert!(!renew_provider_account_usage_claim_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        first,
        400
    ));
    let claim = read_credits_cache(&runtime.shared_credits_path()).logins
        [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))]
        .direct_query_claim
        .clone()
        .unwrap();
    assert_eq!(claim.nonce, second);
    assert_ne!(claim.claimed_at_ms, 400);
}

#[test]
fn cancel_and_late_completion_require_matching_nonce() {
    let (_dir, runtime) = runtime();
    let first = claim_provider_account_usage_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        Default::default(),
        100,
        nonce(1),
    )
    .saved()
    .unwrap();
    assert!(cancel_provider_account_usage_claim(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        first
    ));
    assert!(!cancel_provider_account_usage_claim(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        first
    ));

    let second = claim_provider_account_usage_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        Default::default(),
        101,
        nonce(2),
    )
    .saved()
    .unwrap();
    assert!(
        complete_provider_account_usage(
            &runtime,
            &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
            first,
            AccountUsageProbe::Failed(Default::default()),
        )
        .saved()
        .is_none()
    );
    assert!(account_usage_claim_matches(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        second
    ));
}

fn codex_default() -> LoginKey {
    LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))
}

#[test]
fn a_claim_whose_write_fails_is_not_granted() {
    let (_dir, runtime) = runtime();
    std::fs::create_dir(runtime.shared_credits_path()).unwrap();
    let claim = claim_provider_account_usage_at(
        &runtime,
        &codex_default(),
        Default::default(),
        100,
        nonce(1),
    );
    assert_eq!(
        claim,
        CreditsWrite::Failed,
        "an unsaved claim authorizes nothing, and is not read as not due"
    );
}

#[test]
fn a_renewal_whose_write_fails_keeps_the_old_lease() {
    let (_dir, runtime) = runtime();
    let key = codex_default();
    let claim = claim_provider_account_usage_at(&runtime, &key, Default::default(), 100, nonce(1))
        .saved()
        .unwrap();
    fail_credits_writes(true);
    let renewed = renew_provider_account_usage_claim_at(&runtime, &key, claim, 200);
    fail_credits_writes(false);
    assert!(!renewed, "an unsaved renewal extends nothing");
    let persisted = read_credits_cache(&runtime.shared_credits_path()).logins[&key]
        .direct_query_claim
        .clone()
        .unwrap();
    assert_eq!((persisted.nonce, persisted.claimed_at_ms), (claim, 100));
}

#[test]
fn a_completion_whose_write_fails_keeps_the_claim_and_prior_reading() {
    let (_dir, runtime) = runtime();
    let key = codex_default();
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                key.clone(),
                claimed_entry(nonce(1), ProviderAccountScope::KindWide),
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    fail_credits_writes(true);
    let completion = complete_provider_account_usage(
        &runtime,
        &key,
        nonce(1),
        AccountUsageProbe::Found {
            identity: identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
            snapshot: AccountUsageSnapshot {
                plan: Some("max".to_owned()),
                ..Default::default()
            },
        },
    )
    .saved();
    fail_credits_writes(false);
    assert!(
        completion.is_none(),
        "an unsaved completion publishes nothing"
    );
    let entry = read_credits_cache(&runtime.shared_credits_path()).logins[&key].clone();
    assert_eq!(
        (
            entry.direct_query_claim.map(|claim| claim.nonce),
            entry.oauth_read_at_ms,
            entry.plan.as_deref()
        ),
        (Some(nonce(1)), 1, Some("pro"))
    );
}

#[test]
fn failed_read_preserves_display_data_and_advances_attempt() {
    let (_dir, runtime) = runtime();
    let prior = ProviderCreditsEntry {
        scope: ProviderAccountScope::sub_provider("openai", "oauth"),
        observed_at_ms: 10,
        oauth_read_at_ms: 1,
        credentials_stamp: Some(7),
        account_key: Some("owner".to_owned()),
        plan: Some("pro".to_owned()),
        ok: true,
        extra_credits: Some(ExtraCredits::known(None, Some(12.0), None)),
        ..Default::default()
    };
    let key: LoginKey = "codex@default".parse().unwrap();
    let usage_key = AccountUsageKey::new(key.clone(), prior.scope.clone());
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(key.clone(), prior.clone())]),
            ..Default::default()
        },
    )
    .unwrap();
    invalidate_oauth_read(&runtime, &usage_key);
    let claim = claim_provider_account_usage_at(
        &runtime,
        &key,
        identity(None, Some("owner"), prior.scope.clone()),
        1 + OAUTH_USAGE_TTL.as_millis() as u64,
        nonce(1),
    )
    .saved()
    .unwrap();
    complete_provider_account_usage(
        &runtime,
        &key,
        claim,
        AccountUsageProbe::Failed(Default::default()),
    )
    .saved()
    .unwrap();
    let entry = read_credits_cache(&runtime.shared_credits_path())
        .get(&usage_key)
        .unwrap()
        .clone();
    assert!(entry.ok);
    assert_eq!(entry.plan, prior.plan);
    assert_eq!(entry.extra_credits, prior.extra_credits);
    assert_eq!(entry.scope, prior.scope);
    assert_eq!(entry.credentials_stamp, prior.credentials_stamp);
    assert_eq!(entry.account_key, prior.account_key);
    assert!(entry.oauth_read_at_ms > 1);
    assert_eq!(entry.oauth_floor_at_ms, entry.oauth_read_at_ms);
    assert_eq!(entry.consecutive_failures, 1);
    assert_eq!(entry.direct_query_claim, None);
}

#[test]
fn failed_read_uses_claimed_owner_when_probe_cannot_repeat_identity() {
    let (_dir, runtime) = runtime();
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("plugin")),
                ProviderCreditsEntry {
                    account_key: Some("old".to_owned()),
                    plan: Some("pro".to_owned()),
                    ok: true,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let claim = claim_provider_account_usage_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("plugin")),
        identity(None, Some("new"), ProviderAccountScope::KindWide),
        100,
        nonce(1),
    )
    .saved()
    .unwrap();
    let completion = complete_provider_account_usage(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("plugin")),
        claim,
        AccountUsageProbe::Failed(Default::default()),
    )
    .saved()
    .unwrap();
    assert!(completion.account_changed);
    let entry = &read_credits_cache(&runtime.shared_credits_path()).logins
        [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("plugin"))];
    assert_eq!(entry.account_key.as_deref(), Some("new"));
    assert_eq!(entry.plan, None);
}

#[test]
fn successful_partial_read_preserves_prior_optional_credits() {
    let (_dir, runtime) = runtime();
    let current = identity(None, Some("owner"), ProviderAccountScope::KindWide);
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                ProviderCreditsEntry {
                    account_key: Some("owner".to_owned()),
                    plan: Some("pro".to_owned()),
                    extra_credits: Some(ExtraCredits::known(None, Some(5.0), None)),
                    reset_credits: Some(ResetCredits {
                        count: 3,
                        soonest_expiry: None,
                        expiries: Vec::new(),
                        effect: crate::agents::RedeemEffect::RestartsWindow,
                        grants: Vec::new(),
                    }),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let claim = claim_provider_account_usage_at(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        current.clone(),
        100,
        nonce(1),
    )
    .saved()
    .unwrap();
    complete_provider_account_usage(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        claim,
        AccountUsageProbe::Found {
            identity: current,
            snapshot: AccountUsageSnapshot::default(),
        },
    )
    .saved()
    .unwrap();
    let entry = &read_credits_cache(&runtime.shared_credits_path()).logins
        [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))];
    assert_eq!(entry.plan.as_deref(), Some("pro"));
    assert_eq!(
        entry.extra_credits,
        Some(ExtraCredits::known(None, Some(5.0), None))
    );
    assert_eq!(
        entry.reset_credits.as_ref().map(|credits| credits.count),
        Some(3)
    );
}

#[test]
fn realtime_write_preserves_attempt_and_claim() {
    let (_dir, runtime) = runtime();
    let hint = Some(identity(Some(6), None, ProviderAccountScope::KindWide));
    let claim = DirectQueryClaim {
        nonce: nonce(1),
        claimed_at_ms: 100,
        hint: Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
        requested_scope: ProviderAccountScope::KindWide,
        credentials_stamp: Some(7),
        preflight_account_key: Some("owner".to_owned()),
    };
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
                ProviderCreditsEntry {
                    oauth_read_at_ms: 55,
                    oauth_floor_at_ms: 55,
                    oauth_read_hint: hint.clone(),
                    auth_settled: true,
                    consecutive_failures: 2,
                    credentials_stamp: Some(7),
                    account_key: Some("owner".to_owned()),
                    extra_credits: Some(ExtraCredits::known(None, Some(9.0), None)),
                    reset_credits: Some(ResetCredits {
                        count: 2,
                        soonest_expiry: None,
                        expiries: Vec::new(),
                        effect: crate::agents::RedeemEffect::RestartsWindow,
                        grants: Vec::new(),
                    }),
                    direct_query_claim: Some(claim.clone()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    merge_provider_realtime_usage(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
        AccountUsageSnapshot {
            plan: Some(" pro ".to_owned()),
            ..Default::default()
        },
    );
    let entry = &read_credits_cache(&runtime.shared_credits_path()).logins
        [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))];
    assert_eq!(entry.oauth_read_at_ms, 55);
    assert_eq!(entry.oauth_floor_at_ms, 55);
    assert_eq!(entry.oauth_read_hint, hint);
    assert!(entry.auth_settled);
    assert_eq!(entry.consecutive_failures, 2);
    assert_eq!(entry.direct_query_claim.as_ref(), Some(&claim));
    assert_eq!(entry.account_key.as_deref(), Some("owner"));
    assert_eq!(entry.credentials_stamp, Some(7));
    assert_eq!(entry.plan.as_deref(), Some("pro"));
    assert_eq!(
        entry.extra_credits,
        Some(ExtraCredits::known(None, Some(9.0), None))
    );
    assert_eq!(
        entry.reset_credits.as_ref().map(|credits| credits.count),
        Some(2)
    );

    merge_provider_realtime_usage(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex")),
        identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
        AccountUsageSnapshot {
            reset_credits: Some(ResetCredits {
                count: 0,
                soonest_expiry: None,
                expiries: Vec::new(),
                effect: crate::agents::RedeemEffect::RestartsWindow,
                grants: Vec::new(),
            }),
            ..Default::default()
        },
    );
    let entry = &read_credits_cache(&runtime.shared_credits_path()).logins
        [&crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("codex"))];
    assert_eq!(entry.oauth_read_at_ms, 55);
    assert_eq!(entry.oauth_read_hint, hint);
    assert_eq!(entry.direct_query_claim.as_ref(), Some(&claim));
    assert_eq!(
        entry.extra_credits,
        Some(ExtraCredits::known(None, Some(9.0), None))
    );
    assert_eq!(
        entry.reset_credits.as_ref().map(|credits| credits.count),
        Some(0)
    );
}

fn merged_over(
    prior: Option<ProviderCreditsEntry>,
    incoming: AccountUsageIdentity,
    snapshot: AccountUsageSnapshot,
) -> ProviderCreditsEntry {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "codex@rimio".parse().unwrap();
    if let Some(prior) = prior {
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                refreshed_at_ms: 1,
                logins: BTreeMap::from([(key.clone(), prior)]),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let usage_key = AccountUsageKey::new(key.clone(), incoming.scope.clone());
    merge_provider_realtime_usage(&runtime, &key, incoming, snapshot);
    read_credits_cache(&runtime.shared_credits_path())
        .get(&usage_key)
        .unwrap()
        .clone()
}

fn prior_with_state(
    account_key: Option<&str>,
    scope: ProviderAccountScope,
) -> ProviderCreditsEntry {
    let mut prior = with_lapse(claimed_entry(nonce(301), scope), 100);
    prior.account_key = account_key.map(ToOwned::to_owned);
    prior.oauth_read_at_ms = 55;
    prior.oauth_floor_at_ms = 55;
    prior.auth_settled = true;
    prior.consecutive_failures = 2;
    prior
}

fn plan_reading(plan: &str) -> AccountUsageSnapshot {
    AccountUsageSnapshot {
        plan: Some(plan.to_owned()),
        ..Default::default()
    }
}

#[test]
fn realtime_merge_same_scope_and_account_carries_oauth_state_and_fills_display() {
    let prior = prior_with_state(Some("owner"), ProviderAccountScope::KindWide);
    let hint = prior.oauth_read_hint.clone();
    let merged = merged_over(
        Some(prior),
        identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
        AccountUsageSnapshot::default(),
    );
    assert_eq!(merged.oauth_read_at_ms, 55);
    assert_eq!(merged.oauth_floor_at_ms, 55);
    assert_eq!(merged.oauth_read_hint, hint);
    assert!(merged.auth_settled);
    assert_eq!(merged.consecutive_failures, 2);
    assert_eq!(
        entitlement(&merged),
        serde_json::json!({"lapsed":{"since_ms":100}})
    );
    assert!(merged.direct_query_claim.is_some());
    assert_eq!(merged.plan.as_deref(), Some("pro"));
    assert_eq!(merged.reset_credits.as_ref().map(|c| c.count), Some(3));
    assert_eq!(merged.credentials_stamp, Some(7));
}

#[test]
fn realtime_merge_same_account_with_new_credentials_resets_only_the_oauth_read() {
    let prior = prior_with_state(Some("owner"), ProviderAccountScope::KindWide);
    let merged = merged_over(
        Some(prior),
        identity(Some(9), Some("owner"), ProviderAccountScope::KindWide),
        AccountUsageSnapshot::default(),
    );
    assert_eq!(merged.credentials_stamp, Some(9));
    assert_eq!(merged.oauth_read_at_ms, 0);
    assert_eq!(merged.oauth_floor_at_ms, 55);
    assert_eq!(merged.oauth_read_hint, None);
    assert!(!merged.auth_settled);
    assert_eq!(merged.consecutive_failures, 2);
    assert_eq!(
        entitlement(&merged),
        serde_json::json!({"lapsed":{"since_ms":100}})
    );
    assert_eq!(merged.plan.as_deref(), Some("pro"));
    assert!(merged.direct_query_claim.is_some());
}

#[test]
fn realtime_write_after_a_credentials_rewrite_leaves_the_direct_read_due() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "codex@default".parse().unwrap();
    let mut settled = prior_with_state(Some("owner"), ProviderAccountScope::KindWide);
    settled.direct_query_claim = None;
    settled.oauth_read_at_ms = 1_000;
    settled.oauth_floor_at_ms = 1_000;
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            refreshed_at_ms: 1,
            logins: BTreeMap::from([(key.clone(), settled)]),
            ..Default::default()
        },
    )
    .unwrap();
    let rewritten = identity(Some(9), Some("owner"), ProviderAccountScope::KindWide);
    merge_provider_realtime_usage(&runtime, &key, rewritten.clone(), plan_reading("pro"));
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(rewritten.clone()),
            2_000,
            nonce(9),
        )
        .saved(),
        None,
        "a same-owner credential rewrite still waits out the 10m floor"
    );
    assert!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(rewritten),
            1_000 + OAUTH_USAGE_TTL.as_millis() as u64,
            nonce(9),
        )
        .saved()
        .is_some()
    );
}

#[test]
fn realtime_merge_same_scope_both_unbound_counts_as_the_same_account() {
    let mut prior = prior_with_state(None, ProviderAccountScope::KindWide);
    prior.credentials_stamp = None;
    let merged = merged_over(
        Some(prior),
        identity(None, None, ProviderAccountScope::KindWide),
        AccountUsageSnapshot::default(),
    );
    assert_eq!(merged.oauth_read_at_ms, 55);
    assert_eq!(merged.oauth_floor_at_ms, 55);
    assert!(merged.auth_settled);
    assert_eq!(merged.consecutive_failures, 2);
    assert_eq!(merged.plan.as_deref(), Some("pro"));
    assert_eq!(merged.account_key, None);
}

#[test]
fn realtime_merge_other_account_resets_oauth_state_and_display_but_keeps_the_claim() {
    let prior = prior_with_state(Some("owner"), ProviderAccountScope::KindWide);
    let merged = merged_over(
        Some(prior),
        identity(Some(8), Some("other"), ProviderAccountScope::KindWide),
        plan_reading("plus"),
    );
    assert_eq!(merged.account_key.as_deref(), Some("other"));
    assert_eq!(merged.credentials_stamp, Some(8));
    assert_eq!(merged.oauth_read_at_ms, 0);
    assert_eq!(merged.oauth_floor_at_ms, 0);
    assert!(!merged.auth_settled);
    assert_eq!(merged.consecutive_failures, 0);
    assert_eq!(entitlement(&merged), serde_json::json!("ok"));
    assert_eq!(merged.plan.as_deref(), Some("plus"));
    assert_eq!(merged.extra_credits, None);
    assert_eq!(merged.reset_credits, None);
    assert!(merged.direct_query_claim.is_some());
}

#[test]
fn realtime_merge_other_scope_resets_everything_including_the_claim() {
    let prior = prior_with_state(Some("owner"), ProviderAccountScope::KindWide);
    let scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let merged = merged_over(
        Some(prior),
        identity(Some(7), Some("owner"), scope.clone()),
        plan_reading("plus"),
    );
    assert_eq!(merged.scope, scope);
    assert_eq!(merged.oauth_read_at_ms, 0);
    assert_eq!(merged.oauth_floor_at_ms, 0);
    assert!(!merged.auth_settled);
    assert_eq!(merged.consecutive_failures, 0);
    assert_eq!(entitlement(&merged), serde_json::json!("ok"));
    assert_eq!(merged.direct_query_claim, None);
    assert_eq!(merged.extra_credits, None);
}

#[test]
fn realtime_merge_without_a_prior_writes_the_reading_under_its_identity() {
    let merged = merged_over(
        None,
        identity(Some(7), Some("owner"), ProviderAccountScope::KindWide),
        plan_reading("pro"),
    );
    assert_eq!(merged.account_key.as_deref(), Some("owner"));
    assert_eq!(merged.credentials_stamp, Some(7));
    assert_eq!(merged.plan.as_deref(), Some("pro"));
    assert!(merged.ok);
    assert_eq!(merged.oauth_read_at_ms, 0);
    assert_eq!(merged.direct_query_claim, None);
}

#[test]
fn realtime_merge_unbound_reading_over_a_bound_team_prior_inherits_nothing() {
    let mut prior = prior_with_state(Some("owner"), ProviderAccountScope::KindWide);
    prior.plan = Some("team".to_owned());
    let merged = merged_over(
        Some(prior),
        identity(None, None, ProviderAccountScope::KindWide),
        AccountUsageSnapshot::default(),
    );
    assert_eq!(merged.account_key, None);
    assert_eq!(merged.plan, None);
    assert_eq!(merged.oauth_read_at_ms, 0);
    assert!(!merged.auth_settled);
}

fn spare_room() -> (LoginKey, RoomLoginSet) {
    let accounts = toml::from_str("[codex.spare]\nhome = \"/srv/rimz-test-spare\"\n").unwrap();
    let room = RoomLoginSet::new(
        Some(Default::default()),
        Some(crate::agents::LoginCatalog::from_config(&accounts).unwrap()),
        BTreeMap::new(),
    );
    ("codex@spare".parse().unwrap(), room)
}

#[test]
fn idle_reset_credits_hold_the_display_staleness_line_and_skip_in_use_logins() {
    let (spare, room) = spare_room();
    let default_key: LoginKey = "codex@default".parse().unwrap();
    let now_ms = 10 * CREDITS_DISPLAY_MAX_AGE.as_millis() as u64;
    let credits = ResetCredits {
        count: 1,
        soonest_expiry: None,
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let entry = |ok, observed_at_ms| ProviderCreditsEntry {
        observed_at_ms,
        ok,
        reset_credits: Some(credits.clone()),
        ..Default::default()
    };
    let idle = |spare_entry: ProviderCreditsEntry, room: &RoomLoginSet| {
        let cache = CreditsCache {
            logins: BTreeMap::from([
                (default_key.clone(), entry(true, now_ms)),
                (spare.clone(), spare_entry),
            ]),
            ..Default::default()
        };
        idle_reset_credits_with(&cache, room, now_ms)
    };

    assert_eq!(
        idle(entry(true, now_ms), &room),
        BTreeMap::from([(spare.clone(), credits.clone())]),
        "the in-use default login never appears in the idle input"
    );
    assert!(idle(entry(false, now_ms), &room).is_empty());
    let stale = now_ms - CREDITS_DISPLAY_MAX_AGE.as_millis() as u64 - 1;
    assert!(idle(entry(true, stale), &room).is_empty());
    let unloaded = RoomLoginSet::new(Some(Default::default()), None, BTreeMap::new());
    assert!(idle(entry(true, now_ms), &unloaded).is_empty());
}

#[test]
fn idle_claim_waits_its_floor_after_every_outcome_and_yields_to_a_live_claim() {
    let read_at = 1_000_000;
    let floor = IDLE_OAUTH_USAGE_TTL.as_millis() as u64;
    let key: LoginKey = "codex@spare".parse().unwrap();
    let attempted = ProviderCreditsEntry {
        oauth_read_at_ms: read_at,
        credentials_stamp: Some(7),
        ..Default::default()
    };
    let changed_credentials = Some(identity(Some(8), None, ProviderAccountScope::KindWide));
    for (outcome, entry, hint) in [
        (
            "success",
            ProviderCreditsEntry {
                ok: true,
                ..attempted.clone()
            },
            None,
        ),
        ("transient failure", attempted.clone(), None),
        (
            "settled auth",
            ProviderCreditsEntry {
                auth_settled: true,
                ..attempted.clone()
            },
            None,
        ),
        (
            "changed credentials",
            attempted.clone(),
            changed_credentials,
        ),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(key.clone(), entry)]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            claim_idle_account_usage_at(
                &runtime,
                &key,
                hint.clone(),
                read_at + floor - 1,
                nonce(1)
            )
            .saved(),
            None,
            "inside the floor after {outcome}"
        );
        assert_eq!(
            claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                hint.clone(),
                read_at + floor - 1,
                nonce(2)
            )
            .saved(),
            Some(nonce(2)),
            "an in-use claim keeps its own cadence after {outcome}"
        );
        assert_eq!(
            claim_idle_account_usage_at(&runtime, &key, hint.clone(), read_at + floor, nonce(3))
                .saved(),
            None,
            "another room's live claim blocks the idle lane after {outcome}"
        );
        assert!(cancel_provider_account_usage_claim(
            &runtime,
            &key,
            nonce(2)
        ));
        assert_eq!(
            claim_idle_account_usage_at(&runtime, &key, hint, read_at + floor, nonce(4)).saved(),
            Some(nonce(4)),
            "due at the floor after {outcome}"
        );
    }

    let (_dir, runtime) = runtime();
    assert_eq!(
        claim_idle_account_usage_at(&runtime, &key, None, read_at, nonce(5)).saved(),
        Some(nonce(5)),
        "an account never attempted is due at once"
    );
}

#[test]
fn published_reset_grants_reach_the_cache_and_panel_and_outlive_a_reading_without_credits() {
    let (_dir, runtime) = runtime();
    let key = crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"));
    let expiry = jiff::Timestamp::now() + std::time::Duration::from_secs(86_400);
    let granted = ResetCredits {
        count: 2,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry, expiry],
        effect: crate::agents::RedeemEffect::KeepsSchedule,
        grants: vec![crate::agents::ResetGrant {
            count: 2,
            expiry: Some(expiry),
            label: Some("Free limit reset".to_owned()),
            clears: vec!["five_hour".to_owned()],
            ..Default::default()
        }],
    };
    for snapshot in [
        AccountUsageSnapshot {
            reset_credits: Some(granted.clone()),
            ..Default::default()
        },
        AccountUsageSnapshot {
            plan: Some("pro".to_owned()),
            ..Default::default()
        },
    ] {
        merge_provider_realtime_usage(
            &runtime,
            &key,
            identity(None, Some("owner"), ProviderAccountScope::KindWide),
            snapshot,
        );
        let cache = read_credits_cache(&runtime.shared_credits_path());
        assert_eq!(cache.logins[&key].reset_credits.as_ref(), Some(&granted));
        let mut sidebar = crate::sidebar::test_support::snapshot_with_panels(
            runtime.workspace_id.clone(),
            vec![panel("claude", true)],
        );
        apply_credits_cache_with(
            &mut sidebar,
            &cache,
            &AccountsConfig::default(),
            &RoomLoginSet::native(),
            unix_now_ms(),
        );
        assert_eq!(sidebar.providers[0].reset_credits.as_ref(), Some(&granted));
    }
}

#[test]
fn balance_completes_carries_forward_drops_on_owner_switch_and_projects_on_unmetered_panels() {
    use crate::agents::WalletBalance;

    let wallets = vec![
        WalletBalance {
            currency: "USD".to_owned(),
            amount: 0.0,
            bonus: None,
        },
        WalletBalance {
            currency: "CNY".to_owned(),
            amount: 42.5,
            bonus: Some(10.0),
        },
    ];
    let owner_a = identity(Some(10), Some("hash-a"), ProviderAccountScope::KindWide);
    let owner_b = identity(Some(20), Some("hash-b"), ProviderAccountScope::KindWide);

    let claim = DirectQueryClaim {
        nonce: nonce(1),
        claimed_at_ms: 100,
        hint: Some(owner_a.clone()),
        requested_scope: ProviderAccountScope::KindWide,
        credentials_stamp: Some(10),
        preflight_account_key: Some("hash-a".to_owned()),
    };
    let seeded = ProviderCreditsEntry {
        direct_query_claim: Some(claim),
        ..Default::default()
    };
    let (completed, _) = seeded
        .complete_account_usage(
            nonce(1),
            AccountUsageProbe::Found {
                identity: owner_a.clone(),
                snapshot: AccountUsageSnapshot {
                    balance: Some(wallets.clone()),
                    ..Default::default()
                },
            },
            1_000,
        )
        .expect("completion saved");
    assert!(completed.ok);
    assert_eq!(completed.balance.as_ref(), Some(&wallets));
    assert_eq!(completed.extra_credits, None);

    // Same-owner transient failure carries prior balance forward.
    let mut retrying = completed.clone();
    retrying.direct_query_claim = Some(DirectQueryClaim {
        nonce: nonce(2),
        claimed_at_ms: 2_000,
        hint: Some(owner_a.clone()),
        requested_scope: ProviderAccountScope::KindWide,
        credentials_stamp: Some(10),
        preflight_account_key: Some("hash-a".to_owned()),
    });
    let (carried, _) = retrying
        .complete_account_usage(nonce(2), AccountUsageProbe::Failed(owner_a.clone()), 2_500)
        .expect("failed completion saved");
    assert!(carried.ok);
    assert_eq!(carried.balance.as_ref(), Some(&wallets));

    // Owner switch drops prior balance.
    let mut switching = carried.clone();
    switching.direct_query_claim = Some(DirectQueryClaim {
        nonce: nonce(3),
        claimed_at_ms: 3_000,
        hint: Some(owner_b.clone()),
        requested_scope: ProviderAccountScope::KindWide,
        credentials_stamp: Some(20),
        preflight_account_key: Some("hash-b".to_owned()),
    });
    let (switched, completion) = switching
        .complete_account_usage(nonce(3), AccountUsageProbe::NoCredentials(owner_b), 3_500)
        .expect("switched completion saved");
    assert!(completion.account_changed);
    assert_eq!(switched.balance, None);

    // Balance is ignored by paid_usage_carries (never treated as USD paid credit).
    let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("deepseek"));
    let cache = cache_with_reading(key.clone(), completed.clone());
    let now = jiff::Timestamp::from_millisecond(1_000).unwrap();
    assert!(!cache.paid_usage_carries(&key, now));

    // Fresh balance projects onto a signed-in, decided unmetered panel while preserving API
    // extra_credits spend.
    let (_dir, runtime) = runtime();
    let mut decided = panel("deepseek", false);
    decided.logged_in = true;
    let mut undecided = panel("deepseek", false);
    undecided.logged_in = true;
    undecided.undecided = true;
    let mut mismatched = panel("deepseek", false);
    mismatched.logged_in = true;
    mismatched.account_scope = ProviderAccountScope::sub_provider("other", "oauth");
    let mut sidebar = crate::sidebar::test_support::snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![decided.clone(), undecided, mismatched],
    );
    apply_credits_cache_with(
        &mut sidebar,
        &cache,
        &AccountsConfig::default(),
        &RoomLoginSet::native(),
        1_000,
    );
    assert_eq!(sidebar.providers[0].balance.as_ref(), Some(&wallets));
    assert_eq!(
        sidebar.providers[0].extra_credits,
        Some(ExtraCredits::known(Some(12.5), None, None))
    );
    assert_eq!(sidebar.providers[1].balance, None);
    assert_eq!(sidebar.providers[2].balance, None);

    // Entries older than CREDITS_DISPLAY_MAX_AGE expire out of panel.balance.
    decided.balance = Some(wallets);
    let mut stale_sidebar = crate::sidebar::test_support::snapshot_with_panels(
        runtime.workspace_id.clone(),
        vec![decided],
    );
    apply_credits_cache_with(
        &mut stale_sidebar,
        &cache,
        &AccountsConfig::default(),
        &RoomLoginSet::native(),
        1_000 + CREDITS_DISPLAY_MAX_AGE.as_millis() as u64 + 1,
    );
    assert_eq!(stale_sidebar.providers[0].balance, None);
}

#[test]
fn sign_out_hides_cached_deepseek_balance_and_no_credentials_clears_cache() {
    use crate::agents::{AgentAccount, WalletBalance};
    use std::collections::BTreeSet;

    let (_dir, runtime) = runtime();
    let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("deepseek"));
    let logins = BTreeSet::from([key.clone()]);
    let wallets = vec![WalletBalance {
        currency: "CNY".to_owned(),
        amount: 42.5,
        bonus: Some(10.0),
    }];
    let owner_a = identity(Some(10), Some("hash-a"), ProviderAccountScope::KindWide);
    let spending = BTreeMap::from([(
        key.clone(),
        SpendTally {
            month: SpendWindow {
                usd: 12.5,
                ..Default::default()
            },
            year: SpendWindow {
                usd: 12.5,
                sessions: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    )]);
    let build_snapshot = |probed: BTreeMap<LoginKey, AgentAccount>| {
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
        snapshot.with_provider_aggregates(
            &AccountsConfig::default(),
            &probed,
            &BTreeMap::new(),
            &spending,
            &logins,
        )
    };

    // 1. Sign in: claim with hint and complete Found.
    let signed_in_claim = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(owner_a.clone()),
        900,
        nonce(1),
    )
    .saved()
    .expect("initial claim");
    let mut cache = read_credits_cache(&runtime.shared_credits_path());
    complete_claimed_account_usage(
        &mut cache,
        &key,
        signed_in_claim,
        AccountUsageProbe::Found {
            identity: owner_a,
            snapshot: AccountUsageSnapshot {
                balance: Some(wallets.clone()),
                ..Default::default()
            },
        },
        1_000,
    )
    .expect("found completion");
    write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();

    let mut signed_in = build_snapshot(BTreeMap::from([(
        key.clone(),
        AgentAccount {
            metered: Some(false),
            account_key: Some("hash-a".to_owned()),
            ..Default::default()
        },
    )]));
    apply_credits_cache_with(
        &mut signed_in,
        &cache,
        &AccountsConfig::default(),
        &RoomLoginSet::native(),
        1_500,
    );
    assert_eq!(signed_in.providers[0].balance.as_ref(), Some(&wallets));

    // 2. Sign out (both empty probed record and logged-out version-only stub): even before a
    //    refresh runs, the cached balance must not project, while API spend stays visible.
    for (label, probed) in [
        ("absent record", BTreeMap::new()),
        (
            "version-only logout stub",
            BTreeMap::from([(
                key.clone(),
                AgentAccount {
                    version: Some("0.20.2".to_owned()),
                    ..Default::default()
                },
            )]),
        ),
    ] {
        let mut signed_out = build_snapshot(probed);
        assert!(
            !signed_out.providers[0].metered && !signed_out.providers[0].undecided,
            "{label}"
        );
        apply_credits_cache_with(
            &mut signed_out,
            &cache,
            &AccountsConfig::default(),
            &RoomLoginSet::native(),
            1_500,
        );
        assert_eq!(signed_out.providers[0].balance, None, "{label}");
        assert_eq!(
            signed_out.providers[0].extra_credits,
            Some(ExtraCredits::known(Some(12.5), None, None)),
            "{label}"
        );
    }

    // 3. Claim after sign-out with no hint and complete with NoCredentials: credits.json must drop
    //    the prior balance instead of carrying it forward.
    let later = 1_000 + OAUTH_USAGE_TTL.as_millis() as u64 + 1_000;
    let signed_out_claim =
        claim_provider_account_usage_with_hint_at(&runtime, &key, None, later, nonce(2))
            .saved()
            .expect("signed-out claim");
    let mut cache = read_credits_cache(&runtime.shared_credits_path());
    complete_claimed_account_usage(
        &mut cache,
        &key,
        signed_out_claim,
        AccountUsageProbe::NoCredentials(AccountUsageIdentity::default()),
        later + 100,
    )
    .expect("no-credentials completion");
    assert_eq!(cache.logins[&key].balance, None);
    assert!(!cache.logins[&key].ok);
    assert!(cache.logins[&key].auth_settled);

    // Applying the cleared cache leaves even a signed-in panel empty until a new Found.
    apply_credits_cache_with(
        &mut signed_in,
        &cache,
        &AccountsConfig::default(),
        &RoomLoginSet::native(),
        later + 200,
    );
    assert_eq!(signed_in.providers[0].balance, None);
}

#[test]
fn api_key_credits_shell_without_spend_stays_pending() {
    use std::collections::BTreeSet;

    use crate::agents::{AgentAccount, ProviderPanelValue, ValueState};
    let now = jiff::Timestamp::UNIX_EPOCH;

    let (_dir, runtime) = runtime();
    let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"));
    let logins = BTreeSet::from([key.clone()]);
    let probed = BTreeMap::from([(
        key,
        AgentAccount {
            metered: Some(false),
            ..Default::default()
        },
    )]);
    let mut snapshot = SidebarSnapshot::build(
        runtime.workspace_id.clone(),
        Vec::new(),
        jiff::Timestamp::UNIX_EPOCH,
    );
    snapshot.agents = vec![crate::testkit::agent_state(
        "claude",
        "s1",
        jiff::Timestamp::UNIX_EPOCH,
    )]
    .into();
    snapshot = snapshot.with_provider_aggregates(
        &AccountsConfig::default(),
        &probed,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &logins,
    );
    assert!(snapshot.providers[0].is_api_key());
    assert_eq!(snapshot.providers[0].spending, None);

    apply_credits_cache_with(
        &mut snapshot,
        &CreditsCache::default(),
        &AccountsConfig::default(),
        &RoomLoginSet::native(),
        1_000,
    );
    assert_eq!(
        snapshot.providers[0].extra_credits,
        Some(ExtraCredits::known(None, None, None))
    );
    assert_eq!(
        snapshot.providers[0].value_state(ProviderPanelValue::Credits, now),
        ValueState::Pending
    );
}
