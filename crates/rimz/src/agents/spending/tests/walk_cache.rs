use super::*;

#[test]
fn claude_rewrites_preserve_counted_spend() {
    claude_rewrite_preserves_counted_spend("rename");
}

#[test]
fn claude_shrink_preserves_counted_spend() {
    claude_rewrite_preserves_counted_spend("shrink");
}

#[test]
fn claude_tombstone_preserves_counted_spend() {
    claude_rewrite_preserves_counted_spend("in-place");
}

fn claude_rewrite_preserves_counted_spend(mode: &str) {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let old = claude_line(&today, 1.0, "old", "old");
    let kept = claude_line(&today, 2.0, "kept", "kept");
    let new = claude_line(&today, 4.0, "new-longer-id", "new-longer-id");
    let file = write_jsonl(dir.path(), "chat.jsonl", &[&old, &kept]);
    let mut cache = SpendingDiskCache::default();
    assert_eq!(
        compute_total(std::slice::from_ref(&file), &mut cache)
            .headline
            .usd,
        3.0
    );
    if mode == "in-place" {
        write_jsonl(dir.path(), "chat.jsonl", &[&kept, &new]);
    } else {
        let replacement = write_jsonl(dir.path(), "replacement.jsonl", &[&kept]);
        std::fs::rename(replacement, &file).unwrap();
        if mode == "rename" {
            append_line(&file, &new);
        }
    }
    let expected = if mode == "shrink" { 3.0 } else { 7.0 };
    assert_eq!(
        compute_total(std::slice::from_ref(&file), &mut cache)
            .headline
            .usd,
        expected,
        "{mode}"
    );
    assert_eq!(compute_total(&[file], &mut cache).headline.usd, expected);
}

#[test]
fn claude_legacy_growth_becomes_anchored() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let file = write_jsonl(
        dir.path(),
        "chat.jsonl",
        &[&claude_line(&today, 1.0, "old", "old")],
    );
    let mut cache = SpendingDiskCache::default();
    compute_total(std::slice::from_ref(&file), &mut cache);
    let key = file.to_string_lossy().into_owned();
    let cursor = &mut cache.files.get_mut(&key).unwrap().cursor;
    let mut legacy = serde_json::to_value(&*cursor).unwrap();
    legacy.as_object_mut().unwrap().remove("a");
    *cursor = serde_json::from_value(legacy).unwrap();
    let len = std::fs::metadata(&file).unwrap().len() as usize;
    std::fs::write(&file, vec![b' '; len]).unwrap();
    append_line(&file, &claude_line(&today, 2.0, "new", "new"));
    assert_eq!(compute_total(&[file], &mut cache).headline.usd, 3.0);
    assert!(
        serde_json::to_value(&cache.files[&key].cursor)
            .unwrap()
            .get("a")
            .is_some()
    );
}

#[test]
fn claude_rewrite_retains_rollups_and_unknowns_without_replaying_old_rows() {
    let dir = TempDir::new().unwrap();
    let old = claude_line_ago(10 * 86_400, 1.0, "old", "old");
    let kept = claude_line_ago(0, 2.0, "kept", "kept");
    let file = write_jsonl(dir.path(), "chat.jsonl", &[&old, &kept]);
    let mut cache = SpendingDiskCache::default();
    compute_total(std::slice::from_ref(&file), &mut cache);
    let key = file.to_string_lossy().into_owned();
    let prior = cache.files[&key].entries.clone();
    assert!(prior.iter().any(|entry| entry.rolled));
    cache
        .files
        .get_mut(&key)
        .unwrap()
        .unknown_models
        .insert("missing-model".into(), NOW_SECS);
    let new_old = claude_line_ago(10 * 86_400, 8.0, "unseen-old", "unseen-old");
    let new = claude_line_ago(0, 4.0, "new", "new");
    write_jsonl(dir.path(), "chat.jsonl", &[&kept, &old, &new_old, &new]);
    compute_total(&[file], &mut cache);
    let entry = &cache.files[&key];
    assert_eq!(
        entry
            .entries
            .iter()
            .map(|entry| entry.cost_usd)
            .sum::<f64>(),
        7.0
    );
    assert!(prior.iter().all(|row| entry.entries.contains(row)));
    assert_eq!(entry.unknown_models.get("missing-model"), Some(&NOW_SECS));
}

#[test]
fn spending_discovery_override_reaches_worker_and_restores_prior() {
    let file = PathBuf::from("/fixture/claude.jsonl");
    let _discovery = override_discovered_spending_files_for_test(vec![spending_file(
        claude_adapter(),
        file.clone(),
    )]);
    let discovered = std::thread::scope(|scope| {
        scope
            .spawn(|| SpendingWalker::new().discover_spending_files(NOW_SECS))
            .join()
            .unwrap()
    });
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].path, file);
    {
        let _empty = override_discovered_spending_files_for_test(Vec::new());
        assert!(
            SpendingWalker::new()
                .discover_spending_files(NOW_SECS)
                .is_empty()
        );
    }
    assert_eq!(
        SpendingWalker::new().discover_spending_files(NOW_SECS)[0].path,
        file
    );
}

#[test]
fn cache_hit_skips_io_and_version_gate_discards_old_entries() {
    assert_eq!(SPENDING_CACHE_VERSION, 41);
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let file = write_jsonl(
        dir.path(),
        "chat.jsonl",
        &[&claude_line(&today, 0.5, "msg-1", "req-1")],
    );

    let mut cache = SpendingDiskCache::default();
    let first = compute_total(std::slice::from_ref(&file), &mut cache);
    assert_eq!(first.headline.tokens, 15);
    assert!(cache.dirty);

    cache.dirty = false;
    let second = compute_total(&[file], &mut cache);
    assert_eq!(second.headline.usd, first.headline.usd);
    assert!(!cache.dirty, "unchanged files should be served from cache");

    let path = dir.path().join("spending.json");
    let stale = SpendingDiskCache {
        version: 40,
        files: HashMap::from([(
            "/old/chat.jsonl".to_string(),
            FileCacheEntry {
                stat: crate::agents::TranscriptStat {
                    mtime_secs: 123,
                    ..crate::agents::TranscriptStat::default()
                },
                cursor: SpendCursor::default(),
                origin_path: None,
                entries: vec![CachedEntry {
                    ts_secs: NOW_SECS,
                    cost_usd: 9.0,
                    input: 0,
                    output: 0,
                    cache_write: 0,
                    cache_read: 0,
                    tool_calls: Default::default(),
                    message_id: Some("msg-old".into()),
                    request_id: Some("req-old".into()),
                    dedup_key: None,
                    thread_id: None,
                    is_sidechain: false,
                    has_speed: false,
                    fast: false,
                    model: None,
                    rolled: false,
                    timing: None,
                }],
                unknown_models: BTreeMap::new(),
            },
        )]),
        ..Default::default()
    };
    write_spending_cache(&path, &stale);

    let healed = read_spending_cache(&path);
    assert_eq!(healed.version, SPENDING_CACHE_VERSION);
    assert!(healed.files.is_empty());
}

