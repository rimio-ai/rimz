use std::collections::HashMap;
use std::fs::File;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tempfile::tempdir;

use super::super::cache::{FileCacheEntry, SpendingDiskCache};
use super::super::discovery::{SpendingDiscoveryIndex, SpendingSource, SpendingSourceTree};
use super::super::{SKIP_PARSE_MARGIN_SECS, WIDEST_SPEND_WINDOW_SECS};
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn recursive(root: &std::path::Path) -> SpendingSource {
    SpendingSource::group(vec![SpendingSourceTree::new(root, "**/*.jsonl").unwrap()])
}

#[test]
fn catalog_logins_discover_separate_homes_and_deduplicate_shared_paths() {
    use crate::agents::LoginCatalog;
    use crate::config::{AccountsConfig, NamedAccount};
    use crate::ids::LoginKey;
    use std::collections::BTreeMap;

    let dir = tempdir().unwrap();
    let native = dir.path().join("native");
    let work = dir.path().join("work");
    let native_file = native.join("projects/project/native.jsonl");
    let work_file = work.join("projects/project/work.jsonl");
    for path in [&native_file, &work_file] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let accounts = AccountsConfig {
        claude: BTreeMap::from([(
            "work".parse().unwrap(),
            NamedAccount {
                home: Some(work.clone()),
                history: crate::config::AccountHistory::Standalone,
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let catalog = LoginCatalog::from_config(&accounts).unwrap();
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let logins = |ambient: &BTreeMap<String, String>| {
        catalog
            .all()
            .filter(|login| login.kind().as_str() == "claude")
            .map(|login| (login.clone(), adapter, login.env(ambient)))
            .collect::<Vec<_>>()
            .into_iter()
    };
    let mut ambient = BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        native.to_string_lossy().into_owned(),
    )]);
    let mut index = SpendingDiscoveryIndex::default();
    let files = index.discover(logins(&ambient), now_secs());
    assert_eq!(files.len(), 2);
    assert!(
        files.iter().any(|file| file.path == work_file
            && file.login == "claude@work".parse::<LoginKey>().unwrap())
    );
    assert!(files.iter().any(|file| file.path == native_file
        && file.login == LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"))));

    ambient.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        work.to_string_lossy().into_owned(),
    );
    let files = index.discover(logins(&ambient), now_secs());
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, work_file);
    assert_eq!(files[0].login, "claude@work".parse::<LoginKey>().unwrap());
}

#[test]
fn pool_bases_count_shared_history_once_and_a_standalone_home_apart() {
    use crate::agents::LoginCatalog;

    let dir = tempdir().unwrap();
    let native = dir.path().join("native");
    let work = dir.path().join("work");
    let solo = dir.path().join("solo");
    let native_file = native.join("projects/project/native.jsonl");
    let solo_file = solo.join("projects/project/solo.jsonl");
    for path in [&native_file, &solo_file] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    std::fs::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(native.join("projects"), work.join("projects")).unwrap();
    let accounts = toml::from_str(&format!(
        "[claude.work]\nhome = {work:?}\n[claude.solo]\nhome = {solo:?}\nhistory = \"standalone\"\n"
    ))
    .unwrap();
    let catalog = LoginCatalog::from_config(&accounts).unwrap();
    let walk = |ambient: &[(&str, &std::path::Path)]| {
        let ambient = ambient
            .iter()
            .map(|(key, path)| ((*key).to_owned(), path.to_string_lossy().into_owned()))
            .collect();
        let bases = super::super::discovery::pool_bases(&catalog, &ambient)
            .into_iter()
            .filter(|(login, ..)| login.kind().as_str() == "claude");
        let mut files: Vec<_> = SpendingDiscoveryIndex::default()
            .discover(bases, now_secs())
            .into_iter()
            .map(|file| (file.login.to_string(), file.path))
            .collect();
        files.sort();
        files
    };
    let expected = [
        ("claude@default".to_owned(), native_file),
        ("claude@solo".to_owned(), solo_file),
    ];
    assert_eq!(walk(&[("CLAUDE_CONFIG_DIR", &native)]), expected);
    // From a pane on an account, the export names that account's home and
    // `default` is still the provider's own.
    std::fs::rename(&native, dir.path().join(".claude")).unwrap();
    std::fs::remove_file(work.join("projects")).unwrap();
    std::os::unix::fs::symlink(dir.path().join(".claude/projects"), work.join("projects")).unwrap();
    let expected = [
        (
            "claude@default".to_owned(),
            dir.path().join(".claude/projects/project/native.jsonl"),
        ),
        expected[1].clone(),
    ];
    for pane_home in [&solo, &work] {
        assert_eq!(
            walk(&[("HOME", dir.path()), ("CLAUDE_CONFIG_DIR", pane_home)]),
            expected,
            "{}",
            pane_home.display()
        );
    }
}

#[test]
fn pool_bases_count_shared_antigravity_history_once_and_standalone_apart() {
    use crate::agents::LoginCatalog;

    let dir = tempdir().unwrap();
    let default_home = dir.path().join(".gemini/antigravity-cli");
    let work = dir.path().join("work");
    let solo = dir.path().join("solo");
    let default_tx = default_home.join("brain/s1/.system_generated/logs/transcript_full.jsonl");
    let solo_tx = solo.join("brain/s2/.system_generated/logs/transcript_full.jsonl");
    for path in [&default_tx, &solo_tx] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    std::fs::create_dir_all(&work).unwrap();
    let accounts = toml::from_str(&format!(
        "[antigravity.work]\nhome = {work:?}\n[antigravity.solo]\nhome = {solo:?}\nhistory = \"standalone\"\n"
    ))
    .unwrap();
    let catalog = LoginCatalog::from_config(&accounts).unwrap();
    let walk = |ambient: &[(&str, &std::path::Path)]| {
        let ambient = ambient
            .iter()
            .map(|(key, path)| ((*key).to_owned(), path.to_string_lossy().into_owned()))
            .collect();
        let bases = super::super::discovery::pool_bases(&catalog, &ambient)
            .into_iter()
            .filter(|(login, ..)| login.kind().as_str() == "antigravity");
        let mut files: Vec<_> = SpendingDiscoveryIndex::default()
            .discover(bases, now_secs())
            .into_iter()
            .map(|file| (file.login.to_string(), file.path))
            .collect();
        files.sort();
        files
    };
    let expected = [
        ("antigravity@default".to_owned(), default_tx),
        ("antigravity@solo".to_owned(), solo_tx),
    ];
    assert_eq!(walk(&[("HOME", dir.path())]), expected);
    assert_eq!(
        walk(&[("HOME", dir.path()), ("RIMZ_ANTIGRAVITY_LOGIN_HOME", &work)]),
        expected
    );
    assert_eq!(
        walk(&[("HOME", dir.path()), ("RIMZ_ANTIGRAVITY_HOME", &solo)]),
        expected
    );
}

#[test]
fn pool_bases_count_named_grok_accounts_under_their_own_homes() {
    use crate::agents::LoginCatalog;

    let dir = tempdir().unwrap();
    let default_home = dir.path().join(".grok");
    let work = dir.path().join("grok-work");
    let default_usage = default_home.join("agent-host/sessions/s1/usage.json");
    let work_usage = work.join("agent-host/sessions/s2/usage.json");
    for path in [&default_usage, &work_usage] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let accounts = toml::from_str(&format!("[grok.work]\nhome = {work:?}\n")).unwrap();
    let catalog = LoginCatalog::from_config(&accounts).unwrap();
    let walk = |ambient: &[(&str, &std::path::Path)]| {
        let ambient = ambient
            .iter()
            .map(|(key, path)| ((*key).to_owned(), path.to_string_lossy().into_owned()))
            .collect();
        let bases = super::super::discovery::pool_bases(&catalog, &ambient)
            .into_iter()
            .filter(|(login, ..)| login.kind().as_str() == "grok");
        let mut files: Vec<_> = SpendingDiscoveryIndex::default()
            .discover(bases, now_secs())
            .into_iter()
            .map(|file| (file.login.to_string(), file.path))
            .collect();
        files.sort();
        files
    };
    let expected = [
        ("grok@default".to_owned(), default_usage),
        ("grok@work".to_owned(), work_usage),
    ];
    assert_eq!(walk(&[("HOME", dir.path())]), expected);
    assert_eq!(
        walk(&[("HOME", dir.path()), ("GROK_HOME", &work)]),
        expected
    );
}

#[test]
fn codex_legacy_walk_skips_a_set_aside_tree() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("solo");
    let kept = home.join("rollout.jsonl");
    let aside = home.join(".rimz-aside/20261002T000000Z/sessions/old.jsonl");
    for path in [&kept, &aside] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let login = crate::agents::ProviderLogin::named(
        crate::ids::AgentKind::new_unchecked("codex"),
        "solo".parse().unwrap(),
        home,
    )
    .unwrap();
    let adapter = crate::agents::definition_by_kind("codex").unwrap();
    let files = SpendingDiscoveryIndex::default().discover(
        std::iter::once((login.clone(), adapter, login.env(&Default::default()))),
        now_secs(),
    );
    let paths: Vec<_> = files.into_iter().map(|file| file.path).collect();
    assert_eq!(paths, [kept]);
}

#[test]
fn warm_discovery_reuses_unchanged_directories_and_finds_changed_frontier() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("sessions");
    let first = root.join("project/session/first.jsonl");
    std::fs::create_dir_all(first.parent().unwrap()).unwrap();
    std::fs::write(&first, "{}\n").unwrap();
    let source = recursive(&root);
    let now = now_secs();
    let mut index = SpendingDiscoveryIndex::default();

    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now),
        std::slice::from_ref(&first)
    );
    let cold = index.stats_for_test();
    assert!(cold.read_dirs >= 3);
    assert_eq!(cold.candidate_stats, 1);
    assert_eq!(cold.materializations, 1);

    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now),
        std::slice::from_ref(&first)
    );
    let warm = index.stats_for_test();
    assert_eq!(warm.read_dirs, 0);
    assert_eq!(warm.candidate_stats, 0);
    assert_eq!(warm.materializations, 0);

    let second = root.join("project/session/deeper/second.jsonl");
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::write(&second, "{}\n").unwrap();
    File::open(first.parent().unwrap())
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now),
        [second.clone(), first.clone()]
    );
    assert!(index.stats_for_test().read_dirs > 0);
    assert_eq!(index.stats_for_test().materializations, 1);

    std::fs::remove_file(&first).unwrap();
    File::open(first.parent().unwrap())
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(2))
        .unwrap();
    assert_eq!(index.discover_sources_for_test(vec![source], now), [second]);
}

