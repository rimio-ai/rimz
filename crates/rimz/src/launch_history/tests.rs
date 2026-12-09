use std::collections::BTreeSet;

use jiff::{Span, Timestamp};

use super::*;
use crate::agents::definition::PermissionMode;
use crate::config::tiers::ModelTier;
use crate::config::{CombinationFields, CombinationKey};

fn ts(raw: &str) -> Timestamp {
    raw.parse().expect("valid test timestamp")
}

fn key(profile: &str) -> CombinationKey {
    CombinationKey::for_profile(profile).expect("valid profile key")
}

#[test]
fn missing_record_reads_empty_and_newer_or_corrupt_or_unreadable_refuses_reads_and_writes() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");

    // Missing file reads empty cleanly without creating anything.
    let empty = view_under(home.path(), now, |_| true).unwrap();
    assert!(empty.pins.is_empty());
    assert!(empty.notices.is_empty());
    assert!(empty.recents.is_empty());
    assert!(!paths::launch_history_path_under(home.path()).exists());

    let record_path = paths::launch_history_path_under(home.path());
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();

    // Newer format version is rejected for both read and write, leaving file untouched.
    let newer_body = r#"{"version":2,"combinations":[{"future":true}]}"#;
    std::fs::write(&record_path, newer_body).unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Newer {
            found: 2,
            supported: 1,
            ..
        })
    ));
    assert!(matches!(
        record_under(home.path(), &key("coder"), LaunchOrigin::Shell, now),
        Err(LaunchHistoryErr::Newer {
            found: 2,
            supported: 1,
            ..
        })
    ));
    assert_eq!(std::fs::read_to_string(&record_path).unwrap(), newer_body);

    // Version 0 is invalid.
    let v0_body = r#"{"version":0,"combinations":[]}"#;
    std::fs::write(&record_path, v0_body).unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Invalid { .. })
    ));
    assert!(matches!(
        record_under(home.path(), &key("coder"), LaunchOrigin::Shell, now),
        Err(LaunchHistoryErr::Invalid { .. })
    ));

    // Corrupt JSON refuses reads and writes.
    std::fs::write(&record_path, "{broken json").unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Decode { .. })
    ));
    assert!(matches!(
        record_under(home.path(), &key("coder"), LaunchOrigin::Shell, now),
        Err(LaunchHistoryErr::Decode { .. })
    ));

    // Invalid combination key inside JSON refuses decode.
    std::fs::write(
        &record_path,
        r#"{"version":1,"combinations":[{"key":{"profile":"coder","model":"neon","tier":"senior","harness":null,"effort":null,"fast":null,"mode":null},"count":1,"by_origin":{"palette":1,"shell":0},"first_used":"2026-12-09T10:00:00Z","last_used":"2026-12-09T10:00:00Z","score":1.0,"score_at":"2026-12-09T10:00:00Z"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Decode { .. })
    ));

    // Negative score and duplicate keys are refused as invalid.
    std::fs::write(
        &record_path,
        r#"{"version":1,"combinations":[{"key":{"profile":"coder","model":null,"tier":null,"harness":null,"effort":null,"fast":null,"mode":null},"count":1,"by_origin":{"palette":1,"shell":0},"first_used":"2026-12-09T10:00:00Z","last_used":"2026-12-09T10:00:00Z","score":-1.0,"score_at":"2026-12-09T10:00:00Z"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Invalid { .. })
    ));

    std::fs::write(
        &record_path,
        r#"{"version":1,"combinations":[{"key":{"profile":"coder","model":null,"tier":null,"harness":null,"effort":null,"fast":null,"mode":null},"count":1,"by_origin":{"palette":1,"shell":0},"first_used":"2026-12-09T10:00:00Z","last_used":"2026-12-09T10:00:00Z","score":1.0,"score_at":"2026-12-09T10:00:00Z"},{"key":{"profile":"coder","model":null,"tier":null,"harness":null,"effort":null,"fast":null,"mode":null},"count":2,"by_origin":{"palette":0,"shell":2},"first_used":"2026-12-09T10:00:00Z","last_used":"2026-12-09T10:00:00Z","score":2.0,"score_at":"2026-12-09T10:00:00Z"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Invalid { .. })
    ));

    // Unreadable file (directory at record path — works as uid=0 too).
    std::fs::remove_file(&record_path).unwrap();
    std::fs::create_dir(&record_path).unwrap();
    assert!(matches!(
        view_under(home.path(), now, |_| true),
        Err(LaunchHistoryErr::Read { .. })
    ));
    assert!(matches!(
        record_under(home.path(), &key("coder"), LaunchOrigin::Palette, now),
        Err(LaunchHistoryErr::Read { .. })
    ));
}

