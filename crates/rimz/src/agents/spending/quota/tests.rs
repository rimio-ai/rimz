use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp, tz::TimeZone};

use super::*;
use crate::agents::context::{RateLimitWindowScope, WindowAmount, WindowSource};
use crate::config::AccountCapacityOverrides;
use crate::ids::{AgentKind, LoginName};

fn ts(iso: &str) -> Timestamp {
    iso.parse().unwrap()
}

fn auth_window(
    duration_mins: u32,
    used: Option<u8>,
    resets_at: Option<Timestamp>,
    observed_at: Timestamp,
) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage: used,
        resets_at,
        duration_mins: Some(duration_mins),
        observed_at: Some(observed_at),
        source: WindowSource::Authoritative,
        ..Default::default()
    }
}

fn fixture() -> (tempfile::TempDir, SpendingHistoryPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = SpendingHistoryPaths::under(&dir.path().join("accounts"));
    (dir, paths)
}

#[test]
fn identity_relativizes_under_accounts_keeps_external_absolute_and_falls_back_lexically() {
    let (dir, paths) = fixture();
    let accounts_root = dir.path().join("accounts");
    let existing_named = accounts_root.join("claude/work");
    std::fs::create_dir_all(&existing_named).unwrap();

    let login_in_accounts = ProviderLogin::named(
        AgentKind::new_unchecked("claude"),
        "work".parse::<LoginName>().unwrap(),
        existing_named,
    )
    .unwrap();
    let id = identity_for_login(
        &login_in_accounts,
        &ProviderAccountScope::KindWide,
        &BTreeMap::new(),
        &paths,
    )
    .unwrap();
    assert_eq!(
        id,
        QuotaIdentity {
            provider: AgentKind::new_unchecked("claude"),
            home: PathBuf::from("claude/work"),
            scope: None,
        }
    );

    let absent_named = accounts_root.join("codex/./missing/../spare");
    let login_absent = ProviderLogin::named(
        AgentKind::new_unchecked("codex"),
        "spare".parse::<LoginName>().unwrap(),
        absent_named,
    )
    .unwrap();
    let id = identity_for_login(
        &login_absent,
        &ProviderAccountScope::KindWide,
        &BTreeMap::new(),
        &paths,
    )
    .unwrap();
    assert_eq!(
        id.home,
        PathBuf::from("codex/spare"),
        "absent directory under accounts/ must relativize via lexical fallback"
    );

    let external = dir.path().join("outside/pi-home");
    std::fs::create_dir_all(&external).unwrap();
    let login_external = ProviderLogin::named(
        AgentKind::new_unchecked("pi"),
        "alt".parse::<LoginName>().unwrap(),
        external.clone(),
    )
    .unwrap();
    let id = identity_for_login(
        &login_external,
        &ProviderAccountScope::sub_provider("anthropic", "oauth"),
        &BTreeMap::new(),
        &paths,
    )
    .unwrap();
    assert_eq!(
        id.home,
        std::fs::canonicalize(&external).unwrap(),
        "external home outside accounts/ must stay absolute"
    );
    assert_eq!(
        id.scope.as_deref(),
        Some("anthropic/oauth"),
        "sub-provider scope must format as provider/variant"
    );
}