#[test]
fn transient_file_stat_failure_preserves_the_cached_parse() {
    let dir = TempDir::new().unwrap();
    let file = write_jsonl(
        dir.path(),
        "chat.jsonl",
        &[&claude_line(&utc_date(NOW_SECS), 0.5, "msg-1", "req-1")],
    );
    let files = vec![spending_file(claude_adapter(), file.clone())];
    let cache_path = dir.path().join("spending.json");
    let mut walker = SpendingWalker::new();
    let first = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );

    std::fs::rename(&file, dir.path().join("parked.jsonl")).unwrap();
    let retry = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(retry.spending, first.spending);
    assert_eq!(retry.stats.parse_jobs, 0);
}

#[test]
fn spending_walk_threads_user_inputs_into_session_headline() {
    let dir = TempDir::new().unwrap();
    let file = write_jsonl(
        dir.path(),
        "session.jsonl",
        &[&claude_line_ts(
            &iso_at(NOW_SECS),
            1.0,
            "msg-session",
            "req-session",
        )],
    );
    let files = [spending_file(claude_adapter(), file)];
    let prices = PriceBook::default();
    let origin_overrides = HashMap::new();
    let user_inputs = [user_input::UserInputRecord {
        at: jiff::Timestamp::from_second(NOW_SECS as i64).unwrap(),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        origin: None,
    }];
    let spec = HeadlineSpec::default();
    let mut req = WalkRequest {
        history: &crate::disk::paths::SpendingHistoryPaths::under(dir.path()),
        files: &files,
        prices: &prices,
        now_secs: NOW_SECS,
        origin_overrides: &origin_overrides,
        user_inputs: &user_inputs,
        scope: None,
        spec: &spec,
    };
    let mut walker = SpendingWalker::new();
    let cache_path = dir.path().join("spending.json");

    let included = walker.walk_local(&cache_path, &req, &mut SilentWalk);
    req.user_inputs = &[];
    let empty = walker.walk_local(&cache_path, &req, &mut SilentWalk);

    assert!((included.spending.total.headline.usd - 1.0).abs() < 1e-9);
    assert_eq!(empty.spending.total.headline, SpendWindow::default());
    assert_eq!(empty.stats.dedup_passes, 0);
}

#[test]
fn spending_walker_retains_only_winner_locations() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let padding = "x".repeat(32 * 1024);
    let first = claude_line(&today, 1.0, "msg-a", "req-a").replace(
        "{\"timestamp\"",
        &format!("{{\"unused\":\"{padding}\",\"timestamp\""),
    );
    let second = claude_line(&today, 2.0, "msg-b", "req-b").replace(
        "{\"timestamp\"",
        &format!("{{\"unused\":\"{padding}\",\"timestamp\""),
    );
    let file = write_jsonl(dir.path(), "large.jsonl", &[&first, &second]);
    let files = vec![spending_file(claude_adapter(), file)];
    let cache_path = dir.path().join("spending.json");
    let mut walker = SpendingWalker::new();

    let cold = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    let memo = walker.memo.as_ref().expect("dedup memo");
    assert_eq!(
        memo.rows.winners.as_ref(),
        &[
            aggregate::CountedLocation {
                file_index: 0,
                entry_index: 0,
            },
            aggregate::CountedLocation {
                file_index: 0,
                entry_index: 1,
            },
        ]
    );
    assert_eq!(
        std::mem::size_of_val(memo.rows.winners.as_ref()),
        2 * std::mem::size_of::<aggregate::CountedLocation>()
    );

    let warm = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + 1,
        &mut SilentWalk
    );
    assert_eq!(warm.spending, cold.spending);
    assert_eq!(warm.stats.dedup_passes, 0);
}