#[test]
fn record_persists_round1_json_shape_without_prompt_path_or_argv() {
    let home = tempfile::tempdir().unwrap();
    let t1 = ts("2026-11-02T09:14:00Z");
    let t2 = ts("2026-12-09T10:02:00Z");
    let combo = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();

    record_under(home.path(), &combo, LaunchOrigin::Palette, t1).unwrap();
    record_under(home.path(), &combo, LaunchOrigin::Shell, t2).unwrap();

    let raw: serde_json::Value = serde_json::from_slice(
        &std::fs::read(paths::launch_history_path_under(home.path())).unwrap(),
    )
    .unwrap();
    let root_keys: BTreeSet<&str> = raw
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(root_keys, BTreeSet::from(["combinations", "version"]));
    assert_eq!(raw["version"], 1);

    let rows = raw["combinations"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row = rows[0].as_object().unwrap();
    let row_keys: BTreeSet<&str> = row.keys().map(String::as_str).collect();
    assert_eq!(
        row_keys,
        BTreeSet::from([
            "by_origin",
            "count",
            "first_used",
            "key",
            "last_used",
            "score",
            "score_at",
        ])
    );
    assert_eq!(
        row["key"],
        serde_json::json!({
            "profile": "brainstormer",
            "model": "neon",
            "tier": null,
            "harness": null,
            "effort": null,
            "fast": null,
            "mode": null
        })
    );
    assert_eq!(row["count"], 2);
    assert_eq!(
        row["by_origin"],
        serde_json::json!({"palette": 1, "shell": 1})
    );
    assert_eq!(row["first_used"], "2026-11-02T09:14:00Z");
    assert_eq!(row["last_used"], "2026-12-09T10:02:00Z");
    assert_eq!(row["score_at"], "2026-12-09T10:02:00Z");
}

#[test]
fn frecency_decays_with_seven_day_half_life_and_accumulates_origin_counts() {
    let home = tempfile::tempdir().unwrap();
    let day0 = ts("2026-11-01T00:00:00Z");
    let day7 = ts("2026-11-08T00:00:00Z");
    let day14 = ts("2026-11-15T00:00:00Z");
    let k = key("coder");

    record_under(home.path(), &k, LaunchOrigin::Palette, day0).unwrap();
    let v0 = view_under(home.path(), day0, |_| true).unwrap();
    assert!((v0.recents[0].stats.current_score - 1.0).abs() < 1e-12);

    // After exactly 7 days (one half-life), score decays to 0.5.
    let v7 = view_under(home.path(), day7, |_| true).unwrap();
    assert!((v7.recents[0].stats.current_score - 0.5).abs() < 1e-12);

    // Recording at day 7 adds 1.0 to the decayed 0.5 -> 1.5.
    record_under(home.path(), &k, LaunchOrigin::Shell, day7).unwrap();
    let v7_after = view_under(home.path(), day7, |_| true).unwrap();
    assert_eq!(v7_after.recents[0].stats.count, 2);
    assert_eq!(
        v7_after.recents[0].stats.by_origin,
        OriginCounts {
            palette: 1,
            shell: 1,
        }
    );
    assert_eq!(v7_after.recents[0].stats.first_used, day0);
    assert_eq!(v7_after.recents[0].stats.last_used, day7);
    assert!((v7_after.recents[0].stats.current_score - 1.5).abs() < 1e-12);

    // After another 7 days (day 14), 1.5 decays to 0.75.
    let v14 = view_under(home.path(), day14, |_| true).unwrap();
    assert!((v14.recents[0].stats.current_score - 0.75).abs() < 1e-12);

    // Backward clock skew (viewing before score_at) clamps decay to 1.0 (never amplifies).
    let earlier = ts("2026-11-07T00:00:00Z");
    let v_skew = view_under(home.path(), earlier, |_| true).unwrap();
    assert!((v_skew.recents[0].stats.current_score - 1.5).abs() < 1e-12);
}

#[test]
fn backward_clock_record_adds_decayed_weight_without_moving_score_at_back() {
    let home = tempfile::tempdir().unwrap();
    let t = ts("2026-11-15T00:00:00Z");
    let t_minus_14d = ts("2026-11-01T00:00:00Z");
    let t_plus_7d = ts("2026-11-22T00:00:00Z");
    let k = key("coder");

    // Four hits at T give score 4.0 at score_at = T.
    for _ in 0..4 {
        record_under(home.path(), &k, LaunchOrigin::Shell, t).unwrap();
    }
    let before = view_under(home.path(), t, |_| true).unwrap();
    assert!(
        (before.recents[0].stats.current_score - 4.0).abs() < 1e-12,
        "score before backward hit: {}",
        before.recents[0].stats.current_score
    );

    // A hit at T - 14d (two 7-day half-lives before T) adds 2^-2 = 0.25 without moving score_at.
    record_under(home.path(), &k, LaunchOrigin::Palette, t_minus_14d).unwrap();

    let at_t = view_under(home.path(), t, |_| true).unwrap();
    let stats = &at_t.recents[0].stats;
    assert!(
        (stats.current_score - 4.25).abs() < 1e-12,
        "score at T after T-14d hit: expected 4.25, got {}",
        stats.current_score
    );
    assert_eq!(stats.count, 5);
    assert_eq!(
        stats.by_origin,
        OriginCounts {
            palette: 1,
            shell: 4,
        }
    );
    assert_eq!(stats.first_used, t_minus_14d);
    assert_eq!(stats.last_used, t);

    // Verify score_at remained at T: 7 days later 4.25 decays by half to 2.125.
    let at_plus_7d = view_under(home.path(), t_plus_7d, |_| true).unwrap();
    assert!(
        (at_plus_7d.recents[0].stats.current_score - 2.125).abs() < 1e-12,
        "score at T+7d: expected 2.125, got {}",
        at_plus_7d.recents[0].stats.current_score
    );
    let raw: serde_json::Value = serde_json::from_slice(
        &std::fs::read(paths::launch_history_path_under(home.path())).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["combinations"][0]["score_at"], "2026-11-15T00:00:00Z");
}

#[test]
fn cap_200_evicts_lowest_current_score_ties_oldest_last_used_never_just_recorded() {
    let home = tempfile::tempdir().unwrap();
    let base = ts("2026-10-01T00:00:00Z");

    // Record 200 distinct combinations:
    // - item-000: recorded 1x at base (oldest last_used, lowest score)
    // - item-001: recorded 1x at base + 1h
    // - item-002..item-199: recorded 1x at base + 24h (all higher score than item-000/item-001)
    record_under(home.path(), &key("item-000"), LaunchOrigin::Shell, base).unwrap();
    let t_one_hour = base.checked_add(Span::new().hours(1)).unwrap();
    record_under(
        home.path(),
        &key("item-001"),
        LaunchOrigin::Shell,
        t_one_hour,
    )
    .unwrap();
    let t_day = base.checked_add(Span::new().hours(24)).unwrap();
    for idx in 2..200 {
        let k = key(&format!("item-{idx:03}"));
        record_under(home.path(), &k, LaunchOrigin::Palette, t_day).unwrap();
    }

    // Recording a 201st combination at t_day + 1h evicts item-000 (lowest decayed score).
    let t_new = t_day.checked_add(Span::new().hours(1)).unwrap();
    record_under(home.path(), &key("item-200"), LaunchOrigin::Palette, t_new).unwrap();
    let after_201 = view_under(home.path(), t_new, |_| true).unwrap();
    assert_eq!(after_201.recents.len(), 200);
    let names: BTreeSet<&str> = after_201
        .recents
        .iter()
        .map(|entry| entry.key.profile())
        .collect();
    assert!(
        !names.contains("item-000"),
        "lowest-score item-000 must evict"
    );
    assert!(
        names.contains("item-200"),
        "just-recorded item-200 must stay"
    );

    // Now test tie-breaking on equal current score: evict oldest last_used.
    let home_tie = tempfile::tempdir().unwrap();
    let t0 = ts("2026-10-01T00:00:00Z");
    let t7 = ts("2026-10-08T00:00:00Z");
    let t14 = ts("2026-10-15T00:00:00Z");
    let mut tie_rows = vec![
        // older-tie: score 2.0 at t0 -> at t14, score = 2.0 * 2^-2 = 0.5, last_used = t0
        CombinationRecord {
            key: key("older-tie"),
            count: 2,
            by_origin: OriginCounts {
                palette: 0,
                shell: 2,
            },
            first_used: t0,
            last_used: t0,
            score: 2.0,
            score_at: t0,
        },
        // newer-tie: score 1.0 at t7 -> at t14, score = 1.0 * 2^-1 = 0.5, last_used = t7
        CombinationRecord {
            key: key("newer-tie"),
            count: 1,
            by_origin: OriginCounts {
                palette: 0,
                shell: 1,
            },
            first_used: t7,
            last_used: t7,
            score: 1.0,
            score_at: t7,
        },
    ];
    for idx in 0..198 {
        tie_rows.push(CombinationRecord {
            key: key(&format!("hot-{idx:03}")),
            count: 10,
            by_origin: OriginCounts {
                palette: 10,
                shell: 0,
            },
            first_used: t14,
            last_used: t14,
            score: 10.0,
            score_at: t14,
        });
    }
    let tie_path = paths::launch_history_path_under(home_tie.path());
    std::fs::create_dir_all(tie_path.parent().unwrap()).unwrap();
    std::fs::write(
        &tie_path,
        serde_json::to_vec(&LaunchHistoryFile {
            version: FORMAT_VERSION,
            combinations: tie_rows,
        })
        .unwrap(),
    )
    .unwrap();
    // 201st entry at t14 has score 1.0 (> 0.5), evicting older-tie (same 0.5 score as newer-tie,
    // older last_used).
    record_under(home_tie.path(), &key("brand-new"), LaunchOrigin::Shell, t14).unwrap();
    let tie_view = view_under(home_tie.path(), t14, |_| true).unwrap();
    assert_eq!(tie_view.recents.len(), 200);
    let tie_names: BTreeSet<&str> = tie_view
        .recents
        .iter()
        .map(|entry| entry.key.profile())
        .collect();
    assert!(
        !tie_names.contains("older-tie"),
        "older last_used must lose tie"
    );
    assert!(
        tie_names.contains("newer-tie"),
        "newer last_used must survive tie"
    );
    assert!(tie_names.contains("brand-new"));

    // Never evict the combination just recorded even when every existing entry has a higher score.
    let home_hot = tempfile::tempdir().unwrap();
    let hot_rows: Vec<CombinationRecord> = (0..200)
        .map(|idx| {
            let at = t14.checked_add(Span::new().seconds(idx as i64)).unwrap();
            CombinationRecord {
                key: key(&format!("strong-{idx:03}")),
                count: 5,
                by_origin: OriginCounts {
                    palette: 5,
                    shell: 0,
                },
                first_used: at,
                last_used: at,
                score: 5.0,
                score_at: at,
            }
        })
        .collect();
    let hot_path = paths::launch_history_path_under(home_hot.path());
    std::fs::create_dir_all(hot_path.parent().unwrap()).unwrap();
    std::fs::write(
        &hot_path,
        serde_json::to_vec(&LaunchHistoryFile {
            version: FORMAT_VERSION,
            combinations: hot_rows,
        })
        .unwrap(),
    )
    .unwrap();
    let t_fresh = t14.checked_add(Span::new().seconds(500)).unwrap();
    record_under(
        home_hot.path(),
        &key("fresh-one"),
        LaunchOrigin::Shell,
        t_fresh,
    )
    .unwrap();
    let hot_view = view_under(home_hot.path(), t_fresh, |_| true).unwrap();
    assert_eq!(hot_view.recents.len(), 200);
    assert!(
        hot_view
            .recents
            .iter()
            .any(|r| r.key.profile() == "fresh-one"),
        "just-recorded entry must never be evicted even with lowest score"
    );
    assert!(
        !hot_view
            .recents
            .iter()
            .any(|r| r.key.profile() == "strong-000"),
        "weakest prior entry strong-000 should be evicted instead"
    );
}

#[test]
fn view_orders_pins_in_config_order_with_stats_and_ranks_unpinned_recents_with_tie_breakers() {
    let home = tempfile::tempdir().unwrap();
    let t0 = ts("2026-11-01T00:00:00Z");
    let t7 = ts("2026-11-08T00:00:00Z");
    let t14 = ts("2026-11-15T00:00:00Z");

    let pin_second = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("high".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let pin_first = key("coder");

    // Hand-written config with pin order [pin_second, pin_first, duplicate pin_second].
    std::fs::write(
        home.path().join("config.toml"),
        r#"
[[palette.pins]]
profile = "brainstormer"
model = "neon"
effort = "high"

[[palette.pins]]
profile = "coder"

[[palette.pins]]
profile = "brainstormer"
model = "neon"
effort = "high"
"#,
    )
    .unwrap();

    // Record pin_first (so it has stats), leave pin_second unrecorded (stats = None).
    record_under(home.path(), &pin_first, LaunchOrigin::Palette, t14).unwrap();
    record_under(home.path(), &pin_first, LaunchOrigin::Shell, t14).unwrap();

    // Unpinned recents testing every ranking tie-breaker at t14:
    // 1. top: score = 3.0 at t14
    let top = key("top");
    for _ in 0..3 {
        record_under(home.path(), &top, LaunchOrigin::Palette, t14).unwrap();
    }
    // 2. newer_half vs older_half: both score = 0.5 at t14, newer_half has newer last_used (t7 >
    //    t0).
    let newer_half = key("newer-half");
    let older_half = key("older-half");
    record_under(home.path(), &newer_half, LaunchOrigin::Shell, t7).unwrap();
    record_under(home.path(), &older_half, LaunchOrigin::Shell, t0).unwrap();
    record_under(home.path(), &older_half, LaunchOrigin::Shell, t0).unwrap();

    // 3. tie on score AND last_used, broken by count desc: Write two entries directly with exact
    //    equal score=1.0, score_at=t14, last_used=t14, count 5 vs 2. And two entries with exact
    //    equal score=1.0, score_at=t14, last_used=t14, count 1, broken by display_text asc ("alpha"
    //    < "zeta").
    let high_count = key("count-five");
    let low_count = key("count-two");
    let alpha = CombinationKey::new(CombinationFields {
        profile: "tie-disp".to_owned(),
        tier: Some(ModelTier::Junior),
        ..CombinationFields::default()
    })
    .unwrap();
    let zeta = CombinationKey::new(CombinationFields {
        profile: "tie-disp".to_owned(),
        tier: Some(ModelTier::Senior),
        ..CombinationFields::default()
    })
    .unwrap();
    record_under(home.path(), &zeta, LaunchOrigin::Shell, t14).unwrap();
    record_under(home.path(), &alpha, LaunchOrigin::Shell, t14).unwrap();

    // Inject count=5 and count=2 entries with identical score=1.0 at t14 to isolate the count
    // tie-breaker.
    let record_path = paths::launch_history_path_under(home.path());
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    let arr = doc["combinations"].as_array_mut().unwrap();
    arr.push(serde_json::json!({
        "key": serde_json::to_value(&low_count).unwrap(),
        "count": 2,
        "by_origin": { "palette": 1, "shell": 1 },
        "first_used": "2026-10-01T00:00:00Z",
        "last_used": "2026-11-15T00:00:00Z",
        "score": 1.0,
        "score_at": "2026-11-15T00:00:00Z"
    }));
    arr.push(serde_json::json!({
        "key": serde_json::to_value(&high_count).unwrap(),
        "count": 5,
        "by_origin": { "palette": 3, "shell": 2 },
        "first_used": "2026-10-01T00:00:00Z",
        "last_used": "2026-11-15T00:00:00Z",
        "score": 1.0,
        "score_at": "2026-11-15T00:00:00Z"
    }));
    std::fs::write(&record_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

    let v = view_under(home.path(), t14, |_| true).unwrap();
    assert!(v.notices.is_empty(), "{:?}", v.notices);

    // Pins appear in config order, deduplicated, with matching stats attached.
    assert_eq!(v.pins.len(), 2);
    assert_eq!(v.pins[0].key, pin_second);
    assert_eq!(v.pins[0].stats, None);
    assert_eq!(v.pins[1].key, pin_first);
    let coder_stats = v.pins[1].stats.as_ref().expect("coder stats attached");
    assert_eq!(coder_stats.count, 2);
    assert_eq!(
        coder_stats.by_origin,
        OriginCounts {
            palette: 1,
            shell: 1
        }
    );

    // Pinned keys are excluded from recents; recents follow score -> last_used -> count ->
    // display_text.
    let recent_order: Vec<String> = v
        .recents
        .iter()
        .map(|entry| entry.key.display_text())
        .collect();
    assert_eq!(
        recent_order,
        vec![
            "top",
            "count-five",
            "count-two",
            "tie-disp · junior",
            "tie-disp · senior",
            "newer-half",
            "older-half",
        ]
    );
}

#[test]
fn view_reports_structural_and_unknown_profile_notices_in_file_order_and_hides_without_deleting() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");

    std::fs::write(
        home.path().join("config.toml"),
        r#"
[[palette.pins]]
profile = "coder"

[[palette.pins]]
profile = "coder"
model = "neon"
tier = "senior"

[[palette.pins]]
profile = "brainstromer"

[[palette.pins]]
profile = "reviewer"
mode = "ask"
"#,
    )
    .unwrap();

    // Record both a known profile and a temporarily missing profile.
    record_under(home.path(), &key("pack-agent"), LaunchOrigin::Palette, now).unwrap();
    record_under(home.path(), &key("scout"), LaunchOrigin::Shell, now).unwrap();

    let v = view_under(home.path(), now, |name| {
        matches!(name, "coder" | "reviewer" | "scout")
    })
    .unwrap();

    let pin_profiles: Vec<&str> = v.pins.iter().map(|p| p.key.profile()).collect();
    assert_eq!(pin_profiles, vec!["coder", "reviewer"]);

    // Notices keep exact 1-based file indices in file order: pin 2 (structural), pin 3 (unknown
    // profile).
    assert_eq!(v.notices.len(), 2, "{:?}", v.notices);
    assert_eq!(v.notices[0].index, 2);
    assert!(
        v.notices[0].reason.contains("model") && v.notices[0].reason.contains("tier"),
        "{:?}",
        v.notices[0]
    );
    assert_eq!(v.notices[1].index, 3);
    assert_eq!(v.notices[1].reason, r#"no profile "brainstromer""#);

    // pack-agent is hidden while its profile is absent, NOT deleted from disk.
    let recent_profiles: Vec<&str> = v.recents.iter().map(|r| r.key.profile()).collect();
    assert_eq!(recent_profiles, vec!["scout"]);

    // When pack-agent returns, its history is still there.
    let v_restored = view_under(home.path(), now, |name| {
        matches!(name, "coder" | "reviewer" | "scout" | "pack-agent")
    })
    .unwrap();
    let restored_profiles: BTreeSet<&str> =
        v_restored.recents.iter().map(|r| r.key.profile()).collect();
    assert!(restored_profiles.contains("pack-agent"));
    assert!(restored_profiles.contains("scout"));
}

#[test]
fn pin_unpin_forget_contracts_and_noop_write_avoidance() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let combo = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("high".to_owned()),
        mode: Some(PermissionMode::Yolo),
        ..CombinationFields::default()
    })
    .unwrap();

    // Forget on empty state writes neither combinations.json nor config.toml.
    let empty_forget = forget_under(home.path(), &combo).unwrap();
    assert_eq!(
        empty_forget,
        ForgetOutcome {
            removed_record: false,
            removed_pin: false,
        }
    );
    assert!(!paths::launch_history_path_under(home.path()).exists());
    assert!(!home.path().join("config.toml").exists());

    // Record + pin -> visible as pin with stats.
    record_under(home.path(), &combo, LaunchOrigin::Palette, now).unwrap();
    assert!(pin_under(home.path(), &combo).unwrap());
    assert!(!pin_under(home.path(), &combo).unwrap());

    let v_pinned = view_under(home.path(), now, |_| true).unwrap();
    assert_eq!(v_pinned.pins.len(), 1);
    assert_eq!(v_pinned.pins[0].key, combo);
    assert_eq!(v_pinned.pins[0].stats.as_ref().unwrap().count, 1);
    assert!(v_pinned.recents.is_empty());

    // Unpin removes the pin while keeping the history record intact (now shows in recents).
    assert!(unpin_under(home.path(), &combo).unwrap());
    assert!(!unpin_under(home.path(), &combo).unwrap());
    let v_unpinned = view_under(home.path(), now, |_| true).unwrap();
    assert!(v_unpinned.pins.is_empty());
    assert_eq!(v_unpinned.recents.len(), 1);
    assert_eq!(v_unpinned.recents[0].key, combo);
    assert_eq!(v_unpinned.recents[0].stats.count, 1);

    // Forget on unpinned key deletes its record.
    let unpinned_forget = forget_under(home.path(), &combo).unwrap();
    assert_eq!(
        unpinned_forget,
        ForgetOutcome {
            removed_record: true,
            removed_pin: false,
        }
    );
    let v_gone = view_under(home.path(), now, |_| true).unwrap();
    assert!(v_gone.recents.is_empty());

    // Forget on a pinned key removes both the pin and the record.
    record_under(home.path(), &combo, LaunchOrigin::Shell, now).unwrap();
    assert!(pin_under(home.path(), &combo).unwrap());
    let pinned_forget = forget_under(home.path(), &combo).unwrap();
    assert_eq!(
        pinned_forget,
        ForgetOutcome {
            removed_record: true,
            removed_pin: true,
        }
    );
    let v_after = view_under(home.path(), now, |_| true).unwrap();
    assert!(v_after.pins.is_empty());
    assert!(v_after.recents.is_empty());

    // Forget on a pinned key that has no record removes the pin without creating combinations.json.
    let pin_only = key("only-pinned");
    assert!(pin_under(home.path(), &pin_only).unwrap());
    let record_bytes_before = std::fs::read(paths::launch_history_path_under(home.path())).unwrap();
    let pin_only_forget = forget_under(home.path(), &pin_only).unwrap();
    assert_eq!(
        pin_only_forget,
        ForgetOutcome {
            removed_record: false,
            removed_pin: true,
        }
    );
    assert_eq!(
        std::fs::read(paths::launch_history_path_under(home.path())).unwrap(),
        record_bytes_before
    );

    // Forget refuses when combinations.json is newer/corrupt and leaves pins intact.
    assert!(pin_under(home.path(), &combo).unwrap());
    std::fs::write(
        paths::launch_history_path_under(home.path()),
        r#"{"version":99,"combinations":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        forget_under(home.path(), &combo),
        Err(LaunchHistoryErr::Newer { found: 99, .. })
    ));
    let pins_after =
        crate::config::MachineConfig::load_palette_from(&home.path().join("config.toml"));
    assert_eq!(pins_after.pins(), &[combo]);
}