#[test]
fn transient_root_failure_retains_prior_subtree_for_retry() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("sessions");
    let file = root.join("session.jsonl");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    let source = recursive(&root);
    let mut index = SpendingDiscoveryIndex::default();
    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now_secs()),
        std::slice::from_ref(&file)
    );

    let parked = dir.path().join("sessions-parked");
    std::fs::rename(&root, &parked).unwrap();
    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now_secs()),
        std::slice::from_ref(&file),
        "an unreadable provider root is not authoritative empty discovery"
    );
    std::fs::rename(&parked, &root).unwrap();
    assert_eq!(
        index.discover_sources_for_test(vec![source], now_secs()),
        [file]
    );
}

#[test]
fn exact_source_deletion_is_authoritative() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("spend.jsonl");
    std::fs::write(&file, "{}\n").unwrap();
    let source = SpendingSource::exact(&file);
    let mut index = SpendingDiscoveryIndex::default();
    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now_secs()),
        std::slice::from_ref(&file)
    );

    std::fs::remove_file(&file).unwrap();
    index.force_complete_for_test();
    assert!(
        index
            .discover_sources_for_test(vec![source], now_secs())
            .is_empty()
    );
    assert!(index.last_scan_authoritative());
}

#[test]
fn retired_file_stays_pruned_until_complete_reconciliation() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("sessions");
    let file = root.join("project/session.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "old\n").unwrap();
    let now = now_secs();
    let old = UNIX_EPOCH
        + Duration::from_secs(
            now.saturating_sub(WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS + 10),
        );
    File::open(&file).unwrap().set_modified(old).unwrap();
    let source = recursive(&root);
    let mut index = SpendingDiscoveryIndex::default();

    assert!(
        index
            .discover_sources_for_test(vec![source.clone()], now)
            .is_empty()
    );
    assert_eq!(index.stats_for_test().candidate_stats, 1);

    std::fs::write(&file, "recent and longer\n").unwrap();
    assert!(
        index
            .discover_sources_for_test(vec![source.clone()], now)
            .is_empty(),
        "an in-place write below a pruned branch waits for reconciliation"
    );
    assert_eq!(index.stats_for_test().candidate_stats, 0);

    index.force_complete_for_test();
    assert_eq!(index.discover_sources_for_test(vec![source], now), [file]);
}