#[test]
fn file_change_cache_paths_parse_suffix_or_reparse_cold() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);

    let suffix_file = write_jsonl(
        dir.path(),
        "suffix.jsonl",
        &[&claude_line(&today, 1.0, "msg-1", "req-1").replace(
            "{\"timestamp\"",
            &format!("{{\"unused\":\"{}\",\"timestamp\"", "x".repeat(8192)),
        )],
    );
    let mut cache = SpendingDiskCache::default();
    let first = compute_spending(
        &[spending_file(claude_adapter(), suffix_file.clone())],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    assert!((first.total.headline.usd - 1.0).abs() < 1e-9);
    let prefix_len = std::fs::metadata(&suffix_file).unwrap().len() as usize;
    {
        use std::io::{Seek as _, SeekFrom};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&suffix_file)
            .unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&vec![b'x'; prefix_len - 4096]).unwrap();
    }
    append_line(&suffix_file, &claude_line(&today, 0.25, "msg-2", "req-2"));
    let suffix = compute_spending(
        &[spending_file(claude_adapter(), suffix_file)],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    assert!((suffix.total.headline.usd - 1.25).abs() < 1e-9);

    let line_a = claude_line(&today, 1.0, "msg-a", "req-a");
    let line_b = claude_line(&today, 0.5, "msg-b", "req-b");
    let truncated_file = write_jsonl(dir.path(), "truncated.jsonl", &[&line_a, &line_b]);
    let mut cache = SpendingDiskCache::default();
    compute_spending(
        &[spending_file(claude_adapter(), truncated_file.clone())],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    write_jsonl(dir.path(), "truncated.jsonl", &[&line_a]);
    let truncated = compute_spending(
        &[spending_file(claude_adapter(), truncated_file)],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    assert!((truncated.total.headline.usd - 1.5).abs() < 1e-9);

    let rewrite_file = write_jsonl(
        dir.path(),
        "rewrite.jsonl",
        &[&claude_line(&today, 1.0, "msg-r", "req-r")],
    );
    set_file_mtime_nanos(&rewrite_file, NOW_SECS, 100);
    let mut cache = SpendingDiskCache::default();
    compute_spending(
        &[spending_file(claude_adapter(), rewrite_file.clone())],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    let warmed_stat = cache.files[&rewrite_file.to_string_lossy().into_owned()].stat;
    write_jsonl(
        dir.path(),
        "rewrite.jsonl",
        &[&claude_line(&today, 3.0, "msg-s", "req-s")],
    );
    set_file_mtime_nanos(&rewrite_file, NOW_SECS, 200);
    let rewritten_stat = crate::agents::TranscriptStat::from_path(&rewrite_file).unwrap();
    assert_eq!(warmed_stat.mtime_secs, rewritten_stat.mtime_secs);
    assert_eq!(warmed_stat.mtime_nanos, 100);
    assert_eq!(rewritten_stat.mtime_secs, i64::try_from(NOW_SECS).unwrap());
    assert_eq!(rewritten_stat.mtime_nanos, 200);
    assert_eq!(warmed_stat.len, rewritten_stat.len);
    let rewritten = compute_spending(
        &[spending_file(claude_adapter(), rewrite_file)],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    assert!(
        (rewritten.total.headline.usd - 4.0).abs() < 1e-9,
        "nanosecond-aware stat gate must re-parse and merge msg-r with msg-s"
    );
}

#[test]
fn opencode_wal_commit_refreshes_spending() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("opencode.db");
    let connection = crate::testkit::opencode::OpenCodeDb::new(&path, true, false);
    let initial = r#"{"cost":1.25,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#;
    let updated = r#"{"cost":9.75,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#;
    assert_eq!(initial.len(), updated.len());
    connection.message("msg", "ses", "assistant", 1_750_000_000_000, initial);

    let files = [spending_file(opencode_adapter(), path.clone())];
    let mut cache = SpendingDiskCache::default();
    let warmed = compute_spending(&files, &mut cache, &PriceBook::default(), NOW_SECS);
    assert!((warmed.total.headline.usd - 1.25).abs() < 1e-9);
    let main_before = crate::agents::TranscriptStat::from_path(&path).unwrap();
    let logical_before = opencode_adapter().transcript_stat(&path).unwrap();
    assert!(logical_before.companion.is_some());

    connection.update_message("msg", 1_750_000_000_000, updated);

    let main_after = crate::agents::TranscriptStat::from_path(&path).unwrap();
    let logical_after = opencode_adapter().transcript_stat(&path).unwrap();
    assert_eq!(main_after, main_before, "the commit stayed in the held WAL");
    assert_ne!(
        logical_after.companion, logical_before.companion,
        "the WAL identity records the equal-length commit"
    );

    let refreshed = compute_spending(&files, &mut cache, &PriceBook::default(), NOW_SECS);
    assert!((refreshed.total.headline.usd - 9.75).abs() < 1e-9);
    assert_eq!(
        cache.files[&path.to_string_lossy().into_owned()]
            .entries
            .len(),
        1,
        "the authoritative table fold replaces rather than double-counts"
    );
}

#[test]
fn opencode_unknowns_heal_from_scoped_or_bare_rows_on_an_unchanged_database() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("opencode.db");
    let db = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
    db.message("msg", "ses", "assistant", 1_750_000_000_000,
        r#"{"cost":0,"model":{"id":"hy4","providerID":"opencode-go"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#);
    let files = [spending_file(opencode_adapter(), path.clone())];
    let key = path.to_string_lossy().into_owned();
    let mut actual = Vec::new();
    for model in ["opencode_go/hy4", "hy4"] {
        let mut cache = SpendingDiskCache::default();
        let empty = PriceBook::from_litellm_json("{}");
        let initial = compute_spending(&files, &mut cache, &empty, NOW_SECS);
        assert_eq!(initial.total.headline.usd, 0.0);
        assert_eq!(initial.total.headline.tokens, 15);
        let stat = cache.files[&key].stat;
        let prices = PriceBook::from_litellm_json(
            &serde_json::json!({model: {
                "input_cost_per_token": 1.0, "output_cost_per_token": 2.0
            }})
            .to_string(),
        );
        let heals =
            super::super::refresh::has_healed_unknown(&cache.files[&key], &prices, NOW_SECS);
        let healed = compute_spending(&files, &mut cache, &prices, NOW_SECS);
        assert_eq!(cache.files[&key].stat, stat);
        actual.push((
            heals,
            healed.total.headline.usd,
            cache.files[&key].unknown_models.is_empty(),
        ));
    }
    assert_eq!(actual, [(true, 20.0, true), (true, 20.0, true)]);
}

#[test]
fn cold_parse_skip_ignores_new_files_outside_widest_window() {
    assert!(!cold_parse_out_of_window(
        1_000,
        1_000 + WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS
    ));
    assert!(cold_parse_out_of_window(
        1_000,
        1_001 + WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS
    ));

    let dir = TempDir::new().unwrap();
    let file = write_jsonl(dir.path(), "old.jsonl", &[]);
    let mtime = crate::agents::TranscriptStat::from_path(&file)
        .unwrap()
        .newest_mtime_secs();
    std::fs::write(
        &file,
        format!("{}\n", claude_line_ts(&iso_at(mtime), 1.0, "old", "old")),
    )
    .unwrap();
    let mtime = crate::agents::TranscriptStat::from_path(&file)
        .unwrap()
        .newest_mtime_secs();
    let files = vec![spending_file(claude_adapter(), file.clone())];
    let mut cache = SpendingDiskCache::default();

    let skipped = compute_spending(
        &files,
        &mut cache,
        &PriceBook::default(),
        mtime + WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS + 1,
    );

    assert_eq!(skipped.total.year.usd, 0.0);
    assert!(
        !cache
            .files
            .contains_key(&file.to_string_lossy().into_owned())
    );
    assert!(!cache.dirty);

    let fresh_file = write_jsonl(
        dir.path(),
        "fresh.jsonl",
        &[&claude_line_ts(&iso_at(mtime), 1.0, "fresh", "fresh")],
    );
    let mut fresh_cache = SpendingDiskCache::default();
    let parsed = compute_spending(
        &[spending_file(claude_adapter(), fresh_file)],
        &mut fresh_cache,
        &PriceBook::default(),
        mtime + 60,
    );

    assert!((parsed.total.year.usd - 1.0).abs() < 1e-9);
}

#[test]
fn unknown_model_chase_filters_sentinels_and_stale_records() {
    assert!(!is_priceable_model_name("<synthetic>"));
    assert!(!is_priceable_model_name("   "));
    assert!(is_priceable_model_name("claude-new"));

    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let model = "new-claude-pricing-test-model";
    let file = write_jsonl(
        dir.path(),
        "chat.jsonl",
        &[&format!(
            r#"{{"timestamp":"{today}T15:00:00.000Z","requestId":"req-1","message":{{"id":"msg-1","model":"{model}","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#
        )],
    );
    let mut cache = SpendingDiskCache::default();
    let spending = compute_spending(
        &[spending_file(claude_adapter(), file.clone())],
        &mut cache,
        &PriceBook::from_litellm_json("{}"),
        NOW_SECS,
    );
    assert_eq!(spending.total.headline.tokens, 150);
    assert_eq!(
        recorded_unknown_models(
            &[spending_file(claude_adapter(), file.clone())],
            &cache,
            NOW_SECS
        ),
        std::collections::BTreeSet::from([model.to_owned()])
    );

    cache
        .files
        .get_mut(&file.to_string_lossy().into_owned())
        .unwrap()
        .unknown_models
        .insert(
            "stale-model".to_owned(),
            NOW_SECS.saturating_sub(WIDEST_SPEND_WINDOW_SECS),
        );
    assert_eq!(
        recorded_unknown_models(&[spending_file(claude_adapter(), file)], &cache, NOW_SECS),
        std::collections::BTreeSet::from([model.to_owned()])
    );
}

#[test]
fn spending_walk_observer_checkpoints_on_first_interval() {
    struct CaptureObserver {
        cache_path: PathBuf,
        intervals: usize,
        saw_cursor_file: bool,
    }

    impl WalkObserver for CaptureObserver {
        fn on_interval(&mut self, _cache: &SpendingDiskCache) {
            self.intervals += 1;
            self.saw_cursor_file |= self.cache_path.exists();
        }
    }

    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let files = (0..4)
        .map(|i| {
            let file = write_jsonl(
                dir.path(),
                &format!("cold-{i}.jsonl"),
                &[&claude_line(
                    &today,
                    1.0,
                    &format!("msg-{i}"),
                    &format!("req-{i}"),
                )],
            );
            spending_file(claude_adapter(), file)
        })
        .collect::<Vec<_>>();
    let cache_path = dir.path().join("spending.json");
    let mut observer = CaptureObserver {
        cache_path: cache_path.clone(),
        intervals: 0,
        saw_cursor_file: false,
    };
    let mut walker = SpendingWalker::new();

    let result = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut observer
    );

    assert!(observer.intervals >= 1);
    assert!(observer.saw_cursor_file);
    assert!((result.spending.total.year.usd - 4.0).abs() < 1e-9);
}

#[test]
fn spending_walk_observer_skips_unchanged_intervals() {
    #[derive(Default)]
    struct CaptureObserver {
        intervals: usize,
    }

    impl WalkObserver for CaptureObserver {
        fn on_interval(&mut self, _cache: &SpendingDiskCache) {
            self.intervals += 1;
        }
    }

    let dir = TempDir::new().unwrap();
    let file = write_jsonl(
        dir.path(),
        "claude.jsonl",
        &[&claude_line(&utc_date(NOW_SECS), 1.0, "msg-1", "req-1")],
    );
    let files = vec![spending_file(claude_adapter(), file)];
    let cache_path = dir.path().join("spending.json");
    let mut walker = SpendingWalker::new();
    let mut observer = CaptureObserver::default();
    walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut observer
    );
    assert!(
        observer.intervals >= 1,
        "cold walk publishes changed history"
    );

    observer.intervals = 0;
    walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut observer
    );
    assert_eq!(observer.intervals, 0, "warm walk publishes no interval");
}