#[test]
fn pin_written_and_read_via_view_in_same_process_is_immediately_visible() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let coder = key("coder");

    // Pre-create config.toml and warm CORE_MEMO via view_under.
    std::fs::write(home.path().join("config.toml"), "[sidebar]\n").unwrap();
    assert!(
        view_under(home.path(), now, |_| true)
            .unwrap()
            .pins
            .is_empty()
    );

    // Immediately pin and read back via view_under within the 2s memo TTL.
    assert!(pin_under(home.path(), &coder).unwrap());
    let after_pin = view_under(home.path(), now, |_| true).unwrap();
    assert_eq!(after_pin.pins.len(), 1);
    assert_eq!(after_pin.pins[0].key, coder);

    // Immediately unpin and read back via view_under.
    assert!(unpin_under(home.path(), &coder).unwrap());
    let after_unpin = view_under(home.path(), now, |_| true).unwrap();
    assert!(after_unpin.pins.is_empty());
}

#[test]
fn concurrent_records_serialize_under_lock_without_lost_updates() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let workers = 8usize;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for idx in 0..workers {
        let home_path = home.path().to_path_buf();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let shared = key("shared");
            let unique = key(&format!("worker-{idx}"));
            let origin = if idx % 2 == 0 {
                LaunchOrigin::Palette
            } else {
                LaunchOrigin::Shell
            };
            barrier.wait();
            record_under(&home_path, &shared, origin, now).unwrap();
            record_under(&home_path, &unique, origin, now).unwrap();
        }));
    }
    for handle in handles {
        handle.join().expect("worker joined");
    }

    let v = view_under(home.path(), now, |_| true).unwrap();
    assert_eq!(v.recents.len(), workers + 1);
    let shared = v
        .recents
        .iter()
        .find(|entry| entry.key.profile() == "shared")
        .expect("shared entry");
    assert_eq!(shared.stats.count, workers as u64);
    assert_eq!(
        shared.stats.by_origin,
        OriginCounts {
            palette: (workers / 2) as u64,
            shell: (workers / 2) as u64,
        }
    );
}