#[test]
fn cursor_mtime_retires_active_files_without_rediscovery_stats() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("sessions");
    let file = root.join("session.jsonl");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    let source = recursive(&root);
    let now = now_secs();
    let mut index = SpendingDiscoveryIndex::default();
    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now),
        std::slice::from_ref(&file)
    );

    index.reconcile(
        &SpendingDiskCache {
            files: HashMap::from([(
                file.to_string_lossy().into_owned(),
                FileCacheEntry {
                    stat: crate::agents::TranscriptStat {
                        mtime_secs: i64::try_from(
                            now.saturating_sub(
                                WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS + 1,
                            ),
                        )
                        .unwrap(),
                        ..Default::default()
                    },
                    cursor: Default::default(),
                    origin_path: None,
                    entries: Vec::new(),
                    unknown_models: Default::default(),
                },
            )]),
            ..Default::default()
        },
        now,
    );
    assert!(
        index
            .discover_sources_for_test(vec![source.clone()], now)
            .is_empty()
    );
    assert_eq!(index.stats_for_test().candidate_stats, 0);
    assert_eq!(index.stats_for_test().materializations, 1);
    assert!(
        index
            .discover_sources_for_test(vec![source], now)
            .is_empty()
    );
    assert_eq!(index.stats_for_test().materializations, 0);
}

