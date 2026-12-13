use super::*;

#[test]
fn cache_compaction_releases_spare_capacity() {
    let file = PathBuf::from("/x/compacted.jsonl");
    let mut entries = vec![cached_entry(NOW_SECS - 40 * 86_400, 1.0, "old"); 1000];
    entries.push(cached_entry(NOW_SECS, 1.0, "recent"));
    let mut absent_entries = Vec::with_capacity(1000);
    absent_entries.push(cached_entry(NOW_SECS, 1.0, "absent"));
    let mut cache = SpendingDiskCache {
        files: HashMap::with_capacity(1000),
        ..Default::default()
    };
    cache.files.extend([
        cached_file(&file, entries),
        cached_file(Path::new("/x/absent.jsonl"), absent_entries),
    ]);
    let absent_cap_before = cache.files["/x/absent.jsonl"].entries.capacity();
    let map_cap_before = cache.files.capacity();
    assert!(compact_spending_cache(
        &mut cache,
        &[spending_file(claude_adapter(), file)],
        NOW_SECS,
    ));
    let compacted = &cache.files["/x/compacted.jsonl"].entries;
    assert!(compacted.len() < 10);
    assert_eq!(compacted.capacity(), compacted.len());
    assert_eq!(
        cache.files["/x/absent.jsonl"].entries.capacity(),
        absent_cap_before
    );
    assert_eq!(cache.files.capacity(), map_cap_before);
}

#[test]
fn cache_compaction_noop_leaves_capacities_unchanged() {
    let file = PathBuf::from("/x/active.jsonl");
    let mut entries = Vec::with_capacity(128);
    entries.push(cached_entry(NOW_SECS - 60, 1.0, "recent-a"));
    entries.push(cached_entry(NOW_SECS, 2.0, "recent-b"));
    let mut cache = SpendingDiskCache {
        files: HashMap::with_capacity(128),
        ..Default::default()
    };
    cache.files.extend([cached_file(&file, entries)]);
    let entries_cap_before = cache.files["/x/active.jsonl"].entries.capacity();
    let map_cap_before = cache.files.capacity();

    assert!(!compact_spending_cache(
        &mut cache,
        &[spending_file(claude_adapter(), file)],
        NOW_SECS,
    ));
    assert_eq!(
        cache.files["/x/active.jsonl"].entries.capacity(),
        entries_cap_before
    );
    assert_eq!(cache.files.capacity(), map_cap_before);
}

#[test]
fn cache_eviction_shrinks_file_map_without_shrinking_surviving_entries() {
    let old_mtime = NOW_SECS - WIDEST_SPEND_WINDOW_SECS - SKIP_PARSE_MARGIN_SECS - 10;
    let mut surviving_entries = Vec::with_capacity(128);
    surviving_entries.push(cached_entry(NOW_SECS - 60, 1.0, "surviving"));
    let mut cache = SpendingDiskCache {
        files: HashMap::with_capacity(1000),
        ..Default::default()
    };
    cache.files.extend([
        cached_file(Path::new("/x/surviving.jsonl"), surviving_entries),
        (
            "/x/expired.jsonl".to_owned(),
            FileCacheEntry {
                stat: crate::agents::TranscriptStat {
                    mtime_secs: i64::try_from(old_mtime).unwrap(),
                    ..crate::agents::TranscriptStat::default()
                },
                cursor: SpendCursor::default(),
                origin_path: None,
                entries: vec![cached_entry(old_mtime, 1.0, "expired")],
                unknown_models: BTreeMap::new(),
            },
        ),
    ]);
    let surviving_cap_before = cache.files["/x/surviving.jsonl"].entries.capacity();
    let map_cap_before = cache.files.capacity();

    assert!(compact_spending_cache(&mut cache, &[], NOW_SECS));
    assert!(!cache.files.contains_key("/x/expired.jsonl"));
    assert!(cache.files.contains_key("/x/surviving.jsonl"));
    assert!(cache.files.capacity() < map_cap_before);
    assert_eq!(
        cache.files.capacity(),
        HashMap::<String, FileCacheEntry>::with_capacity(cache.files.len()).capacity()
    );
    assert_eq!(
        cache.files["/x/surviving.jsonl"].entries.capacity(),
        surviving_cap_before
    );
}

