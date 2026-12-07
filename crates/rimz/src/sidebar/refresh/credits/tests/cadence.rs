use super::*;

#[test]
fn oauth_usage_cadence_and_rejection_backoff_ramp() {
    let ten_min = 10 * 60 * 1_000_u64;
    let twenty_min = 20 * 60 * 1_000_u64;
    let thirty_min = 30 * 60 * 1_000_u64;
    let one_hour = 60 * 60 * 1_000_u64;
    let mut results = Vec::new();
    results.push((
        "constants",
        OAUTH_USAGE_TTL == Duration::from_secs(10 * 60),
        OAUTH_USAGE_FAILURE_MAX_TTL == Duration::from_secs(30 * 60),
        OAUTH_USAGE_SETTLED_TTL == Duration::from_secs(60 * 60),
    ));

    let hint = identity(Some(7), Some("owner"), ProviderAccountScope::KindWide);
    for (label, make_failure) in [
        ("failed", AccountUsageProbe::Failed(hint.clone())),
        ("unsupported", AccountUsageProbe::Unsupported),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "claude@default".parse().unwrap();
        let mut t = 1_000_000_u64;
        for (step_label, expected_failures, expected_wait) in [
            ("fail-1", 1_u32, ten_min),
            ("fail-2", 2_u32, twenty_min),
            ("fail-3", 3_u32, thirty_min),
            ("fail-4-cap", 4_u32, thirty_min),
        ] {
            let claim = claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(hint.clone()),
                t,
                nonce(u128::from(expected_failures)),
            )
            .saved()
            .unwrap_or_else(|| panic!("{label} {step_label}: expected claim at t={t}"));
            let mut cache = read_credits_cache(&runtime.shared_credits_path());
            let (entry, _) = cache
                .logins
                .remove(&key)
                .unwrap()
                .complete_account_usage(claim, make_failure.clone(), t)
                .unwrap();
            let count_ok =
                entry.consecutive_failures == expected_failures && entry.oauth_floor_at_ms == t;
            cache.logins.insert(key.clone(), entry);
            write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();

            let blocked_claim = claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(hint.clone()),
                t + expected_wait,
                nonce(100),
            )
            .saved();
            let blocked_at_ttl = blocked_claim.is_none();
            if let Some(claim) = blocked_claim {
                assert!(cancel_provider_account_usage_claim(&runtime, &key, claim));
            }
            let due_after_ttl = claim_provider_account_usage_with_hint_at(
                &runtime,
                &key,
                Some(hint.clone()),
                t + expected_wait + 1,
                nonce(101),
            )
            .saved();
            let due_ok = due_after_ttl.is_some();
            if let Some(claim) = due_after_ttl {
                assert!(cancel_provider_account_usage_claim(&runtime, &key, claim));
            }
            results.push((
                if label == "failed" {
                    step_label
                } else {
                    "unsupported-step"
                },
                count_ok,
                blocked_at_ttl,
                due_ok,
            ));
            t += expected_wait + 1;
        }

        // Found resets backoff to 0 and returns to 10m cadence.
        let claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            t,
            nonce(200),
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
                    identity: hint.clone(),
                    snapshot: AccountUsageSnapshot::default(),
                },
                t,
            )
            .unwrap();
        let reset_ok = entry.consecutive_failures == 0 && entry.oauth_floor_at_ms == t;
        cache.logins.insert(key.clone(), entry);
        write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();
        let blocked_10m = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            t + ten_min,
            nonce(201),
        )
        .saved()
        .is_none();
        let due_10m = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            t + ten_min + 1,
            nonce(202),
        )
        .saved()
        .is_some();
        results.push(("found-resets", reset_ok, blocked_10m, due_10m));
    }

    // Settled auth/entitlement resets consecutive_failures and holds 1h.
    for probe in [
        AccountUsageProbe::NoCredentials(hint.clone()),
        AccountUsageProbe::NotEntitled(hint.clone()),
    ] {
        let (_dir, runtime) = runtime();
        let key: LoginKey = "claude@default".parse().unwrap();
        let t = 5_000_000_u64;
        let mut prior = claimed_entry(nonce(300), ProviderAccountScope::KindWide);
        prior.consecutive_failures = 3;
        prior.oauth_read_at_ms = t - thirty_min - 1;
        prior.oauth_floor_at_ms = t - thirty_min - 1;
        let (entry, _) = prior.complete_account_usage(nonce(300), probe, t).unwrap();
        let settled_ok =
            entry.auth_settled && entry.consecutive_failures == 0 && entry.oauth_floor_at_ms == t;
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(key.clone(), entry)]),
                ..Default::default()
            },
        )
        .unwrap();
        let blocked_1h = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
            t + one_hour,
            nonce(301),
        )
        .saved()
        .is_none();
        let due_1h = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(identity(Some(7), None, ProviderAccountScope::KindWide)),
            t + one_hour + 1,
            nonce(302),
        )
        .saved()
        .is_some();
        results.push(("settled-resets", settled_ok, blocked_1h, due_1h));
    }

    // Failure after an owner switch starts at 1 (10m), not inheriting old owner's ramp.
    {
        let mut prior = claimed_entry(nonce(400), ProviderAccountScope::KindWide);
        prior.consecutive_failures = 3;
        let (entry, completion) = prior
            .complete_account_usage(
                nonce(400),
                AccountUsageProbe::Failed(identity(
                    Some(8),
                    Some("other"),
                    ProviderAccountScope::KindWide,
                )),
                9_000_000,
            )
            .unwrap();
        results.push((
            "owner-switch-failure",
            completion.account_changed,
            entry.consecutive_failures == 1,
            entry.oauth_floor_at_ms == 9_000_000,
        ));
    }

    // Scope-switch completion copies oauth_floor_at_ms and consecutive_failures onto attempted.
    {
        let mut cache = CreditsCache::default();
        let key: LoginKey = "pi@default".parse().unwrap();
        let prior_hint = identity(Some(7), None, ProviderAccountScope::KindWide);
        let sub = ProviderAccountScope::sub_provider("openai", "oauth");
        let target_key = AccountUsageKey::new(key.clone(), sub.clone());
        *cache.entry_mut(&target_key) = ProviderCreditsEntry {
            scope: sub.clone(),
            account_key: Some("owner".to_owned()),
            consecutive_failures: 1,
            ..Default::default()
        };
        let claim = claim_due_account_usage(
            &mut cache,
            &key,
            10_000,
            nonce(500),
            ClaimLane::InUse,
            Some(prior_hint),
        )
        .unwrap();
        complete_claimed_account_usage(
            &mut cache,
            &key,
            claim,
            AccountUsageProbe::Failed(identity(Some(7), Some("owner"), sub)),
            20_000,
        )
        .unwrap();
        let attempted = &cache.logins[&key];
        let reading = &cache.scoped[&target_key];
        results.push((
            "scope-switch-attempted",
            attempted.oauth_floor_at_ms == 20_000 && reading.oauth_floor_at_ms == 20_000,
            attempted.consecutive_failures == 2 && reading.consecutive_failures == 2,
            attempted.oauth_read_at_ms == 20_000,
        ));
    }

    let expected: Vec<_> = results
        .iter()
        .map(|(label, _, _, _)| (*label, true, true, true))
        .collect();
    assert_eq!(results, expected);
}