#[test]
fn ordered_roots_dedup_by_relative_path_with_first_root_precedence() {
    let dir = tempdir().unwrap();
    let active = dir.path().join("active");
    let archive = dir.path().join("archive");
    let relative = std::path::Path::new("2026/01/02/rollout.jsonl");
    for root in [&active, &archive] {
        std::fs::create_dir_all(root.join(relative).parent().unwrap()).unwrap();
        std::fs::write(root.join(relative), "{}\n").unwrap();
    }
    let source = SpendingSource::group(vec![
        SpendingSourceTree::new(&active, "**/*.jsonl").unwrap(),
        SpendingSourceTree::new(&archive, "**/*.jsonl").unwrap(),
    ]);
    let mut index = SpendingDiscoveryIndex::default();
    assert_eq!(
        index.discover_sources_for_test(vec![source], now_secs()),
        [active.join(relative)]
    );
}

#[test]
fn directory_filter_prunes_unrelated_subtrees() {
    fn outside_sessions(path: &std::path::Path) -> bool {
        path.components()
            .next()
            .is_none_or(|component| component.as_os_str().to_str() != Some("sessions"))
    }

    let dir = tempdir().unwrap();
    let root = dir.path().join("codex");
    let legacy = root.join("legacy/rollout.jsonl");
    let modern = root.join("sessions/2026/01/02/rollout.jsonl");
    for file in [&legacy, &modern] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}\n").unwrap();
    }
    let source = SpendingSource::group(vec![
        SpendingSourceTree::new(&root, "**/*.jsonl")
            .unwrap()
            .filtered("outside-sessions", outside_sessions)
            .descend_filtered("outside-session-dirs", outside_sessions),
    ]);
    let mut index = SpendingDiscoveryIndex::default();

    assert_eq!(
        index.discover_sources_for_test(vec![source], now_secs()),
        [legacy]
    );
    assert_eq!(index.stats_for_test().read_dirs, 2);
}

#[test]
fn codex_old_date_partition_is_pruned_until_complete_scan() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("sessions");
    let old = root.join("2001/01/01/rollout.jsonl");
    let recent = root.join("2099/01/01/rollout.jsonl");
    for file in [&old, &recent] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}\n").unwrap();
    }
    let source = SpendingSource::group(vec![
        SpendingSourceTree::new(&root, "**/*.jsonl")
            .unwrap()
            .codex_dates(),
    ]);
    let mut index = SpendingDiscoveryIndex::default();
    assert_eq!(
        index.discover_sources_for_test(vec![source.clone()], now_secs()),
        std::slice::from_ref(&recent)
    );
    index.force_complete_for_test();
    assert_eq!(
        index.discover_sources_for_test(vec![source], now_secs()),
        [old, recent]
    );
}