#[test]
fn read_spending_cache_lands_exact_entry_vectors() {
    let dir = TempDir::new().unwrap();
    let cache_path = dir.path().join("spending.json");
    let entries = (0..5)
        .map(|i| cached_entry(NOW_SECS - 60 - i, 1.0, &format!("s-{i}")))
        .collect();
    let cache = SpendingDiskCache {
        version: SPENDING_CACHE_VERSION,
        files: HashMap::from([cached_file(Path::new("/x/decoded.jsonl"), entries)]),
        ..Default::default()
    };
    assert!(write_spending_cache(&cache_path, &cache));

    let decoded = read_spending_cache(&cache_path);
    let decoded_entries = &decoded.files["/x/decoded.jsonl"].entries;
    assert_eq!(decoded_entries.len(), 5);
    assert_eq!(decoded_entries.capacity(), 5);
}

#[test]
fn cold_parse_insert_lands_exact_entry_vector() {
    let dir = TempDir::new().unwrap();
    let lines = [
        claude_line_ago(300, 1.0, "msg-0", "req-0"),
        claude_line_ago(300, 1.0, "msg-0", "req-0"),
        claude_line_ago(300, 1.0, "msg-0", "req-0"),
        claude_line_ago(300, 1.0, "msg-0", "req-0"),
        claude_line_ago(240, 1.0, "msg-1", "req-1"),
        claude_line_ago(180, 1.0, "msg-2", "req-2"),
        claude_line_ago(120, 1.0, "msg-3", "req-3"),
        claude_line_ago(60, 1.0, "msg-4", "req-4"),
    ];
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let path = write_jsonl(dir.path(), "cold.jsonl", &refs);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECS - 30))
        .unwrap();
    let key = path.to_string_lossy().into_owned();
    let files = [spending_file(claude_adapter(), path.clone())];
    let mut cache = SpendingDiskCache::default();
    let mut before_compact_dims = None;
    let mut tick = |_: &SpendingDiskCache, _: SpendProgress| {};
    let mut on_jobs_scheduled = |_: &WalkStats| {};
    let mut stats = WalkStats::default();
    refresh_spending_cache(
        &files,
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
        &HashMap::new(),
        &mut stats,
        &mut RefreshCallbacks {
            on_jobs_scheduled: &mut on_jobs_scheduled,
            tick: &mut tick,
            before_compact: &mut |cache, _, _, _| {
                before_compact_dims = cache
                    .files
                    .get(&key)
                    .map(|entry| (entry.entries.capacity(), entry.entries.len()));
            },
        },
    );
    assert_eq!(before_compact_dims, Some((5, 5)));
    assert_eq!(cache.files[&key].entries.len(), 5);
    assert_eq!(cache.files[&key].entries.capacity(), 5);

    append_line(&path, &claude_line_ago(10, 1.0, "msg-5", "req-5"));
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECS - 5))
        .unwrap();
    refresh_spending_cache(
        &files,
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
        &HashMap::new(),
        &mut stats,
        &mut RefreshCallbacks {
            on_jobs_scheduled: &mut on_jobs_scheduled,
            tick: &mut tick,
            before_compact: &mut |_, _, _, _| {},
        },
    );
    assert_eq!(cache.files[&key].entries.len(), 6);
    assert!(cache.files[&key].entries.capacity() > 6);
}