#[test]
fn parallel_cold_parse_aggregates_deterministically() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let files = (0..16)
        .map(|i| {
            let cost = (i + 1) as f64 / 10.0;
            let file = write_jsonl(
                dir.path(),
                &format!("parallel-{i}.jsonl"),
                &[&claude_line(
                    &today,
                    cost,
                    &format!("msg-parallel-{i}"),
                    &format!("req-parallel-{i}"),
                )],
            );
            spending_file(claude_adapter(), file)
        })
        .collect::<Vec<_>>();
    let expected = (1..=16).map(|i| i as f64 / 10.0).sum::<f64>();

    let mut first_walker = SpendingWalker::new();
    let mut second_walker = SpendingWalker::new();
    let first = walk_spending!(
        first_walker,
        &dir.path().join("first-spending.json"),
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    let second = walk_spending!(
        second_walker,
        &dir.path().join("second-spending.json"),
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );

    assert!((first.spending.total.year.usd - expected).abs() < 1e-9);
    assert_eq!(first.spending, second.spending);
    assert_eq!(
        serde_json::to_vec(&first.spending).unwrap(),
        serde_json::to_vec(&second.spending).unwrap()
    );
}

#[test]
fn spending_walk_persists_cursor_before_aggregate() {
    let dir = TempDir::new().unwrap();
    let cache_path = dir.path().join("spending.json");
    let transcript = write_jsonl(dir.path(), "claude.jsonl", &[]);
    let mut old_a = cached_entry(NOW_SECS - 40 * 86_400, 1.0, "old");
    old_a.model = Some("claude-opus-4-8".into());
    let mut old_b = cached_entry(NOW_SECS - 40 * 86_400, 2.0, "old");
    old_b.model = Some("claude-opus-4-8".into());
    let mut cache = read_spending_cache(&cache_path);
    cache.files = HashMap::from([cached_file(&transcript, vec![old_a, old_b])]);
    write_spending_cache(&cache_path, &cache);
    let files: Vec<SpendingFile> = vec![spending_file(claude_adapter(), transcript.clone())];
    let mut walker = SpendingWalker::new();

    panic_after_next_refresh_for_test();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut observer = SilentWalk;
        walk_spending!(
            walker,
            &cache_path,
            &files,
            PriceBook::default(),
            NOW_SECS,
            &mut observer
        )
    }));

    assert!(
        result.is_err(),
        "test panic fires after refresh, before aggregation"
    );
    let persisted = read_spending_cache(&cache_path);
    let entries = &persisted.files[&transcript.to_string_lossy().into_owned()].entries;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].rolled);
    assert_eq!(entries[0].cost_usd, 3.0);
}