#[test]
fn snapshot_writer_enforces_anchor_differences_order_and_torn_tail_recovery() {
    let (_dir, paths) = fixture();
    let identity = QuotaIdentity {
        provider: AgentKind::new_unchecked("claude"),
        home: PathBuf::from("claude/work"),
        scope: None,
    };
    let utc = TimeZone::UTC;
    let overrides = AccountCapacityOverrides::default();
    let t0 = ts("2026-06-01T10:00:00Z");
    let reset = t0 + SignedDuration::from_hours(4);

    let write = |_at: Timestamp,
                 plan: Option<&str>,
                 account_id: Option<&str>,
                 windows: Vec<RateLimitWindow>| {
        record_snapshot(
            &paths,
            SnapshotInput {
                identity: identity.clone(),
                account_id: account_id.map(str::to_owned),
                plan: plan.map(str::to_owned),
                windows,
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap()
    };

    assert!(
        write(
            t0,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(20), Some(reset), t0)],
        ),
        "first reading must write"
    );
    let t1 = t0 + SignedDuration::from_mins(15);
    assert!(
        !write(
            t1,
            Some("max_5x"),
            Some("acct-2"),
            vec![auth_window(
                300,
                Some(20),
                Some(reset + SignedDuration::from_secs(60)),
                t1,
            )],
        ),
        "identical reading inside the hour with plan/account_id change and <=60s reset drift must not write"
    );
    let older = t0 - SignedDuration::from_mins(5);
    assert!(
        !write(
            older,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(99), Some(reset), older)],
        ),
        "older reading must be skipped"
    );
    let t2 = t0 + SignedDuration::from_hours(1);
    assert!(
        write(
            t2,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(20), Some(reset), t2)],
        ),
        "unchanged reading an hour later must write an hourly anchor"
    );

    let t3 = t2 + SignedDuration::from_mins(1);
    assert!(
        write(
            t3,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(21), Some(reset), t3)],
        ),
        "used_percentage change must write"
    );
    let t4 = t3 + SignedDuration::from_mins(1);
    let moved_reset = reset + SignedDuration::from_secs(61);
    assert!(
        write(
            t4,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(21), Some(moved_reset), t4)],
        ),
        "started window reset drift > 60s must write"
    );
    let t5 = t4 + SignedDuration::from_mins(1);
    let mut with_amount = auth_window(300, Some(21), Some(moved_reset), t5);
    with_amount.amount = Some(WindowAmount {
        used: 5,
        limit: 100,
    });
    assert!(
        write(t5, Some("pro"), Some("acct-1"), vec![with_amount.clone()]),
        "amount used change must write"
    );
    let t5b = t5 + SignedDuration::from_mins(1);
    let mut changed_limit = auth_window(300, Some(21), Some(moved_reset), t5b);
    changed_limit.amount = Some(WindowAmount {
        used: 5,
        limit: 200,
    });
    assert!(
        write(
            t5b,
            Some("pro"),
            Some("acct-1"),
            vec![changed_limit.clone()]
        ),
        "amount limit change must write"
    );
    let t6 = t5b + SignedDuration::from_mins(1);
    let mut lifted = changed_limit;
    lifted.observed_at = Some(t6);
    lifted.lifted = true;
    assert!(
        write(t6, Some("pro"), Some("acct-1"), vec![lifted.clone()]),
        "lifted flag change must write"
    );
    let t7 = t6 + SignedDuration::from_mins(1);
    let mut scoped = auth_window(300, Some(10), Some(moved_reset), t7);
    scoped.scope = Some(RateLimitWindowScope {
        id: "sonnet".to_owned(),
        label: "Sonnet".to_owned(),
    });
    assert!(
        write(t7, Some("pro"), Some("acct-1"), vec![lifted, scoped]),
        "window key set change must write"
    );
    let t8 = t7 + SignedDuration::from_mins(1);
    let ready_reset_1 = t8 + SignedDuration::from_hours(5);
    assert!(
        write(
            t8,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(0), Some(ready_reset_1), t8)],
        ),
        "window key set shrinking must write"
    );
    let t9 = t8 + SignedDuration::from_mins(10);
    let ready_reset_2 = t9 + SignedDuration::from_hours(5);
    assert!(
        !write(
            t9,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(0), Some(ready_reset_2), t9)],
        ),
        "not-started sliding reset must not trigger a snapshot"
    );
    let t10 = t9 + SignedDuration::from_mins(10);
    let started_reset = t10 + SignedDuration::from_hours(4);
    assert!(
        write(
            t10,
            Some("pro"),
            Some("acct-1"),
            vec![auth_window(300, Some(0), Some(started_reset), t10)],
        ),
        "not-started to started transition must trigger a snapshot even at 0% used"
    );

    let seg_path = paths.quota("2026-06-01".parse().unwrap());
    let mut raw = std::fs::read(&seg_path).unwrap();
    raw.extend_from_slice(b"{\"v\":1,\"kind\":\"snapshot\",\"broken\":");
    std::fs::write(&seg_path, raw).unwrap();
    let t11 = t10 + SignedDuration::from_mins(1);
    assert!(write(
        t11,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(50), Some(started_reset), t11)],
    ));
    let decoded = read_segment_checked(&seg_path).unwrap();
    assert_eq!(
        decoded.len(),
        11,
        "append after torn tail without newline must stay decodable"
    );
    assert_eq!(decoded.last().unwrap().at(), t11);
}