#[test]
fn automatic_triggers_respect_the_ten_minute_floor_and_shorten_longer_waits() {
    let floor = 10 * 60 * 1_000_u64;
    let now = 5_000_000_u64;
    let owner_hint = identity(Some(7), Some("owner"), ProviderAccountScope::KindWide);
    let moved_owner_hint = identity(Some(8), Some("owner"), ProviderAccountScope::KindWide);
    let ownerless_hint = identity(Some(7), None, ProviderAccountScope::KindWide);
    let moved_ownerless_hint = identity(Some(8), None, ProviderAccountScope::KindWide);
    let key: LoginKey = "claude@default".parse().unwrap();

    let mut results = Vec::new();

    // 1. Automatic invalidate_oauth_read latches floor, preserves consecutive_failures,
    // blocks inside 10m, shortens 20m/1h down to 10m, and continues backoff on next failure.
    for (case, auth_settled, failures) in [
        ("invalidate-found", false, 0_u32),
        ("invalidate-backoff", false, 2_u32),
        ("invalidate-settled", true, 0_u32),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: 0,
                        oauth_read_hint: Some(owner_hint.clone()),
                        auth_settled,
                        consecutive_failures: failures,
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
        invalidate_oauth_read(&runtime, &key.clone().into());
        let after = read_credits_cache(&runtime.shared_credits_path()).logins[&key].clone();
        let latched_ok = after.oauth_read_at_ms == 0
            && after.oauth_floor_at_ms == now
            && after.consecutive_failures == failures
            && !after.auth_settled;
        let blocked_before = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(owner_hint.clone()),
            now + floor - 1,
            nonce(1),
        )
        .saved()
        .is_none();
        let due_at = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(owner_hint.clone()),
            now + floor,
            nonce(2),
        )
        .saved();
        let backoff_continues = if let Some(claim) = due_at {
            let (completed, _) = read_credits_cache(&runtime.shared_credits_path()).logins[&key]
                .clone()
                .complete_account_usage(
                    claim,
                    AccountUsageProbe::Failed(owner_hint.clone()),
                    now + floor,
                )
                .unwrap();
            completed.consecutive_failures == failures + 1
        } else {
            false
        };
        results.push((case, latched_ok, blocked_before, backoff_continues));
    }

    // 2. Same-owner and ownerless credential-stamp hint moves wait out 10m floor
    // and shorten longer waits (20m backoff, 1h settled) down to 10m.
    for (case, initial_hint, moved_hint, auth_settled, failures) in [
        (
            "stamp-same-owner-found",
            &owner_hint,
            &moved_owner_hint,
            false,
            0,
        ),
        (
            "stamp-same-owner-backoff",
            &owner_hint,
            &moved_owner_hint,
            false,
            2,
        ),
        (
            "stamp-same-owner-settled",
            &owner_hint,
            &moved_owner_hint,
            true,
            0,
        ),
        (
            "stamp-ownerless-found",
            &ownerless_hint,
            &moved_ownerless_hint,
            false,
            0,
        ),
        (
            "stamp-ownerless-backoff",
            &ownerless_hint,
            &moved_ownerless_hint,
            false,
            2,
        ),
        (
            "stamp-ownerless-settled",
            &ownerless_hint,
            &moved_ownerless_hint,
            true,
            0,
        ),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(initial_hint.clone()),
                        auth_settled,
                        consecutive_failures: failures,
                        credentials_stamp: Some(7),
                        account_key: initial_hint.account_key.clone(),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let blocked_before = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_hint.clone()),
            now + floor - 1,
            nonce(10),
        )
        .saved()
        .is_none();
        let due_at = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_hint.clone()),
            now + floor,
            nonce(11),
        )
        .saved()
        .is_some();
        results.push((case, true, blocked_before, due_at));
    }

    // 3. Realtime merge with new credentials_stamp on same owner preserves floor & failures.
    {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(owner_hint.clone()),
                        auth_settled: true,
                        consecutive_failures: 2,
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
        merge_provider_realtime_usage(
            &runtime,
            &key,
            moved_owner_hint.clone(),
            plan_reading("pro"),
        );
        let merged = read_credits_cache(&runtime.shared_credits_path()).logins[&key].clone();
        let state_ok = merged.oauth_read_at_ms == 0
            && merged.oauth_floor_at_ms == now
            && merged.consecutive_failures == 2
            && !merged.auth_settled;
        let blocked_before = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_owner_hint.clone()),
            now + floor - 1,
            nonce(20),
        )
        .saved()
        .is_none();
        let due_at = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_owner_hint.clone()),
            now + floor,
            nonce(21),
        )
        .saved()
        .is_some();
        results.push(("realtime-stamp-move", state_ok, blocked_before, due_at));
    }

    // 4. Legacy cache entry without oauth_floor_at_ms still enforces 10m floor from
    //    oauth_read_at_ms.
    {
        let (_dir, runtime) = runtime();
        let legacy: CreditsCache = serde_json::from_value(serde_json::json!({
            "refreshed_at_ms": now,
            "logins": {
                "claude@default": {
                    "observed_at_ms": now,
                    "oauth_read_at_ms": now,
                    "oauth_read_hint": {"scope": {"kind": "kind_wide"}, "credentials_stamp": 7},
                    "auth_settled": true,
                    "credentials_stamp": 7,
                    "ok": true
                }
            }
        }))
        .unwrap();
        write_credits_cache(&runtime.shared_credits_path(), &legacy).unwrap();
        let blocked_on_stamp = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_ownerless_hint.clone()),
            now + floor - 1,
            nonce(30),
        )
        .saved()
        .is_none();
        invalidate_oauth_read(&runtime, &key.clone().into());
        let blocked_after_invalidate = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_ownerless_hint.clone()),
            now + floor - 1,
            nonce(31),
        )
        .saved()
        .is_none();
        let due_at = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(moved_ownerless_hint),
            now + floor,
            nonce(32),
        )
        .saved()
        .is_some();
        results.push((
            "legacy-floor-fallback",
            blocked_on_stamp,
            blocked_after_invalidate,
            due_at,
        ));
    }

    let expected: Vec<_> = results
        .iter()
        .map(|(case, _, _, _)| (*case, true, true, true))
        .collect();
    assert_eq!(results, expected);
}