#[test]
fn spending_walk_gates_warm_cursor_persists() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let cache_path = dir.path().join("spending.json");
    let transcript = write_jsonl(
        dir.path(),
        "claude.jsonl",
        &[&claude_line(&today, 1.0, "msg-1", "req-1")],
    );
    set_file_mtime(&transcript, NOW_SECS);
    let files: Vec<SpendingFile> = vec![spending_file(claude_adapter(), transcript.clone())];
    let mut walker = SpendingWalker::new();

    let first = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert!(first.stats.cache_written);
    assert_eq!(
        read_spending_cache(&cache_path).files[&transcript.to_string_lossy().into_owned()]
            .entries
            .len(),
        1
    );
    let first_stamp = cache_stamp(&cache_path);

    append_line(&transcript, &claude_line(&today, 2.0, "msg-2", "req-2"));
    set_file_mtime(&transcript, NOW_SECS + 60);
    let second = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + 60,
        &mut SilentWalk
    );
    assert!(!second.stats.cache_written);
    assert!((second.spending.total.year.usd - 3.0).abs() < 1e-9);
    assert_eq!(cache_stamp(&cache_path), first_stamp);
    assert_eq!(
        read_spending_cache(&cache_path).files[&transcript.to_string_lossy().into_owned()]
            .entries
            .len(),
        1,
        "warm suffix stays in memory until the persist interval expires"
    );

    let third = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + SPENDING_PERSIST_MIN_INTERVAL + 61,
        &mut SilentWalk
    );
    assert!(third.stats.cache_written);
    assert_eq!(
        read_spending_cache(&cache_path).files[&transcript.to_string_lossy().into_owned()]
            .entries
            .len(),
        2,
        "post-interval walk lands previously dirty in-memory state"
    );

    let padding = "x".repeat(SPENDING_PERSIST_PARSE_BYTES as usize);
    append_line(
        &transcript,
        &format!(
            r#"{{"timestamp":"{today}T15:02:00.000Z","costUSD":3.0,"requestId":"req-big","padding":"{padding}","message":{{"id":"msg-big","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        ),
    );
    set_file_mtime(&transcript, NOW_SECS + SPENDING_PERSIST_MIN_INTERVAL + 62);
    let fourth = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + SPENDING_PERSIST_MIN_INTERVAL + 62,
        &mut SilentWalk
    );
    assert!(fourth.stats.parse_bytes >= SPENDING_PERSIST_PARSE_BYTES);
    assert!(fourth.stats.cache_written);
    assert!((fourth.spending.total.year.usd - 6.0).abs() < 1e-9);
    assert_eq!(
        read_spending_cache(&cache_path).files[&transcript.to_string_lossy().into_owned()]
            .entries
            .len(),
        3,
        "large parse work persists regardless of the interval"
    );
}

#[test]
fn live_origin_updates_share_the_walk_persist_gate() {
    let dir = TempDir::new().unwrap();
    let cache_path = dir.path().join("spending.json");
    let transcript = dir.path().join("chat.jsonl");
    std::fs::write(&transcript, b"").unwrap();
    let key = transcript.to_string_lossy().into_owned();
    let mut cache = read_spending_cache(&cache_path);
    cache.files.insert(
        key.clone(),
        FileCacheEntry {
            stat: crate::agents::TranscriptStat::default(),
            cursor: SpendCursor::default(),
            origin_path: None,
            entries: Vec::new(),
            unknown_models: BTreeMap::new(),
        },
    );
    assert!(write_spending_cache(&cache_path, &cache));
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let mut walker = SpendingWalker::new();

    walker.apply_origin_overrides(
        &cache_path,
        &HashMap::from([(transcript.clone(), first.clone())]),
        true,
        NOW_SECS,
    );
    assert_eq!(
        read_spending_cache(&cache_path).files[&key]
            .origin_path
            .as_ref(),
        Some(&first)
    );

    walker.apply_origin_overrides(
        &cache_path,
        &HashMap::from([(transcript.clone(), second.clone())]),
        true,
        NOW_SECS + 1,
    );
    assert_eq!(
        read_spending_cache(&cache_path).files[&key]
            .origin_path
            .as_ref(),
        Some(&first),
        "a second live origin stays in memory inside the persist interval"
    );

    walker.apply_origin_overrides(
        &cache_path,
        &HashMap::from([(transcript, second.clone())]),
        true,
        NOW_SECS + SPENDING_PERSIST_MIN_INTERVAL,
    );
    assert_eq!(
        read_spending_cache(&cache_path).files[&key]
            .origin_path
            .as_ref(),
        Some(&second)
    );
}

#[test]
fn unwritable_cursor_keeps_the_fill_dirty_until_a_writable_walk_lands_it() {
    let dir = TempDir::new().unwrap();
    let transcript = write_jsonl(
        dir.path(),
        "claude.jsonl",
        &[&claude_line(&utc_date(NOW_SECS), 1.0, "msg-1", "req-1")],
    );
    let files = vec![spending_file(claude_adapter(), transcript)];
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"").unwrap();
    let mut walker = SpendingWalker::new();

    let failed = walk_spending!(
        walker,
        &blocker.join("spending.json"),
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert!(!failed.stats.cache_written);
    assert!(walker.cache.dirty);
    assert!(
        walker.cache.fill_in_progress,
        "a failed final write keeps the cold fill open"
    );

    let cache_path = dir.path().join("spending.json");
    let landed = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert!(landed.stats.cache_written);
    assert!(!read_spending_cache(&cache_path).fill_in_progress);
}

#[test]
fn reordered_files_rebuild_the_memo_at_one_generation() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let mut files = (0..2)
        .map(|i| {
            let line = claude_line(
                &today,
                1.0 + i as f64,
                &format!("msg-{i}"),
                &format!("req-{i}"),
            );
            spending_file(
                claude_adapter(),
                write_jsonl(dir.path(), &format!("memo-{i}.jsonl"), &[&line]),
            )
        })
        .collect::<Vec<_>>();
    let cache_path = dir.path().join("spending.json");
    let mut walker = SpendingWalker::new();
    let first = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    let generation = walker.cache.generation;

    files.reverse();
    let reordered = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(walker.cache.generation, generation);
    assert_eq!(reordered.stats.dedup_passes, 1);
    assert_eq!(reordered.spending, first.spending);
}

#[test]
fn refresh_finishes_every_file_once_and_reports_only_uncached_misses_unread() {
    let dir = TempDir::new().unwrap();
    let today = utc_date(NOW_SECS);
    let file = |name: &str, mtime: u64| {
        let path = write_jsonl(
            dir.path(),
            name,
            &[&claude_line(
                &today,
                1.0,
                &format!("msg-{name}"),
                &format!("req-{name}"),
            )],
        );
        set_file_mtime(&path, mtime);
        spending_file(claude_adapter(), path)
    };
    let unchanged = file("unchanged.jsonl", NOW_SECS);
    let vanished = file("vanished.jsonl", NOW_SECS);
    let mut cache = SpendingDiskCache::default();
    compute_spending(
        &[unchanged.clone(), vanished.clone()],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );
    std::fs::remove_file(&vanished.path).unwrap();
    let missing = spending_file(claude_adapter(), dir.path().join("missing.jsonl"));
    let old = file("old.jsonl", NOW_SECS - 2 * WIDEST_SPEND_WINDOW_SECS);
    let parsed = file("parsed.jsonl", NOW_SECS);
    let files = [missing, unchanged, vanished, old, parsed];

    let mut finished = Vec::new();
    let mut unread_paths = Vec::new();
    let mut stats = WalkStats::default();
    refresh_spending_cache(
        &files,
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
        &HashMap::new(),
        &mut stats,
        &mut RefreshCallbacks {
            on_jobs_scheduled: &mut |_| {},
            tick: &mut |_, progress| {
                assert_eq!(progress.total_files, files.len());
                finished.push(progress.finished_files);
            },
            before_compact: &mut |_, _, unread, _| {
                unread_paths.extend(unread.iter().map(|file| file.path.clone()));
            },
        },
    );

    assert_eq!(stats.parse_jobs, 1);
    assert_eq!(finished, (1..=files.len()).collect::<Vec<_>>());
    assert_eq!(unread_paths, [files[0].path.clone()]);
}