#[test]
fn cache_compaction_rolls_old_entries_losslessly_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let project = dir.path().join("repo");
    let other = dir.path().join("other");
    let project_file = dir.path().join("claude.jsonl");
    let other_file = dir.path().join("other.jsonl");
    let mut old_project = cached_entry(NOW_SECS - 40 * 86_400, 1.0, "old-project");
    old_project.model = Some("claude-opus-4-8".into());
    old_project.timing = Some(ResponseTiming {
        ms: 2_000,
        output: 100,
    });
    let mut old_project_same_bucket = cached_entry(NOW_SECS - 40 * 86_400, 2.0, "old-project");
    old_project_same_bucket.model = Some("claude-opus-4-8".into());
    old_project_same_bucket.fast = true;
    old_project_same_bucket.timing = Some(ResponseTiming {
        ms: 4_000,
        output: 300,
    });
    let mut old_other = cached_entry(NOW_SECS - 60 * 86_400, 3.0, "old-other");
    old_other.model = Some("claude-sonnet-4-6".into());
    old_other.fast = true;
    let mut recent = cached_entry(NOW_SECS - RAW_RETAIN_SECS + 86_400, 4.0, "recent");
    recent.model = Some("claude-opus-4-8".into());
    let expired_rollup_ts = NOW_SECS - 400 * 86_400;
    let mut expired_rollup = cached_entry(expired_rollup_ts, 9.0, "expired");
    expired_rollup.model = Some("claude-opus-4-8".into());
    expired_rollup.rolled = true;
    let mut cache = SpendingDiskCache {
        files: HashMap::from([
            cached_file_with_origin(
                &project_file,
                &project,
                vec![
                    old_project,
                    old_project_same_bucket,
                    recent.clone(),
                    expired_rollup,
                ],
            ),
            cached_file_with_origin(&other_file, &other, vec![old_other]),
        ]),
        ..Default::default()
    };
    let files: Vec<SpendingFile> = vec![
        spending_file(claude_adapter(), project_file.clone()),
        spending_file(claude_adapter(), other_file.clone()),
    ];
    let scope = SpendScope::from_roots(Some(&project), &[]);
    let before_counted = dedup_cached_entries(&files, &cache).into_counted();
    let before_spending = aggregate_spending(
        &files,
        &cache,
        &before_counted,
        NOW_SECS,
        &HeadlineSpec::default(),
    );
    let mut expected_cache = cache.clone();
    expected_cache
        .files
        .get_mut(&project_file.to_string_lossy().into_owned())
        .unwrap()
        .entries
        .retain(|entry| entry.ts_secs != expired_rollup_ts);
    let before_days = compute_daily_spend(&files, &expected_cache);
    let before_models = compute_model_breakdown(&files, &cache, NOW_SECS);
    let before_scoped =
        compute_scoped_tally(&files, &cache, &scope, NOW_SECS, &HeadlineSpec::default());

    assert!(compact_spending_cache(&mut cache, &files, NOW_SECS));

    let rolled = cache
        .files
        .values()
        .flat_map(|file| &file.entries)
        .filter(|entry| entry.rolled)
        .collect::<Vec<_>>();
    assert_eq!(rolled.len(), 2);
    assert!(rolled.iter().all(|entry| entry.fast));

    let after_counted = dedup_cached_entries(&files, &cache).into_counted();
    assert_eq!(
        aggregate_spending(
            &files,
            &cache,
            &after_counted,
            NOW_SECS,
            &HeadlineSpec::default()
        ),
        before_spending
    );
    assert_eq!(compute_daily_spend(&files, &cache), before_days);
    assert_eq!(
        compute_model_breakdown(&files, &cache, NOW_SECS),
        before_models
    );
    assert_eq!(
        compute_scoped_tally(&files, &cache, &scope, NOW_SECS, &HeadlineSpec::default()),
        before_scoped
    );
    let entries = &cache.files[&project_file.to_string_lossy().into_owned()].entries;
    assert_eq!(
        entries.iter().find(|entry| entry.rolled).unwrap().timing,
        Some(ResponseTiming {
            ms: 6_000,
            output: 400
        })
    );
    assert!(
        entries
            .iter()
            .any(|entry| !entry.rolled && entry.ts_secs == recent.ts_secs)
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry.ts_secs != expired_rollup_ts)
    );
    assert_eq!(
        cache
            .files
            .values()
            .flat_map(|file| &file.entries)
            .filter(|entry| entry.rolled)
            .count(),
        2
    );

    let encoded = serde_json::to_value(&cache.files).unwrap();
    assert!(!compact_spending_cache(&mut cache, &files, NOW_SECS));
    assert_eq!(serde_json::to_value(&cache.files).unwrap(), encoded);
}