#[test]
fn complete_enumeration_keeps_history_beyond_the_warm_horizon() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("sessions");
    let old = root.join("2001/01/01/rollout.jsonl");
    let recent = root.join("2099/01/01/rollout.jsonl");
    for file in [&old, &recent] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}\n").unwrap();
    }
    let source = SpendingSource::group(vec![
        SpendingSourceTree::new(&root, "**/*.jsonl")
            .unwrap()
            .codex_dates(),
    ]);

    assert_eq!(source.complete_files(), [old, recent]);
}

#[test]
fn complete_enumeration_preserves_selection_filters_and_symlink_policy() {
    fn admitted(relative: &std::path::Path) -> bool {
        relative
            .file_name()
            .is_some_and(|name| name == "keep.jsonl")
    }
    fn sessions_only(relative: &std::path::Path) -> bool {
        relative
            .components()
            .next()
            .is_none_or(|component| component.as_os_str() == "sessions")
    }

    let dir = tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    for root in [&first, &second] {
        let keep = root.join("sessions/keep.jsonl");
        std::fs::create_dir_all(keep.parent().unwrap()).unwrap();
        std::fs::write(&keep, "{}\n").unwrap();
        std::fs::write(root.join("sessions/drop.jsonl"), "{}\n").unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(root.join("other/keep.jsonl"), "{}\n").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        first.join("sessions/keep.jsonl"),
        first.join("sessions/link.jsonl"),
    )
    .unwrap();

    let all = SpendingSource::group(vec![
        SpendingSourceTree::new(&first, "**/*.jsonl")
            .unwrap()
            .filtered("keep", admitted)
            .descend_filtered("sessions", sessions_only),
        SpendingSourceTree::new(&second, "**/*.jsonl")
            .unwrap()
            .filtered("keep", admitted)
            .descend_filtered("sessions", sessions_only),
    ]);
    assert_eq!(all.complete_files(), [first.join("sessions/keep.jsonl")]);

    #[cfg(unix)]
    assert_eq!(
        SpendingSource::group(vec![
            SpendingSourceTree::new(first.join("sessions"), "*.jsonl").unwrap(),
        ])
        .complete_files(),
        [
            first.join("sessions/drop.jsonl"),
            first.join("sessions/keep.jsonl"),
        ]
    );
}

#[test]
fn source_fingerprint_is_binary_canonical_and_declaration_complete() {
    fn filter(_: &std::path::Path) -> bool {
        true
    }

    let plain = SpendingSource::group(vec![
        SpendingSourceTree::new("/tmp/root/./sessions", "**/*.jsonl").unwrap(),
    ]);
    let normalized = SpendingSource::group(vec![
        SpendingSourceTree::new("/tmp/root/sessions", "**/*.jsonl").unwrap(),
    ]);
    assert_eq!(plain.fingerprint(), normalized.fingerprint());

    let filtered = SpendingSource::group(vec![
        SpendingSourceTree::new("/tmp/root/sessions", "**/*.jsonl")
            .unwrap()
            .filtered("named-filter", filter),
    ]);
    assert_ne!(normalized.fingerprint(), filtered.fingerprint());
    let empty_named_filter = SpendingSource::group(vec![
        SpendingSourceTree::new("/tmp/root/sessions", "**/*.jsonl")
            .unwrap()
            .filtered("", filter),
    ]);
    assert_ne!(normalized.fingerprint(), empty_named_filter.fingerprint());

    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let left = SpendingSource::exact(std::path::PathBuf::from(OsString::from_vec(vec![0x80])));
        let right = SpendingSource::exact(std::path::PathBuf::from(OsString::from_vec(vec![0x81])));
        assert_ne!(left.fingerprint(), right.fingerprint());
    }
}

#[test]
fn transcript_only_kiro_declares_no_historical_spend_source() {
    assert!(
        crate::agents::definition_by_kind("kiro")
            .expect("Kiro definition")
            .spending_sources(&std::collections::BTreeMap::new())
            .is_empty()
    );
}
