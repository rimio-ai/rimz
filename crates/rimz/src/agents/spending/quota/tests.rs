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

    // Absent directory under accounts/ still relativizes cleanly via lexical fallback.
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
    assert_eq!(id.home, PathBuf::from("codex/spare"));

    // External home outside accounts/ stays absolute, and sub-provider scope formats as provider/variant.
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
    assert_eq!(id.home, std::fs::canonicalize(&external).unwrap());
    assert_eq!(id.scope.as_deref(), Some("anthropic/oauth"));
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

    // First reading writes.
    assert!(write(
        t0,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(20), Some(reset), t0)],
    ));
    // Identical reading inside the hour (with newer observed_at, changed plan/account_id,
    // and reset drift within 60 s) writes nothing.
    let t1 = t0 + SignedDuration::from_mins(15);
    assert!(!write(
        t1,
        Some("max_5x"),
        Some("acct-2"),
        vec![auth_window(
            300,
            Some(20),
            Some(reset + SignedDuration::from_secs(60)),
            t1,
        )],
    ));
    // Older reading is skipped.
    let older = t0 - SignedDuration::from_mins(5);
    assert!(!write(
        older,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(99), Some(reset), older)],
    ));
    // Same reading an hour later writes an hourly anchor.
    let t2 = t0 + SignedDuration::from_hours(1);
    assert!(write(
        t2,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(20), Some(reset), t2)],
    ));

    // Each tracked difference writes:
    // 1. used_percentage change
    let t3 = t2 + SignedDuration::from_mins(1);
    assert!(write(
        t3,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(21), Some(reset), t3)],
    ));
    // 2. started window reset drift > 60 s
    let t4 = t3 + SignedDuration::from_mins(1);
    let moved_reset = reset + SignedDuration::from_secs(61);
    assert!(write(
        t4,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(21), Some(moved_reset), t4)],
    ));
    // 3. amount used / limit
    let t5 = t4 + SignedDuration::from_mins(1);
    let mut with_amount = auth_window(300, Some(21), Some(moved_reset), t5);
    with_amount.amount = Some(WindowAmount {
        used: 5,
        limit: 100,
    });
    assert!(write(
        t5,
        Some("pro"),
        Some("acct-1"),
        vec![with_amount.clone()]
    ));
    let t5b = t5 + SignedDuration::from_mins(1);
    let mut changed_limit = auth_window(300, Some(21), Some(moved_reset), t5b);
    changed_limit.amount = Some(WindowAmount {
        used: 5,
        limit: 200,
    });
    assert!(write(
        t5b,
        Some("pro"),
        Some("acct-1"),
        vec![changed_limit.clone()]
    ));
    // 4. lifted flag
    let t6 = t5b + SignedDuration::from_mins(1);
    let mut lifted = changed_limit;
    lifted.observed_at = Some(t6);
    lifted.lifted = true;
    assert!(write(t6, Some("pro"), Some("acct-1"), vec![lifted.clone()]));
    // 5. set of window keys
    let t7 = t6 + SignedDuration::from_mins(1);
    let mut scoped = auth_window(300, Some(10), Some(moved_reset), t7);
    scoped.scope = Some(RateLimitWindowScope {
        id: "sonnet".to_owned(),
        label: "Sonnet".to_owned(),
    });
    assert!(write(t7, Some("pro"), Some("acct-1"), vec![lifted, scoped]));
    // 6. started <-> not-started transition, and not-started sliding reset is no difference
    let t8 = t7 + SignedDuration::from_mins(1);
    let ready_reset_1 = t8 + SignedDuration::from_hours(5);
    assert!(write(
        t8,
        Some("pro"),
        Some("acct-1"),
        vec![auth_window(300, Some(0), Some(ready_reset_1), t8)],
    ));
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

    // Torn tail without newline is separated cleanly on the next append.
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
    assert_eq!(decoded.len(), 11);
    assert_eq!(decoded.last().unwrap().at(), t11);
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