#[test]
fn cache_compaction_handles_sidechain_replay_edges() {
    let project = PathBuf::from("/projects/slug");
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let main = project.join(format!("{id}.jsonl"));
    let replay = project.join(id).join("subagents/agent-worker.jsonl");
    let ts = NOW_SECS - 40 * 86_400;
    let main_entry = CachedEntry {
        ts_secs: ts,
        cost_usd: 1.0,
        input: 10,
        output: 5,
        cache_write: 0,
        cache_read: 0,
        tool_calls: Default::default(),
        message_id: Some("msg-1".into()),
        request_id: Some("req-1".into()),
        dedup_key: None,
        thread_id: None,
        is_sidechain: false,
        has_speed: false,
        fast: false,
        model: Some("claude-opus-4-8".into()),
        rolled: false,
        timing: None,
    };
    let replay_entry = CachedEntry {
        cost_usd: 9.0,
        input: 9_000,
        is_sidechain: true,
        ..main_entry.clone()
    };
    let mut cache = SpendingDiskCache {
        files: HashMap::from([
            cached_file(&main, vec![main_entry]),
            cached_file(&replay, vec![replay_entry]),
        ]),
        ..Default::default()
    };
    let files: Vec<SpendingFile> = vec![
        spending_file(claude_adapter(), main.clone()),
        spending_file(claude_adapter(), replay.clone()),
    ];

    assert!(compact_spending_cache(&mut cache, &files, NOW_SECS));
    let counted = dedup_cached_entries(&files, &cache).into_counted();
    let spending = aggregate_spending(&files, &cache, &counted, NOW_SECS, &HeadlineSpec::default());

    assert_eq!(spending.total.year.usd, 1.0);
    assert_eq!(spending.total.year.tokens, 15);
    assert_eq!(
        cache
            .files
            .values()
            .flat_map(|file| &file.entries)
            .filter(|entry| entry.rolled)
            .count(),
        1
    );

    let file = PathBuf::from("/x/claude.jsonl");
    let old_main = CachedEntry {
        ts_secs: NOW_SECS - 40 * 86_400,
        cost_usd: 1.0,
        input: 10,
        output: 5,
        cache_write: 0,
        cache_read: 0,
        tool_calls: Default::default(),
        message_id: Some("msg-1".into()),
        request_id: Some("req-1".into()),
        dedup_key: None,
        thread_id: None,
        is_sidechain: false,
        has_speed: false,
        fast: false,
        model: Some("claude-opus-4-8".into()),
        rolled: false,
        timing: None,
    };
    let recent_replay = CachedEntry {
        ts_secs: NOW_SECS - RAW_RETAIN_SECS + 86_400,
        cost_usd: 9.0,
        input: 9_000,
        is_sidechain: true,
        ..old_main.clone()
    };
    let mut cache = SpendingDiskCache {
        files: HashMap::from([cached_file(&file, vec![old_main, recent_replay])]),
        ..Default::default()
    };
    let files: Vec<SpendingFile> = vec![spending_file(claude_adapter(), file.clone())];

    assert!(!compact_spending_cache(&mut cache, &files, NOW_SECS));
    let counted = dedup_cached_entries(&files, &cache).into_counted();
    let spending = aggregate_spending(&files, &cache, &counted, NOW_SECS, &HeadlineSpec::default());

    assert_eq!(spending.total.year.usd, 1.0);
    assert!(
        cache.files[&file.to_string_lossy().into_owned()]
            .entries
            .iter()
            .all(|entry| !entry.rolled)
    );
}