#[test]
fn owner_switch_scope_switch_and_forced_invalidation_bypass_the_floor_while_idle_holds() {
    let now = 5_000_000_u64;
    let idle_floor = IDLE_OAUTH_USAGE_TTL.as_millis() as u64;
    let key: LoginKey = "claude@default".parse().unwrap();
    let owner_a = identity(Some(7), Some("owner-a"), ProviderAccountScope::KindWide);
    let owner_b = identity(Some(7), Some("owner-b"), ProviderAccountScope::KindWide);
    let owner_c = identity(Some(7), Some("owner-c"), ProviderAccountScope::KindWide);
    let sub = ProviderAccountScope::sub_provider("openai", "oauth");

    let mut results = Vec::new();

    // 1. Proven owner switch bypasses 10m floor before and after automatic invalidation.
    for (case, invalidate) in [("owner-switch", false), ("owner-switch-invalidated", true)] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(owner_a.clone()),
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
        if invalidate {
            invalidate_oauth_read(&runtime, &key.clone().into());
        }
        let due = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(owner_b.clone()),
            now + 1,
            nonce(1),
        )
        .saved()
        .is_some();
        results.push((case, due));
    }

    // 2. Scope switch gets its own fresh budget immediately.
    {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(owner_a.clone()),
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let due = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(identity(Some(7), Some("owner-a"), sub)),
            now + 1,
            nonce(2),
        )
        .saved()
        .is_some();
        results.push(("scope-switch", due));
    }

    // 3. Mismatched probe identity under lagging hint: neither lagging hint nor caught-up
    // already-read owner bypasses the floor; a third genuinely new owner does.
    for (case, hint, expected_due) in [
        ("mismatch-lagging-hint", &owner_a, false),
        ("mismatch-caught-up-owner", &owner_b, false),
        ("mismatch-new-third-owner", &owner_c, true),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(owner_a.clone()),
                        account_key: Some("owner-b".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        let due = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(hint.clone()),
            now + 1,
            nonce(3),
        )
        .saved()
        .is_some();
        results.push((case, due == expected_due));
    }

    // 4. force_invalidate_oauth_read clears oauth_floor_at_ms so claim runs at once.
    {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(owner_a.clone()),
                        auth_settled: true,
                        consecutive_failures: 2,
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        force_invalidate_oauth_read(&runtime, &key.clone().into());
        let entry = read_credits_cache(&runtime.shared_credits_path()).logins[&key].clone();
        let due = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(owner_a.clone()),
            now + 1,
            nonce(4),
        )
        .saved()
        .is_some();
        results.push((
            "force-invalidate",
            entry.oauth_floor_at_ms == 0 && entry.oauth_read_at_ms == 0 && due,
        ));
    }

    // 5. Idle account holds 3h floor across automatic invalidation and owner switch hints.
    for (case, invalidate, hint) in [
        ("idle-invalidated", true, Some(owner_a.clone())),
        ("idle-owner-switch", false, Some(owner_b.clone())),
    ] {
        let (_dir, runtime) = runtime();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                logins: BTreeMap::from([(
                    key.clone(),
                    ProviderCreditsEntry {
                        oauth_read_at_ms: now,
                        oauth_floor_at_ms: now,
                        oauth_read_hint: Some(owner_a.clone()),
                        account_key: Some("owner-a".to_owned()),
                        ok: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        if invalidate {
            invalidate_oauth_read(&runtime, &key.clone().into());
        }
        let blocked = claim_idle_account_usage_at(
            &runtime,
            &key,
            hint.clone(),
            now + idle_floor - 1,
            nonce(5),
        )
        .saved()
        .is_none();
        let due = claim_idle_account_usage_at(&runtime, &key, hint, now + idle_floor, nonce(6))
            .saved()
            .is_some();
        results.push((case, blocked && due));
    }

    let expected: Vec<_> = results.iter().map(|(case, _)| (*case, true)).collect();
    assert_eq!(results, expected);
}

#[test]
fn credits_entry_floor_and_failure_fields_default_and_omit_when_zero() {
    let default_json = serde_json::to_value(ProviderCreditsEntry::default()).unwrap();
    assert!(default_json.get("oauth_floor_at_ms").is_none());
    assert!(default_json.get("consecutive_failures").is_none());

    let legacy: ProviderCreditsEntry = serde_json::from_value(serde_json::json!({
        "observed_at_ms": 1,
        "oauth_read_at_ms": 50,
        "ok": true
    }))
    .unwrap();
    assert_eq!(legacy.oauth_floor_at_ms, 0);
    assert_eq!(legacy.consecutive_failures, 0);

    let populated = ProviderCreditsEntry {
        oauth_read_at_ms: 50,
        oauth_floor_at_ms: 50,
        consecutive_failures: 2,
        ..Default::default()
    };
    let wire = serde_json::to_value(&populated).unwrap();
    assert_eq!(wire["oauth_floor_at_ms"], 50);
    assert_eq!(wire["consecutive_failures"], 2);
    let roundtrip: ProviderCreditsEntry = serde_json::from_value(wire).unwrap();
    assert_eq!(roundtrip, populated);
}

#[test]
fn automatic_invalidation_keeps_live_claim_and_prevents_duplicate_requests() {
    let (_dir, runtime) = runtime();
    let key: LoginKey = "claude@default".parse().unwrap();
    let owner = identity(Some(7), Some("owner-a"), ProviderAccountScope::KindWide);
    let now = 5_000_000_u64;
    let old_read = now - 15 * 60 * 1_000;
    write_credits_cache(
        &runtime.shared_credits_path(),
        &CreditsCache {
            logins: BTreeMap::from([(
                key.clone(),
                ProviderCreditsEntry {
                    oauth_read_at_ms: old_read,
                    oauth_floor_at_ms: old_read,
                    oauth_read_hint: Some(owner.clone()),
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

    // First helper claims while prior read is older than 10m.
    let first = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(owner.clone()),
        now,
        nonce(701),
    )
    .saved()
    .expect("initial claim should succeed");

    // Automatic pull-forward invalidates freshness while the first helper is in flight.
    invalidate_oauth_read(&runtime, &key.clone().into());
    let after_invalidate = read_credits_cache(&runtime.shared_credits_path()).logins[&key].clone();
    assert_eq!(after_invalidate.oauth_read_at_ms, 0);
    assert_eq!(after_invalidate.oauth_floor_at_ms, old_read);
    assert_eq!(
        after_invalidate
            .direct_query_claim
            .as_ref()
            .map(|claim| claim.nonce),
        Some(first),
        "automatic invalidation must keep the live in-flight claim"
    );

    // Same-pass scheduling must not grant a duplicate claim while the first is live.
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(owner.clone()),
            now,
            nonce(702)
        )
        .saved(),
        None,
        "live claim must block a duplicate request after automatic invalidation"
    );

    // The first helper completes against its preserved nonce and stamps the floor.
    let mut cache = read_credits_cache(&runtime.shared_credits_path());
    let completed = complete_claimed_account_usage(
        &mut cache,
        &key,
        first,
        AccountUsageProbe::Found {
            identity: owner.clone(),
            snapshot: AccountUsageSnapshot::default(),
        },
        now + 500,
    );
    assert!(completed.is_some());
    let entry = &cache.logins[&key];
    assert_eq!(entry.oauth_read_at_ms, now + 500);
    assert_eq!(entry.oauth_floor_at_ms, now + 500);
    assert_eq!(entry.direct_query_claim, None);

    // Explicit forced invalidation still clears the live claim and floor.
    write_credits_cache(&runtime.shared_credits_path(), &cache).unwrap();
    let live = claim_provider_account_usage_with_hint_at(
        &runtime,
        &key,
        Some(owner.clone()),
        now + 500 + OAUTH_USAGE_TTL.as_millis() as u64 + 1,
        nonce(703),
    )
    .saved()
    .unwrap();
    assert_eq!(live, nonce(703));
    force_invalidate_oauth_read(&runtime, &key.clone().into());
    let forced = read_credits_cache(&runtime.shared_credits_path()).logins[&key].clone();
    assert_eq!(forced.direct_query_claim, None);
    assert_eq!(forced.oauth_floor_at_ms, 0);
    assert_eq!(
        claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(owner),
            now + 600,
            nonce(704)
        )
        .saved(),
        Some(nonce(704))
    );
}

#[test]
fn realtime_merge_preserves_floor_and_failures_across_unknown_owner_transitions() {
    let floor = OAUTH_USAGE_TTL.as_millis() as u64;
    let now = 5_000_000_u64;
    let mut results = Vec::new();

    for (case, prior_owner, incoming_owner, expect_carried) in [
        ("none-to-some", None, Some("owner-a"), true),
        ("some-to-none", Some("owner-a"), None, true),
        ("some-to-other", Some("owner-a"), Some("owner-b"), false),
    ] {
        let mut prior = prior_with_state(prior_owner, ProviderAccountScope::KindWide);
        prior.oauth_read_at_ms = now;
        prior.oauth_floor_at_ms = now;
        prior.consecutive_failures = 2;
        prior.direct_query_claim = None;
        let incoming = identity(Some(8), incoming_owner, ProviderAccountScope::KindWide);
        let merged = merged_over(Some(prior), incoming.clone(), plan_reading("plus"));
        let expected_floor = if expect_carried { now } else { 0 };
        let expected_failures = if expect_carried { 2 } else { 0 };
        let fields_ok = merged.oauth_floor_at_ms == expected_floor
            && merged.consecutive_failures == expected_failures
            && merged.oauth_read_at_ms == 0
            && !merged.auth_settled
            && entitlement(&merged) == serde_json::json!("ok")
            && merged.plan.as_deref() == Some("plus");

        // Verify a follow-up direct claim honors the carried 10m floor on None <-> Some
        // and runs immediately on Some("owner-a") -> Some("owner-b").
        let (_dir, runtime) = runtime();
        let key: LoginKey = "codex@default".parse().unwrap();
        write_credits_cache(
            &runtime.shared_credits_path(),
            &CreditsCache {
                refreshed_at_ms: now,
                logins: BTreeMap::from([(key.clone(), merged)]),
                ..Default::default()
            },
        )
        .unwrap();
        let inside_floor_claim = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(incoming.clone()),
            now + floor - 1,
            nonce(801),
        )
        .saved();
        let inside_ok = if expect_carried {
            inside_floor_claim.is_none()
        } else {
            inside_floor_claim.is_some()
        };
        if let Some(claim) = inside_floor_claim {
            assert!(cancel_provider_account_usage_claim(&runtime, &key, claim));
        }
        let at_floor_ok = claim_provider_account_usage_with_hint_at(
            &runtime,
            &key,
            Some(incoming),
            now + floor,
            nonce(802),
        )
        .saved()
        .is_some();
        results.push((case, fields_ok, inside_ok, at_floor_ok));
    }

    let expected: Vec<_> = results
        .iter()
        .map(|(case, _, _, _)| (*case, true, true, true))
        .collect();
    assert_eq!(results, expected);
}

#[test]
fn cache_derived_claim_identity_keeps_entry_owner_over_lagging_hint_and_adopts_proven_switch() {
    let scope = ProviderAccountScope::KindWide;
    let entry = ProviderCreditsEntry {
        scope: scope.clone(),
        oauth_read_hint: Some(identity(Some(7), Some("owner-a"), scope.clone())),
        credentials_stamp: Some(7),
        account_key: Some("owner-b".to_owned()),
        ..Default::default()
    };

    // Lagging accounts.json hint ("owner-a") must not overwrite newer entry owner ("owner-b").
    assert_eq!(
        cache_derived_claim_identity(
            &entry,
            Some(identity(Some(7), Some("owner-a"), scope.clone()))
        ),
        identity(Some(7), Some("owner-b"), scope.clone())
    );
    // Caught-up hint ("owner-b") keeps "owner-b".
    assert_eq!(
        cache_derived_claim_identity(
            &entry,
            Some(identity(Some(8), Some("owner-b"), scope.clone()))
        ),
        identity(Some(8), Some("owner-b"), scope.clone())
    );
    // Proven third owner ("owner-c") becomes preflight_account_key.
    assert_eq!(
        cache_derived_claim_identity(
            &entry,
            Some(identity(Some(8), Some("owner-c"), scope.clone()))
        ),
        identity(Some(8), Some("owner-c"), scope)
    );
}