#[test]
fn window_reset_keeps_the_assist_log_spelling() {
    for (reset, expected) in [
        (
            QuotaWindowReset {
                duration_mins: None,
                resets_at: None,
            },
            serde_json::json!({}),
        ),
        (
            QuotaWindowReset {
                duration_mins: Some(300),
                resets_at: Some(ts("2026-06-01T10:00:00Z")),
            },
            serde_json::json!({
                "duration_mins": 300,
                "resets_at": "2026-06-01T10:00:00Z",
            }),
        ),
    ] {
        assert_eq!(serde_json::to_value(reset).unwrap(), expected);
    }
}

#[test]
fn snapshot_lookup_spans_utc_midnight_to_previous_day_segment() {
    let (_dir, paths) = fixture();
    let identity = QuotaIdentity {
        provider: AgentKind::new_unchecked("codex"),
        home: PathBuf::from("codex/work"),
        scope: None,
    };
    let utc = TimeZone::UTC;
    let overrides = AccountCapacityOverrides::default();
    let before_midnight = ts("2026-06-01T23:50:00Z");
    let after_midnight = ts("2026-06-02T00:10:00Z");
    let reset = ts("2026-06-02T04:00:00Z");

    assert!(
        record_snapshot(
            &paths,
            SnapshotInput {
                identity: identity.clone(),
                account_id: None,
                plan: Some("plus".to_owned()),
                windows: vec![auth_window(300, Some(30), Some(reset), before_midnight)],
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap()
    );
    assert!(
        !record_snapshot(
            &paths,
            SnapshotInput {
                identity,
                account_id: None,
                plan: Some("plus".to_owned()),
                windows: vec![auth_window(300, Some(30), Some(reset), after_midnight)],
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap(),
        "identical reading 20m across UTC midnight must deduplicate against yesterday's segment"
    );
    assert!(!paths.quota("2026-06-02".parse().unwrap()).exists());
}

fn snapshot_record(
    identity: &QuotaIdentity,
    at: Timestamp,
    account_id: Option<&str>,
    windows: Vec<RateLimitWindow>,
) -> QuotaRecord {
    QuotaRecord {
        v: VERSION,
        body: QuotaRecordBody::Snapshot(QuotaSnapshot {
            at,
            identity: identity.clone(),
            account_id: account_id.map(str::to_owned),
            plan: None,
            plan_key: None,
            capacity: None,
            windows,
        }),
    }
}

fn redeem_record(
    identity: &QuotaIdentity,
    at: Timestamp,
    request_id: &str,
    outcome: Option<&str>,
    windows_reset: bool,
    window_resets: Vec<QuotaWindowReset>,
) -> QuotaRecord {
    QuotaRecord {
        v: VERSION,
        body: QuotaRecordBody::Redeem(QuotaRedeem {
            at,
            provider: identity.provider.clone(),
            home: identity.home.clone(),
            request_id: request_id.to_owned(),
            trigger: RedeemTrigger::Manual,
            reason: "manual".to_owned(),
            credits: 1,
            outcome: outcome.map(str::to_owned),
            windows_reset,
            window_resets,
            soonest_expiry: None,
            natural_reset: None,
            error: None,
            before: None,
            after: None,
        }),
    }
}

#[test]
fn read_records_spans_days_filters_range_skips_corrupt_and_sorts_oldest_first() {
    let (_dir, paths) = fixture();
    let id = QuotaIdentity {
        provider: AgentKind::new_unchecked("claude"),
        home: PathBuf::from("claude/work"),
        scope: None,
    };
    let t1 = ts("2026-06-01T22:00:00Z");
    let t2 = ts("2026-06-01T23:30:00Z");
    let t3 = ts("2026-06-02T01:00:00Z");
    let t4 = ts("2026-06-03T05:00:00Z");

    let seg1 = paths.quota("2026-06-01".parse().unwrap());
    std::fs::create_dir_all(seg1.parent().unwrap()).unwrap();
    let r2 = serde_json::to_string(&snapshot_record(
        &id,
        t2,
        Some("a"),
        vec![auth_window(
            300,
            Some(30),
            Some(t2 + SignedDuration::from_hours(3)),
            t2,
        )],
    ))
    .unwrap();
    let mut r1_val = serde_json::to_value(snapshot_record(
        &id,
        t1,
        Some("a"),
        vec![auth_window(
            300,
            Some(10),
            Some(t1 + SignedDuration::from_hours(4)),
            t1,
        )],
    ))
    .unwrap();
    r1_val
        .as_object_mut()
        .unwrap()
        .insert("future_key".to_owned(), serde_json::json!(true));
    let mut v2_val = serde_json::to_value(snapshot_record(
        &id,
        t2,
        Some("a"),
        vec![auth_window(
            300,
            Some(99),
            Some(t2 + SignedDuration::from_hours(3)),
            t2,
        )],
    ))
    .unwrap();
    v2_val["v"] = serde_json::json!(2);
    std::fs::write(&seg1, format!("{r2}\nnot-json\n{}\n{}\n", r1_val, v2_val)).unwrap();

    append_record(
        &paths,
        &snapshot_record(
            &id,
            t3,
            Some("a"),
            vec![auth_window(
                300,
                Some(40),
                Some(t3 + SignedDuration::from_hours(2)),
                t3,
            )],
        ),
    )
    .unwrap();
    append_record(
        &paths,
        &snapshot_record(
            &id,
            t4,
            Some("a"),
            vec![auth_window(
                300,
                Some(50),
                Some(t4 + SignedDuration::from_hours(2)),
                t4,
            )],
        ),
    )
    .unwrap();

    let records = read_records(&paths, t1, t3).unwrap();
    let stamps: Vec<Timestamp> = records.iter().map(QuotaRecord::at).collect();
    assert_eq!(
        stamps,
        vec![t1, t2, t3],
        "must sort out-of-order rows, keep unknown keys, and skip corrupt or v2 lines"
    );
    assert!(read_records(&paths, t4, t1).unwrap().is_empty());
}

#[test]
fn derive_events_covers_resets_refills_redeems_gaps_and_guards() {
    let id = QuotaIdentity {
        provider: AgentKind::new_unchecked("claude"),
        home: PathBuf::from("claude/work"),
        scope: None,
    };
    let t = |iso: &str| ts(iso);

    let prev_at = t("2026-06-01T10:00:00Z");
    let prev_reset = t("2026-06-01T14:00:00Z");
    let curr_at = t("2026-06-02T09:00:00Z");
    let next_reset = t("2026-06-02T13:00:00Z");
    let natural = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("a1"),
            vec![auth_window(300, Some(60), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            curr_at,
            Some("a1"),
            vec![auth_window(300, Some(10), Some(next_reset), curr_at)],
        ),
    ]);
    assert_eq!(
        natural,
        vec![QuotaEvent {
            kind: QuotaEventKind::Reset,
            at: curr_at,
            after: prev_at,
            identity: id.clone(),
            duration_mins: 300,
            cause: QuotaEventCause::Natural,
            request_id: None,
            early: false,
            percentage: None,
        }],
        "natural reset must carry unpolled gap in after/at"
    );

    let early_at = t("2026-06-01T12:00:00Z");
    let early_next = t("2026-06-01T17:00:00Z");
    let early = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("a1"),
            vec![auth_window(300, Some(80), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            early_at,
            Some("a1"),
            vec![auth_window(300, Some(5), Some(early_next), early_at)],
        ),
    ]);
    assert_eq!(
        early,
        vec![QuotaEvent {
            kind: QuotaEventKind::Reset,
            at: early_at,
            after: prev_at,
            identity: id.clone(),
            duration_mins: 300,
            cause: QuotaEventCause::External,
            request_id: None,
            early: true,
            percentage: None,
        }],
        "reset while prior reset is still ahead with no redeem must be early external"
    );

    let became_ready = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("a1"),
            vec![auth_window(300, Some(40), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            early_at,
            Some("a1"),
            vec![auth_window(300, Some(0), None, early_at)],
        ),
    ]);
    assert_eq!(
        became_ready.len(),
        1,
        "started -> ready transition must emit a reset"
    );
    assert_eq!(became_ready[0].kind, QuotaEventKind::Reset);
    assert!(became_ready[0].early);
    assert_eq!(became_ready[0].cause, QuotaEventCause::External);

    let redeem_at = t("2026-06-01T11:30:00Z");
    let bracketed = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("a1"),
            vec![auth_window(
                10_080,
                Some(90),
                Some(t("2026-06-05T10:00:00Z")),
                prev_at,
            )],
        ),
        redeem_record(
            &id,
            redeem_at,
            "req-1",
            Some("reset"),
            true,
            vec![QuotaWindowReset {
                duration_mins: Some(10_080),
                resets_at: Some(t("2026-06-08T11:30:00Z")),
            }],
        ),
        snapshot_record(
            &id,
            early_at,
            Some("a1"),
            vec![auth_window(
                10_080,
                Some(0),
                Some(t("2026-06-08T11:30:00Z")),
                early_at,
            )],
        ),
    ]);
    assert_eq!(
        bracketed,
        vec![QuotaEvent {
            kind: QuotaEventKind::Reset,
            at: early_at,
            after: prev_at,
            identity: id.clone(),
            duration_mins: 10_080,
            cause: QuotaEventCause::Redeem,
            request_id: Some("req-1".to_owned()),
            early: true,
            percentage: None,
        }],
        "redeem-bracketed reset must carry request_id and suppress unbracketed fallback"
    );

    let week_reset = t("2026-06-05T10:00:00Z");
    let t_a = t("2026-06-01T10:00:00Z");
    let t_b = t("2026-06-01T11:00:00Z");
    let t_c = t("2026-06-01T12:00:00Z");
    let t_d = t("2026-06-01T13:00:00Z");
    let refills = derive_events(&[
        snapshot_record(
            &id,
            t_a,
            Some("a1"),
            vec![auth_window(10_080, Some(50), Some(week_reset), t_a)],
        ),
        snapshot_record(
            &id,
            t_b,
            Some("a1"),
            vec![auth_window(
                10_080,
                Some(49),
                Some(week_reset + SignedDuration::from_secs(30)),
                t_b,
            )],
        ),
        snapshot_record(
            &id,
            t_c,
            Some("a1"),
            vec![auth_window(
                10_080,
                Some(47),
                Some(week_reset - SignedDuration::from_secs(30)),
                t_c,
            )],
        ),
        redeem_record(
            &id,
            t("2026-06-01T12:30:00Z"),
            "req-refill",
            Some("reset"),
            true,
            vec![],
        ),
        snapshot_record(
            &id,
            t_d,
            Some("a1"),
            vec![auth_window(10_080, Some(0), Some(week_reset), t_d)],
        ),
    ]);
    assert_eq!(
        refills,
        vec![
            QuotaEvent {
                kind: QuotaEventKind::Refill,
                at: t_c,
                after: t_b,
                identity: id.clone(),
                duration_mins: 10_080,
                cause: QuotaEventCause::External,
                request_id: None,
                early: false,
                percentage: Some(2),
            },
            QuotaEvent {
                kind: QuotaEventKind::Refill,
                at: t_d,
                after: t_c,
                identity: id.clone(),
                duration_mins: 10_080,
                cause: QuotaEventCause::Redeem,
                request_id: Some("req-refill".to_owned()),
                early: false,
                percentage: Some(47),
            },
        ],
        "1-point drop emits no refill; 2-point drop within 60s tolerance emits external refill; keeps-schedule redeem emits refill"
    );

    let unstarted = derive_events(&[
        snapshot_record(
            &id,
            t_a,
            Some("a1"),
            vec![auth_window(
                300,
                Some(0),
                Some(t_a + SignedDuration::from_hours(5)),
                t_a,
            )],
        ),
        snapshot_record(
            &id,
            t_b,
            Some("a1"),
            vec![auth_window(
                300,
                Some(0),
                Some(t_b + SignedDuration::from_hours(5)),
                t_b,
            )],
        ),
        snapshot_record(
            &id,
            t_c,
            Some("a1"),
            vec![auth_window(
                300,
                Some(15),
                Some(t_c + SignedDuration::from_hours(4)),
                t_c,
            )],
        ),
    ]);
    assert!(
        unstarted.is_empty(),
        "unstarted prior must not emit events: {unstarted:?}"
    );

    let mut lifted_win = auth_window(300, Some(0), Some(prev_reset), t_b);
    lifted_win.lifted = true;
    let carried = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("a1"),
            vec![auth_window(300, Some(50), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            t_b,
            Some("a1"),
            vec![auth_window(300, None, None, t_b)],
        ),
        snapshot_record(&id, t_c, Some("a1"), vec![]),
        snapshot_record(&id, t_d, Some("a1"), vec![lifted_win]),
        snapshot_record(
            &id,
            curr_at,
            Some("a1"),
            vec![auth_window(300, Some(5), Some(next_reset), curr_at)],
        ),
    ]);
    assert_eq!(
        carried.len(),
        1,
        "prior reading must carry across unknown, absent, and lifted snapshots"
    );
    assert_eq!(carried[0].after, prev_at);
    assert_eq!(carried[0].at, curr_at);
    assert_eq!(carried[0].cause, QuotaEventCause::Natural);

    let broken = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("acct-old"),
            vec![auth_window(300, Some(80), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            early_at,
            Some("acct-new"),
            vec![auth_window(300, Some(5), Some(early_next), early_at)],
        ),
    ]);
    assert!(
        broken.is_empty(),
        "account_id change must break derivation: {broken:?}"
    );
    let one_unknown_id = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("acct-old"),
            vec![auth_window(300, Some(80), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            early_at,
            None,
            vec![auth_window(300, Some(5), Some(early_next), early_at)],
        ),
    ]);
    assert_eq!(
        one_unknown_id.len(),
        1,
        "missing account_id on one side must not break derivation"
    );

    let refill_at = t("2026-06-01T11:00:00Z");
    let hidden_switch = derive_events(&[
        snapshot_record(
            &id,
            prev_at,
            Some("acct-old"),
            vec![auth_window(300, Some(80), Some(prev_reset), prev_at)],
        ),
        snapshot_record(
            &id,
            t("2026-06-01T10:30:00Z"),
            Some("acct-new"),
            vec![auth_window(
                300,
                None,
                Some(prev_reset),
                t("2026-06-01T10:30:00Z"),
            )],
        ),
        snapshot_record(
            &id,
            refill_at,
            None,
            vec![auth_window(300, Some(10), Some(prev_reset), refill_at)],
        ),
    ]);
    assert!(
        hidden_switch.is_empty(),
        "account_id change behind a skipped snapshot must break derivation: {hidden_switch:?}"
    );

    let twin_prev = vec![auth_window(300, Some(80), Some(prev_reset), prev_at)];
    let twin_curr = vec![
        auth_window(300, Some(90), Some(prev_reset), refill_at),
        auth_window(300, Some(10), Some(prev_reset), refill_at),
    ];
    assert!(windows_differ(&twin_prev, prev_at, &twin_curr, refill_at));
    let twin_events = derive_events(&[
        snapshot_record(&id, prev_at, None, twin_prev),
        snapshot_record(&id, refill_at, None, twin_curr),
    ]);
    assert_eq!(
        twin_events,
        vec![QuotaEvent {
            kind: QuotaEventKind::Refill,
            at: refill_at,
            after: prev_at,
            identity: id.clone(),
            duration_mins: 300,
            cause: QuotaEventCause::External,
            request_id: None,
            early: false,
            percentage: Some(70),
        }],
        "duplicate same-duration unscoped windows must pick last-wins"
    );

    let unbracketed = derive_events(&[
        redeem_record(
            &id,
            redeem_at,
            "req-unbracketed",
            Some("reset"),
            true,
            vec![
                QuotaWindowReset {
                    duration_mins: Some(300),
                    resets_at: Some(t("2026-06-01T16:30:00Z")),
                },
                QuotaWindowReset {
                    duration_mins: Some(10_080),
                    resets_at: Some(t("2026-06-08T11:30:00Z")),
                },
            ],
        ),
        redeem_record(
            &id,
            t("2026-06-01T12:00:00Z"),
            "req-noop",
            Some("nothing_to_reset"),
            false,
            vec![QuotaWindowReset {
                duration_mins: Some(300),
                resets_at: None,
            }],
        ),
    ]);
    assert_eq!(
        unbracketed,
        vec![
            QuotaEvent {
                kind: QuotaEventKind::Reset,
                at: redeem_at,
                after: redeem_at,
                identity: id.clone(),
                duration_mins: 300,
                cause: QuotaEventCause::Redeem,
                request_id: Some("req-unbracketed".to_owned()),
                early: false,
                percentage: None,
            },
            QuotaEvent {
                kind: QuotaEventKind::Reset,
                at: redeem_at,
                after: redeem_at,
                identity: id.clone(),
                duration_mins: 10_080,
                cause: QuotaEventCause::Redeem,
                request_id: Some("req-unbracketed".to_owned()),
                early: false,
                percentage: None,
            },
        ],
        "unbracketed reset redeem must emit one reset per window_resets entry and non-reset must emit none"
    );
}

#[test]
fn maintain_removes_segment_ending_at_cutoff_and_keeps_next_day_and_future() {
    let (_dir, paths) = fixture();
    let now = ts("2026-06-01T00:00:00Z");
    let now_secs = now.as_second() as u64;
    let at_cutoff = paths.quota("2025-05-30".parse().unwrap());
    let next_day = paths.quota("2025-05-31".parse().unwrap());
    let future = paths.quota("2026-06-02".parse().unwrap());
    std::fs::create_dir_all(paths.quota_dir()).unwrap();
    for path in [&at_cutoff, &next_day, &future] {
        std::fs::write(path, b"{\"v\":1}\n").unwrap();
    }
    let hold = super::super::history::try_maintain(&paths)
        .unwrap()
        .unwrap();
    maintain(&hold, now_secs).unwrap();
    assert!(
        !at_cutoff.exists(),
        "segment ending exactly at the 366-day cutoff must be removed"
    );
    assert!(
        next_day.exists(),
        "segment on the day after the cutoff must stay"
    );
    assert!(future.exists(), "future-dated segment must stay");
}