#[test]
fn cache_compaction_evicts_dead_file_records() {
    let dir = TempDir::new().unwrap();
    let old_mtime = NOW_SECS - WIDEST_SPEND_WINDOW_SECS - SKIP_PARSE_MARGIN_SECS - 10;
    let recent_mtime = NOW_SECS - 60;
    let discovered_old = write_jsonl(dir.path(), "old.jsonl", &[]);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&discovered_old)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(old_mtime))
        .unwrap();
    let discovered_stat = crate::agents::TranscriptStat::from_path(&discovered_old).unwrap();
    let discovered_len = discovered_stat.len;
    let deleted_old = dir.path().join("deleted.jsonl");
    let recent_absent = dir.path().join("recent.jsonl");
    let discovered_key = discovered_old.to_string_lossy().into_owned();
    let deleted_key = deleted_old.to_string_lossy().into_owned();
    let recent_key = recent_absent.to_string_lossy().into_owned();
    let mut cache = SpendingDiskCache {
        files: HashMap::from([
            (
                discovered_key.clone(),
                FileCacheEntry {
                    stat: discovered_stat,
                    cursor: SpendCursor::new(discovered_len),
                    origin_path: None,
                    entries: Vec::new(),
                    unknown_models: BTreeMap::new(),
                },
            ),
            (
                deleted_key.clone(),
                FileCacheEntry {
                    stat: crate::agents::TranscriptStat {
                        mtime_secs: i64::try_from(old_mtime).unwrap(),
                        ..crate::agents::TranscriptStat::default()
                    },
                    cursor: SpendCursor::default(),
                    origin_path: None,
                    entries: vec![cached_entry(old_mtime, 1.0, "deleted-old")],
                    unknown_models: BTreeMap::new(),
                },
            ),
            (
                recent_key.clone(),
                FileCacheEntry {
                    stat: crate::agents::TranscriptStat {
                        mtime_secs: i64::try_from(recent_mtime).unwrap(),
                        ..crate::agents::TranscriptStat::default()
                    },
                    cursor: SpendCursor::default(),
                    origin_path: None,
                    entries: vec![cached_entry(recent_mtime, 2.0, "recent-absent")],
                    unknown_models: BTreeMap::new(),
                },
            ),
        ]),
        ..Default::default()
    };

    compute_spending(
        &[spending_file(claude_adapter(), discovered_old)],
        &mut cache,
        &PriceBook::default(),
        NOW_SECS,
    );

    assert!(cache.dirty);
    assert!(!cache.files.contains_key(&discovered_key));
    assert!(!cache.files.contains_key(&deleted_key));
    assert!(cache.files.contains_key(&recent_key));
}

#[test]
fn cache_compaction_keeps_rows_two_sessions_share_raw() {
    let project = Path::new("/repo/project");
    let source = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let fork = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let source_path = PathBuf::from(format!("/projects/slug/{source}.jsonl"));
    let fork_path = PathBuf::from(format!("/projects/slug/{fork}.jsonl"));
    let mut shared = cached_entry(NOW_SECS - 10 * 86_400, 9.0, "");
    shared.thread_id = None;
    shared.message_id = Some("msg-shared".into());
    shared.request_id = Some("req-shared".into());
    let own = CachedEntry {
        ts_secs: NOW_SECS,
        cost_usd: 1.0,
        message_id: Some("msg-own".into()),
        request_id: Some("req-own".into()),
        ..shared.clone()
    };
    let scope = SpendScope::from_roots(Some(project), &[]);
    for source_first in [true, false] {
        let mut cache = SpendingDiskCache {
            version: SPENDING_CACHE_VERSION,
            files: HashMap::from([
                cached_file_with_origin(&source_path, project, vec![shared.clone()]),
                cached_file_with_origin(&fork_path, project, vec![shared.clone(), own.clone()]),
            ]),
            ..Default::default()
        };
        let mut files = vec![
            spending_file(claude_adapter(), source_path.clone()),
            spending_file(claude_adapter(), fork_path.clone()),
        ];
        if !source_first {
            files.reverse();
        }

        compact_spending_cache(&mut cache, &files, NOW_SECS);
        let scoped = compute_scoped_spending_checked(
            &files,
            &cache,
            &[],
            &scope,
            NOW_SECS,
            &HeadlineSpec::default(),
        );

        assert!(
            cache
                .files
                .values()
                .flat_map(|file| &file.entries)
                .all(|entry| !entry.rolled)
        );
        assert_eq!(
            scoped.live_baselines,
            BTreeMap::from([(format!("claude:{fork}"), 10.0)])
        );
        assert_eq!(scoped.tally.year.usd, 10.0);
    }
}