#[test]
fn origin_from_env_value_recognizes_palette_marker_only_when_set_to_one() {
    use std::ffi::OsStr;

    assert_eq!(
        origin_from_env_value(Some(OsStr::new("1"))),
        LaunchOrigin::Palette
    );
    for raw in [None, Some(""), Some("0"), Some("true"), Some("palette")] {
        assert_eq!(
            origin_from_env_value(raw.map(OsStr::new)),
            LaunchOrigin::Shell,
            "{raw:?}"
        );
    }
}

#[test]
fn alias_harness_pin_joins_canonical_record_stats_and_forget_removes_both() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");

    std::fs::write(
        home.path().join("config.toml"),
        "[[palette.pins]]\nprofile = \"coder\"\nmodel = \"neon\"\nharness = \"agy\"\n",
    )
    .unwrap();

    let canonical = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        model: Some("neon".to_owned()),
        harness: Some("antigravity".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    record_under(home.path(), &canonical, LaunchOrigin::Shell, now).unwrap();

    let v = view_under(home.path(), now, |_| true).unwrap();
    assert!(v.notices.is_empty(), "unexpected notices: {:?}", v.notices);
    assert_eq!(v.pins.len(), 1, "pins: {:?}", v.pins);
    assert_eq!(v.pins[0].key, canonical);
    let stats = v.pins[0]
        .stats
        .as_ref()
        .expect("alias pin must carry canonical record stats");
    assert_eq!(stats.count, 1);
    assert_eq!(
        stats.by_origin,
        OriginCounts {
            palette: 0,
            shell: 1,
        }
    );
    assert!(
        v.recents.is_empty(),
        "pinned alias combination must not duplicate in recents: {:?}",
        v.recents
    );

    // Pinning the canonical key while the alias row is present is a no-op.
    assert!(
        !pin_under(home.path(), &canonical).unwrap(),
        "append_pin must deduplicate against existing alias pin row"
    );

    // Forgetting the pin removes both the canonical record and the alias pin row.
    let outcome = forget_under(home.path(), &v.pins[0].key).unwrap();
    assert_eq!(
        outcome,
        ForgetOutcome {
            removed_record: true,
            removed_pin: true,
        }
    );
    let after = view_under(home.path(), now, |_| true).unwrap();
    assert!(after.pins.is_empty(), "pins after forget: {:?}", after.pins);
    assert!(
        after.recents.is_empty(),
        "recents after forget: {:?}",
        after.recents
    );
}