#[test]
fn grok_mid_rewrite_malformed_usage_preserves_cached_spend() {
    let dir = TempDir::new().unwrap();
    let grok = crate::agents::definition_by_kind("grok").unwrap();
    let usage = dir.path().join("agent-host/sessions/s1/usage.json");
    std::fs::create_dir_all(usage.parent().unwrap()).unwrap();
    let ts = iso_at(NOW_SECS);
    let two_turns = serde_json::json!({
        "sessionId": "s1",
        "updatedAt": ts,
        "turns": [
            {
                "turnNumber": 1,
                "endedAt": ts,
                "turnId": "t1",
                "inputTokens": 1_000,
                "outputTokens": 10,
                "cachedReadTokens": 0,
                "cacheCreationTokens": 0,
                "totalTokens": 1_010,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7",
                "costUsdTicks": 2_000_000_000_i64,
                "modelUsage": {
                    "grok-4.7": {
                        "inputTokens": 1_000,
                        "outputTokens": 10,
                        "cachedReadTokens": 0,
                        "cacheCreationTokens": 0,
                        "totalTokens": 1_010,
                        "modelCalls": 1,
                        "costUsdTicks": 2_000_000_000_i64
                    }
                }
            },
            {
                "turnNumber": 2,
                "endedAt": ts,
                "turnId": "t2",
                "inputTokens": 2_000,
                "outputTokens": 20,
                "cachedReadTokens": 0,
                "cacheCreationTokens": 0,
                "totalTokens": 2_020,
                "modelCalls": 1,
                "turnCount": 1,
                "primaryModelId": "grok-4.7",
                "costUsdTicks": 3_000_000_000_i64,
                "modelUsage": {
                    "grok-4.7": {
                        "inputTokens": 2_000,
                        "outputTokens": 20,
                        "cachedReadTokens": 0,
                        "cacheCreationTokens": 0,
                        "totalTokens": 2_020,
                        "modelCalls": 1,
                        "costUsdTicks": 3_000_000_000_i64
                    }
                }
            }
        ]
    });
    let one_turn = serde_json::json!({
        "sessionId": "s1",
        "updatedAt": ts,
        "turns": [two_turns["turns"][0].clone()]
    });
    let files = [spending_file(grok, usage.clone())];
    let mut cache = SpendingDiskCache::default();

    std::fs::write(&usage, two_turns.to_string()).unwrap();
    let initial = compute_spending(&files, &mut cache, &PriceBook::default(), NOW_SECS);
    assert!((initial.total.headline.usd - 0.5).abs() < 1e-12);

    std::fs::write(&usage, r#"{"sessionId":"s1","turns":[{"#).unwrap();
    let truncated = compute_spending(&files, &mut cache, &PriceBook::default(), NOW_SECS);
    assert!(
        (truncated.total.headline.usd - 0.5).abs() < 1e-12,
        "shorter truncated rewrite must preserve cached $0.50"
    );

    std::fs::write(&usage, " \n").unwrap();
    let whitespace = compute_spending(&files, &mut cache, &PriceBook::default(), NOW_SECS);
    assert!(
        (whitespace.total.headline.usd - 0.5).abs() < 1e-12,
        "shorter whitespace rewrite must preserve cached $0.50"
    );

    std::fs::write(&usage, one_turn.to_string()).unwrap();
    let replaced = compute_spending(&files, &mut cache, &PriceBook::default(), NOW_SECS);
    assert!(
        (replaced.total.headline.usd - 0.2).abs() < 1e-12,
        "valid shorter rewrite must replace cleanly with $0.20"
    );
}

#[test]
fn claude_managed_pricing_change_reprices_unchanged_transcript_once() {
    let dir = TempDir::new().unwrap();
    let managed_dir = dir.path().join("managed");
    std::fs::create_dir(&managed_dir).unwrap();
    let settings = managed_dir.join("managed-settings.json");
    let write_settings = |input: f64, output: f64, mtime: u64| {
        std::fs::write(
            &settings,
            format!(
                r#"{{"modelPricing":{{"overrides":{{"claude-managed":{{"input":{input},"output":{output},"cacheRead":0.2,"cacheWrite":2.5}}}}}}}}"#
            ),
        )
        .unwrap();
        set_file_mtime(&settings, mtime);
    };
    write_settings(2.0, 4.0, NOW_SECS - 10);
    let _managed =
        crate::agents::pricing::managed_pricing_isolation::with_root_override(managed_dir);

    let line = format!(
        r#"{{"timestamp":"{}","requestId":"req-1","message":{{"id":"msg-1","model":"claude-managed","usage":{{"input_tokens":1000000,"output_tokens":1000000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}}}}"#,
        iso_at(NOW_SECS)
    );
    let transcript = write_jsonl(dir.path(), "managed.jsonl", &[&line]);
    let key = transcript.to_string_lossy().into_owned();
    let files = [spending_file(claude_adapter(), transcript)];
    let prices = PriceBook::from_litellm_json(
        r#"{"claude-managed":{"input_cost_per_token":0.00001,"output_cost_per_token":0.00002}}"#,
    );
    let cache_path = dir.path().join("spending.json");
    let mut walker = SpendingWalker::new();

    let first = walk_spending!(
        walker,
        &cache_path,
        &files,
        prices.clone(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(first.stats.parse_jobs, 1);
    assert!((first.spending.total.year.usd - 6.0).abs() < 1e-9);
    let fp1 = walker.cache.files[&key]
        .cursor
        .state_as::<serde_json::Value>()["pricing_fingerprint"]
        .as_str()
        .map(str::to_owned);
    assert!(fp1.as_deref().is_some_and(|fp| !fp.is_empty()));

    write_settings(5.0, 10.0, NOW_SECS);
    let second = walk_spending!(
        walker,
        &cache_path,
        &files,
        prices.clone(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(second.stats.parse_jobs, 1);
    assert!((second.spending.total.year.usd - 15.0).abs() < 1e-9);
    let fp2 = walker.cache.files[&key]
        .cursor
        .state_as::<serde_json::Value>()["pricing_fingerprint"]
        .as_str()
        .map(str::to_owned);
    assert!(fp2.as_deref().is_some_and(|fp| !fp.is_empty()));
    assert_ne!(fp2, fp1);

    let third = walk_spending!(
        walker,
        &cache_path,
        &files,
        prices.clone(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(third.stats.parse_jobs, 0);
    assert_eq!(third.stats.dedup_passes, 0);
    assert!((third.spending.total.year.usd - 15.0).abs() < 1e-9);

    std::fs::remove_file(&settings).unwrap();
    let reverted = walk_spending!(
        walker,
        &cache_path,
        &files,
        prices.clone(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(reverted.stats.parse_jobs, 1);
    assert!((reverted.spending.total.year.usd - 30.0).abs() < 1e-9);
    assert!(
        walker.cache.files[&key]
            .cursor
            .state_as::<serde_json::Value>()["pricing_fingerprint"]
            .is_null()
    );

    let settled = walk_spending!(
        walker,
        &cache_path,
        &files,
        prices,
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(settled.stats.parse_jobs, 0);
    assert_eq!(settled.stats.dedup_passes, 0);
    assert!((settled.spending.total.year.usd - 30.0).abs() < 1e-9);
}

#[test]
fn temporarily_future_rows_survive_compaction_and_count_once_clock_catches_up() {
    let dir = TempDir::new().unwrap();
    let future_line = claude_line_ts(&iso_at(NOW_SECS + 600), 2.5, "msg-future", "req-future");
    let file = write_jsonl(dir.path(), "clock-step.jsonl", &[&future_line]);
    let files = [spending_file(claude_adapter(), file.clone())];
    let cache_path = dir.path().join("spending.json");
    let mut walker = SpendingWalker::new();

    let first = walk_spending!(
        walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS,
        &mut SilentWalk
    );
    assert_eq!(first.stats.parse_jobs, 1);
    assert_eq!(first.spending.total.year.usd, 0.0);
    assert_eq!(first.spending.total.year.tokens, 0);
    assert!(first.days.is_empty());

    let mut reloaded = SpendingWalker::new();
    let second = walk_spending!(
        reloaded,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + 900,
        &mut SilentWalk
    );
    assert_eq!(second.stats.parse_jobs, 0);
    assert!((second.spending.total.year.usd - 2.5).abs() < 1e-9);
    assert!((second.spending.total.day.usd - 2.5).abs() < 1e-9);
    assert_eq!(second.spending.total.year.tokens, 15);
    assert_eq!(second.days.len(), 1);

    let rewritten_future = claude_line_ts(
        &iso_at(NOW_SECS + 1_600),
        4.0,
        "msg-rewrite-future",
        "req-rewrite-future",
    );
    write_jsonl(dir.path(), "clock-step.jsonl", &[&rewritten_future]);
    let rewritten = walk_spending!(
        reloaded,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + 900,
        &mut SilentWalk
    );
    assert_eq!(rewritten.stats.parse_jobs, 1);
    assert!((rewritten.spending.total.year.usd - 2.5).abs() < 1e-9);

    let mut settled_walker = SpendingWalker::new();
    let settled = walk_spending!(
        settled_walker,
        &cache_path,
        &files,
        PriceBook::default(),
        NOW_SECS + 1_900,
        &mut SilentWalk
    );
    assert_eq!(settled.stats.parse_jobs, 0);
    assert!((settled.spending.total.year.usd - 6.5).abs() < 1e-9);
    assert_eq!(settled.spending.total.year.tokens, 30);
}

#[test]
fn far_future_row_does_not_hide_unpriced_model_from_chasing_or_healing() {
    let dir = TempDir::new().unwrap();
    let model = "mixed-future-unpriced-model";
    let valid_line = format!(
        r#"{{"timestamp":"{}","requestId":"req-valid","message":{{"id":"msg-valid","model":"{model}","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#,
        iso_at(NOW_SECS - 60)
    );
    let future_line = format!(
        r#"{{"timestamp":"{}","requestId":"req-future","message":{{"id":"msg-future","model":"{model}","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#,
        iso_at(NOW_SECS + 86_400)
    );
    let file = write_jsonl(dir.path(), "mixed.jsonl", &[&valid_line, &future_line]);
    let key = file.to_string_lossy().into_owned();
    let files = [spending_file(claude_adapter(), file)];
    let mut cache = SpendingDiskCache::default();
    let empty = PriceBook::from_litellm_json("{}");

    let initial = compute_spending(&files, &mut cache, &empty, NOW_SECS);
    assert_eq!(initial.total.year.usd, 0.0);
    assert_eq!(initial.total.year.tokens, 15);
    assert_eq!(
        recorded_unknown_models(&files, &cache, NOW_SECS),
        std::collections::BTreeSet::from([model.to_owned()])
    );

    let prices = PriceBook::from_litellm_json(
        &serde_json::json!({model: {
            "input_cost_per_token": 1.0,
            "output_cost_per_token": 2.0,
        }})
        .to_string(),
    );
    assert!(super::super::refresh::has_healed_unknown(
        &cache.files[&key],
        &prices,
        NOW_SECS
    ));
    let healed = compute_spending(&files, &mut cache, &prices, NOW_SECS);
    assert!((healed.total.year.usd - 20.0).abs() < 1e-9);
    assert_eq!(healed.total.year.tokens, 15);

    cache
        .files
        .get_mut(&key)
        .unwrap()
        .unknown_models
        .insert(model.to_owned(), 1_750_000_000_000);
    assert_eq!(
        recorded_unknown_models(&files, &cache, NOW_SECS),
        std::collections::BTreeSet::from([model.to_owned()])
    );
    assert!(super::super::refresh::has_healed_unknown(
        &cache.files[&key],
        &prices,
        NOW_SECS
    ));
}

#[test]
fn parse_read_error_preserves_cached_spend_and_throttles_retries() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("opencode.db");
    let key = path.to_string_lossy().into_owned();
    let db = crate::testkit::opencode::OpenCodeDb::new(&path, true, false);
    db.message(
        "msg-1",
        "ses",
        "assistant",
        1_750_000_000_000,
        r#"{"cost":1.5,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#,
    );
    drop(db);

    let files = [spending_file(opencode_adapter(), path.clone())];
    let mut cache = SpendingDiskCache::default();
    let run_walk = |files: &[SpendingFile], cache: &mut SpendingDiskCache, now_secs: u64| {
        let mut parsed_paths = Vec::new();
        let mut unread_paths = Vec::new();
        let mut stats = WalkStats::default();
        refresh_spending_cache(
            files,
            cache,
            &PriceBook::default(),
            now_secs,
            &HashMap::new(),
            &mut stats,
            &mut RefreshCallbacks {
                on_jobs_scheduled: &mut |_| {},
                tick: &mut |_, _| {},
                before_compact: &mut |_, parsed, unread, _| {
                    parsed_paths.extend(parsed.iter().map(|file| file.path.clone()));
                    unread_paths.extend(unread.iter().map(|file| file.path.clone()));
                },
            },
        );
        (parsed_paths, unread_paths, stats)
    };

    let (parsed_initial, unread_initial, stats_initial) = run_walk(&files, &mut cache, NOW_SECS);
    assert_eq!(stats_initial.parse_jobs, 1);
    assert_eq!(parsed_initial, std::slice::from_ref(&path));
    assert!(unread_initial.is_empty());
    let prior_stat = cache.files[&key].stat;
    assert_eq!(cache.files[&key].entries.len(), 1);
    assert!((cache.files[&key].entries[0].cost_usd - 1.5).abs() < 1e-9);
    cache.dirty = false;

    std::fs::write(&path, b"not a valid sqlite database").unwrap();
    std::fs::write(dir.path().join("opencode.db-wal"), b"corrupt-wal").unwrap();
    let (parsed_err, unread_err, stats_err) = run_walk(&files, &mut cache, NOW_SECS + 15);
    assert_eq!(stats_err.parse_jobs, 1);
    assert!(
        parsed_err.is_empty(),
        "failed parse must not appear in succeeded parsed files"
    );
    assert!(
        unread_err.is_empty(),
        "failed re-read of a cached file must not block closed-day recording via unread_files"
    );
    assert_eq!(
        cache.files[&key].stat, prior_stat,
        "failed parse must keep prior stat so a stamp change or retry window parses again"
    );
    assert_eq!(cache.files[&key].entries.len(), 1);
    assert!((cache.files[&key].entries[0].cost_usd - 1.5).abs() < 1e-9);
    assert!(!cache.dirty);

    let (parsed_backoff, unread_backoff, stats_backoff) =
        run_walk(&files, &mut cache, NOW_SECS + 30);
    assert_eq!(
        stats_backoff.parse_jobs, 0,
        "unchanged failing stamp within retry window must skip parsing"
    );
    assert!(parsed_backoff.is_empty());
    assert!(unread_backoff.is_empty());

    let retry_now = NOW_SECS + 15 + super::super::refresh::FAILED_READ_RETRY_SECS;
    let (parsed_retry, unread_retry, stats_retry) = run_walk(&files, &mut cache, retry_now);
    assert_eq!(
        stats_retry.parse_jobs, 1,
        "unchanged failing stamp must retry once the bounded retry interval elapses"
    );
    assert!(parsed_retry.is_empty());
    assert!(unread_retry.is_empty());
    assert_eq!(cache.files[&key].stat, prior_stat);
    assert!((cache.files[&key].entries[0].cost_usd - 1.5).abs() < 1e-9);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(dir.path().join("opencode.db-wal"));
    let _ = std::fs::remove_file(dir.path().join("opencode.db-shm"));
    let recovered = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
    recovered.message(
        "msg-1",
        "ses",
        "assistant",
        1_750_000_000_000,
        r#"{"cost":1.5,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#,
    );
    recovered.message(
        "msg-2",
        "ses",
        "assistant",
        1_750_000_060_000,
        r#"{"cost":2.0,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000060000},"tokens":{"input":20,"output":10}}"#,
    );
    drop(recovered);

    let (parsed_recovered, unread_recovered, stats_recovered) =
        run_walk(&files, &mut cache, retry_now + 15);
    assert_eq!(
        stats_recovered.parse_jobs, 1,
        "changed stamp must bypass retry backoff and parse immediately"
    );
    assert_eq!(parsed_recovered, std::slice::from_ref(&path));
    assert!(unread_recovered.is_empty());
    let total_cost: f64 = cache.files[&key]
        .entries
        .iter()
        .map(|entry| entry.cost_usd)
        .sum();
    assert!((total_cost - 3.5).abs() < 1e-9);

    let first_unreadable = dir.path().join("unreadable.db");
    std::fs::create_dir(&first_unreadable).unwrap();
    let unreadable_files = [spending_file(opencode_adapter(), first_unreadable.clone())];
    let (parsed_first, unread_first, stats_first) =
        run_walk(&unreadable_files, &mut cache, retry_now + 30);
    assert_eq!(stats_first.parse_jobs, 1);
    assert!(parsed_first.is_empty());
    assert_eq!(unread_first, std::slice::from_ref(&first_unreadable));
    assert!(
        !cache
            .files
            .contains_key(&first_unreadable.to_string_lossy().into_owned()),
        "failed first read must not populate cache.files"
    );

    let (parsed_first_backoff, unread_first_backoff, stats_first_backoff) =
        run_walk(&unreadable_files, &mut cache, retry_now + 45);
    assert_eq!(
        stats_first_backoff.parse_jobs, 0,
        "unchanged uncached failing stamp within retry window must skip parsing"
    );
    assert!(parsed_first_backoff.is_empty());
    assert_eq!(
        unread_first_backoff,
        std::slice::from_ref(&first_unreadable),
        "skipped uncached failing file must stay in unread_files so recording still defers"
    );

    let first_retry_now = retry_now + 30 + super::super::refresh::FAILED_READ_RETRY_SECS;
    let (_, unread_first_retry, stats_first_retry) =
        run_walk(&unreadable_files, &mut cache, first_retry_now);
    assert_eq!(stats_first_retry.parse_jobs, 1);
    assert_eq!(unread_first_retry, std::slice::from_ref(&first_unreadable));

    std::fs::remove_dir(&first_unreadable).unwrap();
    let repaired = crate::testkit::opencode::OpenCodeDb::new(&first_unreadable, false, false);
    repaired.message(
        "msg-repaired",
        "ses",
        "assistant",
        1_750_000_000_000,
        r#"{"cost":4.0,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#,
    );
    drop(repaired);

    let (parsed_repaired, unread_repaired, stats_repaired) =
        run_walk(&unreadable_files, &mut cache, first_retry_now + 15);
    assert_eq!(stats_repaired.parse_jobs, 1);
    assert_eq!(parsed_repaired, std::slice::from_ref(&first_unreadable));
    assert!(unread_repaired.is_empty());
    assert!(
        (cache.files[&first_unreadable.to_string_lossy().into_owned()].entries[0].cost_usd - 4.0)
            .abs()
            < 1e-9
    );
}