#[test]
fn cache_compaction_preserves_old_native_thread_sessions() {
    let file = PathBuf::from("/x/opencode.db");
    let mut cache = SpendingDiskCache {
        files: HashMap::from([cached_file(
            &file,
            vec![
                cached_entry(NOW_SECS - 40 * 86_400, 1.0, "session-a"),
                cached_entry(NOW_SECS - 40 * 86_400 + 60, 2.0, "session-b"),
            ],
        )]),
        ..Default::default()
    };
    let files: Vec<SpendingFile> = vec![spending_file(opencode_adapter(), file)];

    assert!(compact_spending_cache(&mut cache, &files, NOW_SECS));
    let counted = dedup_cached_entries(&files, &cache).into_counted();
    let spending = aggregate_spending(&files, &cache, &counted, NOW_SECS, &HeadlineSpec::default());

    assert_eq!(spending.total.year.sessions, 2);
    assert_eq!(spending.by_provider["opencode"].year.sessions, 2);
}

#[test]
fn cache_compaction_keeps_old_raw_row_when_another_present_file_holds_in_window_copy() {
    let project = PathBuf::from("/projects/slug");
    let id = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    let main = project.join(format!("{id}.jsonl"));
    let subagent = project.join(id).join("subagents/agent-worker.jsonl");
    let mut old_retained = cached_entry(NOW_SECS - 40 * 86_400, 1.0, "");
    old_retained.thread_id = None;
    old_retained.message_id = Some("msg-shared-recent".into());
    old_retained.request_id = Some("req-1".into());
    old_retained.model = Some("claude-opus-4-8".into());
    let mut old_compactable = cached_entry(NOW_SECS - 40 * 86_400, 2.0, "");
    old_compactable.thread_id = None;
    old_compactable.message_id = Some("msg-old-only".into());
    old_compactable.request_id = Some("req-2".into());
    old_compactable.model = Some("claude-opus-4-8".into());
    let mut recent_copy = old_retained.clone();
    recent_copy.ts_secs = NOW_SECS - RAW_RETAIN_SECS + 86_400;
    recent_copy.cost_usd = 9.0;
    recent_copy.input = 9_000;
    recent_copy.is_sidechain = true;
    let mut cache = SpendingDiskCache {
        files: HashMap::from([
            cached_file(&main, vec![old_retained.clone(), old_compactable]),
            cached_file(&subagent, vec![recent_copy.clone()]),
        ]),
        ..Default::default()
    };
    let files = vec![
        spending_file(claude_adapter(), main.clone()),
        spending_file(claude_adapter(), subagent.clone()),
    ];

    assert!(compact_spending_cache(&mut cache, &files, NOW_SECS));
    let main_entries = &cache.files[&main.to_string_lossy().into_owned()].entries;
    assert_eq!(main_entries.len(), 2);
    assert!(!main_entries[0].rolled);
    assert_eq!(
        main_entries[0].message_id.as_deref(),
        Some("msg-shared-recent")
    );
    assert!(main_entries[1].rolled);
    assert_eq!(main_entries[1].cost_usd, 2.0);
    assert_eq!(
        cache.files[&subagent.to_string_lossy().into_owned()].entries,
        vec![recent_copy]
    );
    let counted = dedup_cached_entries(&files, &cache).into_counted();
    let spending = aggregate_spending(&files, &cache, &counted, NOW_SECS, &HeadlineSpec::default());
    assert_eq!(spending.total.year.usd, 3.0);

    let encoded = serde_json::to_value(&cache.files).unwrap();
    assert!(!compact_spending_cache(&mut cache, &files, NOW_SECS));
    assert_eq!(serde_json::to_value(&cache.files).unwrap(), encoded);
}