#[test]
fn record_gives_up_after_one_second_on_a_held_lock() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let lock_path = paths::launch_history_lock_under(home.path());

    // Hold combinations.lock in another thread for up to 4 s (or until signaled).
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let holder_lock = lock_path.clone();
    let holder = std::thread::spawn(move || {
        let guard = crate::disk::lock::WorkspaceLock::acquire(&holder_lock).unwrap();
        ready_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(4));
        drop(guard);
    });
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let started = Instant::now();
    let err = record_under(home.path(), &key("coder"), LaunchOrigin::Shell, now);
    let elapsed = started.elapsed();
    let _ = release_tx.send(());
    holder.join().unwrap();

    assert!(
        matches!(
            &err,
            Err(LaunchHistoryErr::Lock {
                source: crate::disk::lock::LockErr::Timeout { waited, .. },
                ..
            }) if *waited >= Duration::from_secs(1)
        ),
        "expected >=1s lock timeout, got {err:?} after {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "record_under must time out near 1 s rather than waiting for holder: {elapsed:?}"
    );
    assert!(
        !paths::launch_history_path_under(home.path()).exists(),
        "timed-out record must not write combinations.json"
    );

    // A brief lock hold still lets record_under succeed after retrying.
    let (brief_ready_tx, brief_ready_rx) = mpsc::channel();
    let brief_holder = std::thread::spawn(move || {
        let guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        brief_ready_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        drop(guard);
    });
    brief_ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    record_under(home.path(), &key("coder"), LaunchOrigin::Shell, now).unwrap();
    brief_holder.join().unwrap();
}

#[test]
fn existing_record_with_unregistered_harness_still_loads() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let record_path = paths::launch_history_path_under(home.path());
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    std::fs::write(
        &record_path,
        r#"{"version":1,"combinations":[{"key":{"profile":"coder","model":"neon","tier":null,"harness":"removed-plugin","effort":null,"fast":null,"mode":null},"count":2,"by_origin":{"palette":1,"shell":1},"first_used":"2026-12-09T09:00:00Z","last_used":"2026-12-09T10:00:00Z","score":2.0,"score_at":"2026-12-09T10:00:00Z"}]}"#,
    )
    .unwrap();

    let v = view_under(home.path(), now, |_| true).expect(
        "historical row with an uninstalled plugin harness must not fail combinations.json",
    );
    assert_eq!(v.recents.len(), 1);
    assert_eq!(v.recents[0].key.harness(), Some("removed-plugin"));
    assert_eq!(v.recents[0].stats.count, 2);
}