#[test]
fn cache_compaction_keeps_old_raw_row_when_absent_file_holds_matching_key() {
    let present_claude = PathBuf::from("/x/present-claude.jsonl");
    let absent_claude = PathBuf::from("/x/absent-claude.jsonl");
    let present_codex = PathBuf::from("/x/present-codex.jsonl");
    let absent_codex = PathBuf::from("/x/absent-codex.jsonl");

    let mut old_claude = cached_entry(NOW_SECS - 40 * 86_400, 1.0, "sess-c");
    old_claude.message_id = Some("msg-absent".into());
    old_claude.request_id = Some("req-absent".into());
    let mut absent_claude_row = old_claude.clone();
    absent_claude_row.ts_secs = NOW_SECS - 20 * 86_400;

    let mut old_codex = cached_entry(NOW_SECS - 40 * 86_400, 2.0, "sess-x");
    old_codex.dedup_key = Some("codex:absent-key".into());
    let mut absent_codex_row = old_codex.clone();
    absent_codex_row.ts_secs = NOW_SECS - 20 * 86_400;

    let mut cache = SpendingDiskCache {
        files: HashMap::from([
            cached_file(&present_claude, vec![old_claude.clone()]),
            cached_file(&absent_claude, vec![absent_claude_row]),
            cached_file(&present_codex, vec![old_codex.clone()]),
            cached_file(&absent_codex, vec![absent_codex_row]),
        ]),
        ..Default::default()
    };
    let files = vec![
        spending_file(claude_adapter(), present_claude.clone()),
        spending_file(codex_adapter(), present_codex.clone()),
    ];

    assert!(!compact_spending_cache(&mut cache, &files, NOW_SECS));
    assert_eq!(
        cache.files[&present_claude.to_string_lossy().into_owned()].entries,
        vec![old_claude.clone()]
    );
    assert_eq!(
        cache.files[&present_codex.to_string_lossy().into_owned()].entries,
        vec![old_codex]
    );

    let mut expired = cached_entry(NOW_SECS - 400 * 86_400, 9.0, "sess-c");
    expired.rolled = true;
    cache
        .files
        .get_mut(&present_claude.to_string_lossy().into_owned())
        .unwrap()
        .entries
        .push(expired);
    assert!(compact_spending_cache(&mut cache, &files, NOW_SECS));
    assert_eq!(
        cache.files[&present_claude.to_string_lossy().into_owned()].entries,
        vec![old_claude]
    );
}

#[test]
fn cache_compaction_reorders_raw_rows_appended_behind_rollups() {
    let file = PathBuf::from("/x/resumed.jsonl");
    let mut rolled_day1 = cached_entry(NOW_SECS - 40 * 86_400, 1.0, "sess");
    rolled_day1.model = Some("claude-opus-4-8".into());
    rolled_day1.rolled = true;
    let mut recent_raw = cached_entry(NOW_SECS - 86_400, 2.0, "sess");
    recent_raw.message_id = Some("msg-recent".into());
    recent_raw.model = Some("claude-opus-4-8".into());

    let mut cache = SpendingDiskCache {
        files: HashMap::from([cached_file(
            &file,
            vec![rolled_day1.clone(), recent_raw.clone()],
        )]),
        ..Default::default()
    };
    let files = vec![spending_file(claude_adapter(), file.clone())];
    let key = file.to_string_lossy().into_owned();

    assert!(!compact_spending_cache(&mut cache, &files, NOW_SECS));
    assert_eq!(
        cache.files[&key].entries,
        vec![recent_raw.clone(), rolled_day1.clone()]
    );
    assert!(!compact_spending_cache(&mut cache, &files, NOW_SECS));
    assert_eq!(
        cache.files[&key].entries,
        vec![recent_raw.clone(), rolled_day1.clone()]
    );

    let mut rolled_day2 = cached_entry(NOW_SECS - 39 * 86_400, 3.0, "sess");
    rolled_day2.model = Some("claude-opus-4-8".into());
    rolled_day2.rolled = true;
    let mut rolled_day1_dup = rolled_day1.clone();
    rolled_day1_dup.cost_usd = 4.0;
    cache.files.get_mut(&key).unwrap().entries = vec![
        recent_raw.clone(),
        rolled_day2.clone(),
        rolled_day1.clone(),
        rolled_day1_dup,
    ];
    assert!(compact_spending_cache(&mut cache, &files, NOW_SECS));
    let entries = &cache.files[&key].entries;
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0], recent_raw);
    assert!(entries[1].rolled);
    assert_eq!(entries[1].ts_secs / 86_400, rolled_day1.ts_secs / 86_400);
    assert_eq!(entries[1].cost_usd, 5.0);
    assert_eq!(entries[2], rolled_day2);
}
