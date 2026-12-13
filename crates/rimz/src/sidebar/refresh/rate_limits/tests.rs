use super::*;

use crate::agents::context::WindowSource;
use crate::ids::WorkspaceId;
use crate::sidebar::test_support::{
    provider_panel, rl_window, rl_window_mins, snapshot_with_panels,
};
use jiff::SignedDuration;

fn login_key(kind: &str) -> LoginKey {
    LoginKey::default_for(crate::ids::AgentKind::new_unchecked(kind))
}

fn runtime() -> (tempfile::TempDir, WorkspaceId, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, workspace, runtime)
}

fn authoritative(mut window: RateLimitWindow) -> RateLimitWindow {
    window.source = WindowSource::Authoritative;
    window
}

#[test]
fn unmetered_alternate_preserves_a_metered_siblings_kind_wide_unknown_episode() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/pi-shared-usage-key"));
    let mut top = provider_panel("pi", Vec::new());
    top.sub_provider = Some("github-copilot".to_owned());
    let mut alternate = provider_panel("pi", Vec::new());
    alternate.sub_provider = Some("anthropic".to_owned());
    alternate.metered = false;
    top.alternates.push(alternate);
    let mut snapshot = snapshot_with_panels(workspace, vec![top]);
    let key = AccountUsageKey::from(login_key("pi"));
    let (first, refresh) = project_rate_limits(
        &mut snapshot,
        &RateLimitsCache::default(),
        &BTreeMap::new(),
        &RoomLoginSet::native(),
        true,
        None,
    );
    assert_eq!(refresh.as_slice(), std::slice::from_ref(&key));
    let first = first.unwrap();
    assert!(
        first.entries.contains_key(&key),
        "an unmetered sibling must not erase the metered credential's usage episode"
    );
    let since = first.entries[&key].unknown_since_ms;
    assert!(since.is_some());
    let (second, refresh) = project_rate_limits(
        &mut snapshot,
        &first,
        &BTreeMap::new(),
        &RoomLoginSet::native(),
        true,
        None,
    );
    assert!(
        refresh.is_empty(),
        "an unchanged unknown episode is not a new refresh"
    );
    assert!(
        second.is_none(),
        "an unchanged unknown episode must neither republish nor drop the metered key"
    );
}

#[test]
fn alternate_windows_project_for_consumers_and_publish_for_producers() {
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/pi-alternates"));
    let scope = ProviderAccountScope::sub_provider("openai", "oauth");
    let mut top = provider_panel("pi", Vec::new());
    top.metered = false;
    let mut alternate = provider_panel("pi", Vec::new());
    alternate.account_scope = scope.clone();
    let usage_key = AccountUsageKey::new(login_key("pi"), scope.clone());
    let window = rl_window(70, Some(fuse_now() + SignedDuration::from_hours(4)));
    let cached = RateLimitsCache {
        entries: BTreeMap::from([(
            usage_key.clone(),
            RateLimitCacheEntry {
                scope,
                limits: AgentRateLimits {
                    windows: vec![window.clone()],
                },
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    top.alternates.push(alternate);
    let empty = RateLimitsCache::default();
    let mut results = Vec::new();
    for producer in [false, true] {
        let mut snapshot = snapshot_with_panels(workspace.clone(), vec![top.clone()]);
        snapshot.now = fuse_now();
        if producer {
            snapshot.providers[0].alternates[0].windows = vec![window.clone()];
        }
        let (next, _) = project_rate_limits(
            &mut snapshot,
            if producer { &empty } else { &cached },
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            producer,
            None,
        );
        results.push((
            snapshot.providers[0].alternates[0].windows.clone(),
            next.and_then(|cache| {
                cache
                    .entries
                    .get(&usage_key)
                    .map(|entry| entry.limits.windows.clone())
            }),
        ));
    }
    assert_eq!(
        results,
        [
            (vec![window.clone()], None),
            (vec![window.clone()], Some(vec![window]))
        ]
    );
}

#[test]
fn scoped_readings_coexist_and_projection_keeps_the_other_credential() {
    let (_dir, workspace, runtime) = runtime();
    let login = login_key("pi");
    let scopes = [
        ProviderAccountScope::sub_provider("anthropic", "oauth"),
        ProviderAccountScope::sub_provider("openai", "oauth"),
    ];
    for (scope, used) in scopes.iter().zip([20, 70]) {
        merge_account_rate_limits(
            &runtime,
            &login,
            AccountUsageIdentity {
                scope: scope.clone(),
                ..Default::default()
            },
            AgentRateLimits {
                windows: vec![rl_window(
                    used,
                    Some(Timestamp::now() + SignedDuration::from_hours(4)),
                )],
            },
        );
    }
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    let json = serde_json::to_value(&cache).unwrap();
    assert_eq!(
        json["entries"].as_object().unwrap().len(),
        2,
        "one reading per credential"
    );
    assert_eq!(
        json["entries"]["pi@default/anthropic/oauth"]["limits"]["windows"][0]["used_percentage"],
        20
    );
    assert_eq!(
        json["entries"]["pi@default/openai/oauth"]["limits"]["windows"][0]["used_percentage"],
        70
    );
    for (scope, used) in scopes.iter().zip([20, 70]) {
        let mut panel = provider_panel("pi", Vec::new());
        panel.account_scope = scope.clone();
        let mut snapshot = snapshot_with_panels(workspace.clone(), vec![panel]);
        refresh_rate_limits(&mut snapshot, &runtime, &RoomLoginSet::native());
        assert_eq!(snapshot.providers[0].windows[0].used_percentage, Some(used));
        assert_eq!(
            read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
                .entries
                .len(),
            2
        );
    }
}

#[test]
fn an_unmetered_credential_does_not_reap_a_sibling_scopes_windows() {
    let (_dir, workspace, runtime) = runtime();
    let login = login_key("pi");
    let scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    merge_account_rate_limits(
        &runtime,
        &login,
        AccountUsageIdentity {
            scope: scope.clone(),
            ..Default::default()
        },
        AgentRateLimits {
            windows: vec![rl_window(20, None)],
        },
    );
    let mut panel = provider_panel("pi", Vec::new());
    panel.metered = false;
    let mut snapshot = snapshot_with_panels(workspace, vec![panel]);
    refresh_rate_limits(&mut snapshot, &runtime, &RoomLoginSet::native());
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .contains_key(&AccountUsageKey::new(login, scope)),
        "an API-key panel cannot evict another credential's quota reading"
    );
}

#[test]
fn unknown_idle_readings_clear_amounts_with_the_percentage() {
    let window: RateLimitWindow = serde_json::from_value(serde_json::json!({
        "used_percentage": 42, "amount": {"used":42,"limit":100}, "duration_mins":300
    }))
    .unwrap();
    let unknown = unknown_idle_window(window);
    assert_eq!(unknown.used_percentage, None);
    assert!(
        serde_json::to_value(unknown)
            .unwrap()
            .get("amount")
            .is_none()
    );
}

#[test]
fn early_reset_detection_excludes_jitter_and_nonrunning_or_nonaccount_windows() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let prior = auth(70, reset, now - SignedDuration::from_secs(100));
    let mut cases = vec![
        (Some(prior.clone()), vec![auth(20, reset, now)], true),
        (
            Some(prior.clone()),
            vec![auth(70, reset + SignedDuration::from_secs(61), now)],
            true,
        ),
        (
            Some(prior.clone()),
            vec![auth(70, reset - SignedDuration::from_secs(61), now)],
            true,
        ),
        (Some(prior.clone()), vec![], true),
        (
            Some(prior.clone()),
            vec![RateLimitWindow {
                resets_at: None,
                ..auth(70, reset, now)
            }],
            true,
        ),
        (
            Some(prior.clone()),
            vec![auth(70, reset + SignedDuration::from_secs(60), now)],
            false,
        ),
        (Some(prior.clone()), vec![auth(70, reset, now)], false),
        (Some(prior.clone()), vec![auth(80, reset, now)], false),
        (None, vec![auth(20, reset, now)], false),
    ];
    for excluded in [
        auth(70, now + SignedDuration::from_secs(60), now),
        auth(0, now + SignedDuration::from_secs(18_000), now),
        RateLimitWindow {
            scope: scoped_window("model", "Model", 70, reset).scope,
            ..prior.clone()
        },
        RateLimitWindow {
            lifted: true,
            ..prior.clone()
        },
        RateLimitWindow {
            duration_mins: None,
            ..prior.clone()
        },
        RateLimitWindow {
            source: WindowSource::BestEffort,
            ..prior.clone()
        },
        RateLimitWindow {
            observed_at: None,
            ..prior.clone()
        },
    ] {
        cases.push((Some(excluded), vec![auth(0, reset, now)], false));
    }
    let expected: Vec<_> = cases.iter().map(|(_, _, expected)| *expected).collect();
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(prior, windows, _)| {
            let entry = prior.map(|window| RateLimitCacheEntry {
                limits: AgentRateLimits {
                    windows: vec![window],
                },
                ..Default::default()
            });
            reset_spotted(entry.as_ref(), &AgentRateLimits { windows }, now)
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn account_reset_stamp_survives_identity_change_repeated_read_and_projection() {
    for move_reset in [false, true] {
        let (_dir, workspace, runtime) = runtime();
        let now = Timestamp::now();
        let reset = now + SignedDuration::from_secs(3_600);
        let key = login_key("claude");
        let old_identity = AccountUsageIdentity {
            account_key: Some("old".into()),
            ..Default::default()
        };
        merge_account_rate_limits(
            &runtime,
            &key,
            old_identity,
            AgentRateLimits {
                windows: vec![auth(70, reset, now)],
            },
        );
        assert_eq!(
            read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
                [&key.clone().into()]
                .reset_spotted_at_ms,
            None
        );
        let identity = AccountUsageIdentity {
            account_key: Some("new".into()),
            ..Default::default()
        };
        let incoming = AgentRateLimits {
            windows: vec![auth(
                if move_reset { 70 } else { 20 },
                if move_reset {
                    reset + SignedDuration::from_secs(120)
                } else {
                    reset
                },
                now,
            )],
        };
        merge_account_rate_limits(&runtime, &key, identity.clone(), incoming.clone());
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        let stamp = cache.entries[&key.clone().into()].reset_spotted_at_ms;
        assert!(
            stamp.is_some(),
            "both early-reset signatures stamp the login"
        );
        merge_account_rate_limits(&runtime, &key, identity, incoming.clone());
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        assert_eq!(
            cache.entries[&key.clone().into()].reset_spotted_at_ms,
            stamp
        );
        let mut frame = snapshot_with_panels(
            workspace.clone(),
            vec![provider_panel("claude", incoming.windows.clone())],
        );
        frame.now = now;
        let (next, _) = project_rate_limits(
            &mut frame,
            &cache,
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            true,
            None,
        );
        assert!(next.is_none());
        let mut updated = incoming.windows;
        updated[0].used_percentage = Some(80);
        let mut frame = snapshot_with_panels(workspace, vec![provider_panel("claude", updated)]);
        frame.now = now;
        let (next, _) = project_rate_limits(
            &mut frame,
            &cache,
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            true,
            None,
        );
        assert_eq!(
            next.unwrap().entries[&key.clone().into()].reset_spotted_at_ms,
            stamp
        );
    }
}

#[test]
fn projection_preserves_entry_identity_and_old_bound_truth() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let old = AgentRateLimits {
        windows: vec![auth(60, reset, now)],
    };
    let bound = AgentRateLimits {
        windows: vec![auth(40, reset, now)],
    };
    let live = AgentRateLimits {
        windows: vec![auth(80, reset, now)],
    };
    for prior in [None]
        .into_iter()
        .chain([false, true].into_iter().flat_map(|account| {
            let old = &old;
            let bound = &bound;
            [false, true].map(move |has_bound| {
                Some(RateLimitCacheEntry {
                    account_key: account.then(|| "account".to_owned()),
                    limits: old.clone(),
                    bound_limits: has_bound.then(|| bound.clone()),
                    unknown_since_ms: Some(123),
                    ..Default::default()
                })
            })
        }))
    {
        let mut cached = RateLimitsCache::default();
        if let Some(entry) = &prior {
            cached
                .entries
                .insert(login_key("claude").into(), entry.clone());
        }
        let mut frame = snapshot_with_panels(
            WorkspaceId::from_project_root(Path::new("/persist")),
            vec![provider_panel("claude", live.windows.clone())],
        );
        frame.now = now;
        let (next, refresh) = project_rate_limits(
            &mut frame,
            &cached,
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            true,
            None,
        );
        let expected = RateLimitCacheEntry {
            reset_spotted_at_ms: None,
            scope: Default::default(),
            account_key: prior.as_ref().and_then(|entry| entry.account_key.clone()),
            limits: live.clone(),
            bound_limits: prior.as_ref().and_then(|entry| {
                entry
                    .bound_limits
                    .clone()
                    .or_else(|| entry.account_key.as_ref().map(|_| old.clone()))
            }),
            pending: vec![],
            unknown_since_ms: None,
        };
        assert!(next.unwrap().entries[&login_key("claude").into()] == expected);
        assert_eq!(frame.providers[0].windows, live.windows);
        assert!(refresh.is_empty());
    }
}

#[test]
fn projection_trace_keeps_key_order_and_snapshot_clock_for_both_roles() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let cached_only = scoped_window("cached", "Cached", 40, reset);
    let live_only = scoped_window("live", "Live", 20, reset);
    let both = auth(80, reset, now);
    let cached = kind_wide_cache(
        1,
        BTreeMap::from([(
            "claude".to_owned(),
            AgentRateLimits {
                windows: vec![cached_only.clone(), auth(60, reset, now)],
            },
        )]),
        BTreeMap::new(),
    );
    for producer in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trace.jsonl");
        let mut frame = snapshot_with_panels(
            WorkspaceId::from_project_root(Path::new("/trace")),
            vec![provider_panel(
                "claude",
                vec![live_only.clone(), both.clone()],
            )],
        );
        frame.now = now;
        project_rate_limits(
            &mut frame,
            &cached,
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            producer,
            Some(&path),
        );
        let records: Vec<serde_json::Value> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let expected: Vec<_> = [(&both, true), (&cached_only, false), (&live_only, true)]
            .into_iter()
            .map(|(window, live)| {
                serde_json::json!({
                    "ts": now.to_string(),
                    "kind": "claude",
                    "scope_id": window.scope.as_ref().map(|scope| &scope.id),
                    "duration_mins": window.duration_mins,
                    "live": live.then(|| serde_json::json!({
                        "used_percentage": window.used_percentage,
                        "resets_at": reset.to_string(),
                        "observed_at": window.observed_at.map(|stamp| stamp.to_string()),
                        "source": "authoritative",
                    })),
                    "truth_used_percentage": window.used_percentage,
                    "truth_resets_at": reset.to_string(),
                })
            })
            .collect();
        assert_eq!(records, expected);
    }
}

#[test]
fn unmetered_projection_drops_only_its_login_without_trace_or_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trace.jsonl");
    let other: LoginKey = "claude@work".parse().unwrap();
    let entry = RateLimitCacheEntry {
        limits: AgentRateLimits {
            windows: vec![rl_window(60, None)],
        },
        ..Default::default()
    };
    let cached = RateLimitsCache {
        entries: BTreeMap::from([
            (login_key("claude").into(), entry.clone()),
            (other.clone().into(), entry),
        ]),
        ..Default::default()
    };
    let mut panel = provider_panel("claude", vec![rl_window(80, None)]);
    panel.metered = false;
    let mut frame = snapshot_with_panels(WorkspaceId::from_project_root(dir.path()), vec![panel]);
    let (next, refresh) = project_rate_limits(
        &mut frame,
        &cached,
        &BTreeMap::new(),
        &RoomLoginSet::native(),
        true,
        Some(&path),
    );
    assert!(
        next.unwrap().entries
            == BTreeMap::from([(
                other.clone().into(),
                cached.entries[&other.clone().into()].clone()
            )])
    );
    assert!(frame.providers[0].windows.is_empty());
    assert!(refresh.is_empty());
    assert!(!path.exists());
}

#[test]
fn consumer_reset_and_unknown_transitions_never_persist_or_refresh() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let cached = kind_wide_cache(
        1,
        BTreeMap::from([(
            "claude".to_owned(),
            AgentRateLimits {
                windows: vec![auth(60, reset, now)],
            },
        )]),
        BTreeMap::new(),
    );
    for (cache, windows) in [
        (
            cached,
            vec![auth(10, reset + SignedDuration::from_secs(3_600), now)],
        ),
        (RateLimitsCache::default(), vec![]),
    ] {
        for producer in [false, true] {
            let mut frame = snapshot_with_panels(
                WorkspaceId::from_project_root(Path::new("/consumer")),
                vec![provider_panel("claude", windows.clone())],
            );
            frame.now = now;
            let (next, refresh) = project_rate_limits(
                &mut frame,
                &cache,
                &BTreeMap::new(),
                &RoomLoginSet::native(),
                producer,
                None,
            );
            assert_eq!(next.is_some(), producer);
            assert_eq!(
                refresh,
                if producer {
                    vec![login_key("claude").into()]
                } else {
                    vec![]
                }
            );
        }
    }
}

#[test]
fn account_merge_sorts_truth_and_pending_and_prunes_prior_only_keys() {
    let (_dir, _workspace, runtime) = runtime();
    let now = Timestamp::now();
    let reset = now + SignedDuration::from_secs(3_600);
    let prior = ["z", "omitted", "a"].map(|id| scoped_window(id, id, 60, reset));
    let cached = kind_wide_cache(
        1,
        BTreeMap::from([(
            "claude".to_owned(),
            AgentRateLimits {
                windows: prior.into(),
            },
        )]),
        BTreeMap::new(),
    );
    write_rate_limits_cache(&RateLimitsCache::shared_path(&runtime), &cached).unwrap();
    let live = ["z", "a"].map(|id| RateLimitWindow {
        source: WindowSource::BestEffort,
        observed_at: Some(now),
        ..scoped_window(id, id, 2, reset)
    });
    merge_account_rate_limits(
        &runtime,
        &login_key("claude"),
        Default::default(),
        AgentRateLimits {
            windows: live.into(),
        },
    );
    let published = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    let entry = &published.entries[&login_key("claude").into()];
    assert_eq!(
        entry.limits.windows,
        ["a", "z"].map(|id| scoped_window(id, id, 60, reset))
    );
    assert_eq!(
        entry
            .pending
            .iter()
            .map(|refill| (refill.scope_id.as_deref(), refill.used_percentage))
            .collect::<Vec<_>>(),
        vec![(Some("a"), 2), (Some("z"), 2)]
    );
}

#[test]
fn room_publications_preserve_other_logins_and_project_only_their_own_windows() {
    let (dir, workspace, runtime) = runtime();
    let other_workspace = WorkspaceId::from_project_root(&dir.path().join("other"));
    let other_runtime = RuntimePaths::under(other_workspace.clone(), dir.path()).unwrap();
    other_runtime.ensure_dirs().unwrap();
    assert_eq!(
        RateLimitsCache::shared_path(&runtime),
        RateLimitsCache::shared_path(&other_runtime)
    );
    let accounts = toml::from_str("[claude.work]\nhome = \"/srv/rimz-test-work\"\n").unwrap();
    let work_key: LoginKey = "claude@work".parse().unwrap();
    let work = RoomLoginSet::new(
        Some(crate::ids::RoomLogins::from([(work_key.kind.clone(), work_key.name.clone())]).into()),
        Some(crate::agents::LoginCatalog::from_config(&accounts).unwrap()),
        BTreeMap::new(),
    );
    let native = RoomLoginSet::native();
    let mut default_panel = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![rl_window(20, None)])],
    );
    refresh_rate_limits(&mut default_panel, &runtime, &native);
    let mut work_panel = snapshot_with_panels(
        other_workspace.clone(),
        vec![provider_panel("claude", vec![rl_window(70, None)])],
    );
    work_panel.providers[0].account = work_key.name.clone();
    refresh_rate_limits(&mut work_panel, &other_runtime, &work);
    let cached = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cached.entries[&login_key("claude").into()].limits.windows[0].used_percentage,
        Some(20)
    );
    assert_eq!(
        cached.entries[&work_key.clone().into()].limits.windows[0].used_percentage,
        Some(70)
    );
    let mixed = work
        .clone()
        .with_agents(&[crate::sidebar::test_support::root_agent(
            "claude", "native", None,
        )]);
    let mut both = snapshot_with_panels(
        workspace.clone(),
        vec![
            default_panel.providers[0].clone(),
            work_panel.providers[0].clone(),
        ],
    );
    for panel in &mut both.providers {
        panel.windows.clear();
    }
    apply_cached_rate_limits(&mut both, &runtime, &mixed);
    assert_eq!(both.providers[0].windows[0].used_percentage, Some(20));
    assert_eq!(both.providers[1].windows[0].used_percentage, Some(70));
    let unresolved = RoomLoginSet::new(None, None, BTreeMap::new());
    let mut unresolved_panel = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", Vec::new())],
    );
    refresh_rate_limits(&mut unresolved_panel, &runtime, &unresolved);
    assert!(unresolved_panel.providers[0].windows.is_empty());
    assert_eq!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .len(),
        2
    );
    for _ in 0..2 {
        let mut default_panel = snapshot_with_panels(
            workspace.clone(),
            vec![provider_panel("claude", Vec::new())],
        );
        let mut work_panel = snapshot_with_panels(
            other_workspace.clone(),
            vec![provider_panel("claude", Vec::new())],
        );
        refresh_rate_limits(&mut default_panel, &runtime, &native);
        work_panel.providers[0].account = work_key.name.clone();
        refresh_rate_limits(&mut work_panel, &other_runtime, &work);
        assert_eq!(
            default_panel.providers[0].windows[0].used_percentage,
            Some(20)
        );
        assert_eq!(work_panel.providers[0].windows[0].used_percentage, Some(70));
        default_panel.providers[0].windows.clear();
        work_panel.providers[0].windows.clear();
        apply_cached_rate_limits(&mut default_panel, &runtime, &native);
        apply_cached_rate_limits(&mut work_panel, &other_runtime, &work);
        assert_eq!(
            default_panel.providers[0].windows[0].used_percentage,
            Some(20)
        );
        assert_eq!(work_panel.providers[0].windows[0].used_percentage, Some(70));
        assert_eq!(
            read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
                .entries
                .len(),
            2
        );
    }
    let mut logged_out = snapshot_with_panels(workspace, Vec::new());
    refresh_rate_limits(&mut logged_out, &runtime, &native);
    let cached = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert!(!cached.entries.contains_key(&login_key("claude").into()));
    assert!(cached.entries.contains_key(&work_key.clone().into()));
}

fn kind_wide_cache(
    refreshed_at_ms: u64,
    windows: BTreeMap<String, AgentRateLimits>,
    mut pending: BTreeMap<String, Vec<PendingRefill>>,
) -> RateLimitsCache {
    let mut entries = BTreeMap::new();
    for (kind, limits) in windows {
        let entry = RateLimitCacheEntry {
            reset_spotted_at_ms: None,
            scope: Default::default(),
            account_key: None,
            limits,
            bound_limits: None,
            pending: pending.remove(&kind).unwrap_or_default(),
            unknown_since_ms: None,
        };
        entries.insert(login_key(&kind).into(), entry);
    }
    entries.extend(pending.into_iter().map(|(kind, pending)| {
        (
            login_key(&kind).into(),
            RateLimitCacheEntry {
                pending,
                ..Default::default()
            },
        )
    }));
    RateLimitsCache {
        refreshed_at_ms,
        entries,
        ..Default::default()
    }
}

fn cache_window<'a>(
    cache: &'a RateLimitsCache,
    kind: &str,
    key: RateLimitWindowKey,
) -> &'a RateLimitWindow {
    cache.entries[&login_key(kind).into()]
        .limits
        .windows
        .iter()
        .find(|window| window.key() == key)
        .unwrap()
}

fn scoped_window(id: &str, label: &str, used: u8, reset: Timestamp) -> RateLimitWindow {
    RateLimitWindow {
        scope: Some(crate::agents::RateLimitWindowScope {
            id: id.to_owned(),
            label: label.to_owned(),
        }),
        used_percentage: Some(used),
        resets_at: Some(reset),
        source: WindowSource::Authoritative,
        ..Default::default()
    }
}

fn write_claude_windows(runtime: &RuntimePaths, windows: Vec<RateLimitWindow>) {
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(runtime),
        &kind_wide_cache(
            1,
            BTreeMap::from([("claude".to_owned(), AgentRateLimits { windows })]),
            BTreeMap::new(),
        ),
    )
    .unwrap();
}

#[test]
fn scoped_quota_windows_fuse_and_expire_independently() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    let mut producer = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel(
            "plugin",
            vec![
                scoped_window("build_minutes", "bld", 20, future),
                scoped_window("deployments", "dep", 70, future),
            ],
        )],
    );
    refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache_window(
            &cache,
            "plugin",
            RateLimitWindowKey::Scope("build_minutes".to_owned()),
        )
        .used_percentage,
        Some(20)
    );
    assert_eq!(
        cache_window(
            &cache,
            "plugin",
            RateLimitWindowKey::Scope("deployments".to_owned()),
        )
        .used_percentage,
        Some(70)
    );
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &kind_wide_cache(
            2,
            BTreeMap::from([(
                "plugin".to_owned(),
                AgentRateLimits {
                    windows: vec![
                        scoped_window("build_minutes", "bld", 20, past),
                        scoped_window("deployments", "dep", 40, future),
                    ],
                },
            )]),
            BTreeMap::new(),
        ),
    )
    .unwrap();
    let mut consumer = snapshot_with_panels(workspace, vec![provider_panel("plugin", Vec::new())]);
    apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
    let build = consumer.providers[0]
        .windows
        .iter()
        .find(|window| window.key() == RateLimitWindowKey::Scope("build_minutes".to_owned()))
        .unwrap();
    assert_eq!(build.scope.as_ref().unwrap().label, "bld");
    assert_eq!((build.used_percentage, build.resets_at), (None, None));
    let deployments = consumer.providers[0]
        .windows
        .iter()
        .find(|window| window.key() == RateLimitWindowKey::Scope("deployments".to_owned()))
        .unwrap();
    assert_eq!(deployments.scope.as_ref().unwrap().label, "dep");
    assert_eq!(deployments.used_percentage, Some(40));
    assert_eq!(deployments.resets_at, Some(future));
}
#[test]
fn expired_model_sub_cap_is_unknown_while_live_parent_refills() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    let parent = authoritative(rl_window_mins(37, Some(past), 10_080));
    let sub_cap = RateLimitWindow {
        duration_mins: Some(10_080),
        ..scoped_window("model:fable", "Fable", 58, past)
    };
    write_claude_windows(&runtime, vec![parent.clone(), sub_cap]);
    let mut consumer =
        snapshot_with_panels(workspace, vec![provider_panel("claude", vec![parent])]);
    apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
    let windows = &consumer.providers[0].windows;
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].used_percentage, Some(0));
    assert!(windows[0].resets_at.unwrap() > consumer.now);
    assert_eq!(windows[1].used_percentage, None);
    assert_eq!(windows[1].resets_at, None);
}

#[test]
fn producer_persisted_windows_feed_idle_consumers() {
    let (_dir, workspace, runtime) = runtime();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    let mut producer = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![rl_window(60, Some(future))])],
    );
    refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache_window(&cache, "claude", RateLimitWindowKey::Duration(Some(300))).used_percentage,
        Some(60)
    );
    let mut consumer = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
    assert_eq!(consumer.providers[0].windows[0].used_percentage, Some(60));
}

#[test]
fn account_scope_isolates_cached_windows() {
    let (_dir, workspace, runtime) = runtime();
    let international = ProviderAccountScope::sub_provider("alibaba", "international");
    let china = ProviderAccountScope::sub_provider("alibaba", "china");
    let international_key = AccountUsageKey::new(login_key("qwen"), international.clone());
    let china_key = AccountUsageKey::new(login_key("qwen"), china.clone());
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &RateLimitsCache {
            entries: BTreeMap::from([(
                international_key.clone(),
                RateLimitCacheEntry {
                    scope: international.clone(),
                    reset_spotted_at_ms: None,
                    account_key: None,
                    limits: AgentRateLimits {
                        windows: vec![
                            rl_window_mins(20, None, 300),
                            rl_window_mins(40, None, 10_080),
                            rl_window_mins(60, None, 43_200),
                        ],
                    },
                    bound_limits: None,
                    pending: Vec::new(),
                    unknown_since_ms: None,
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let mut matching = provider_panel("qwen", Vec::new());
    matching.account_scope = international.clone();
    let mut matching = snapshot_with_panels(workspace.clone(), vec![matching]);
    apply_cached_rate_limits(&mut matching, &runtime, &RoomLoginSet::native());
    assert_eq!(
        matching.providers[0]
            .windows
            .iter()
            .map(|window| window.duration_mins)
            .collect::<Vec<_>>(),
        [Some(300), Some(10_080), Some(43_200)]
    );
    let mut mismatched = provider_panel("qwen", Vec::new());
    mismatched.account_scope = china.clone();
    let mut mismatched = snapshot_with_panels(workspace.clone(), vec![mismatched]);
    apply_cached_rate_limits(&mut mismatched, &runtime, &RoomLoginSet::native());
    assert!(mismatched.providers[0].windows.is_empty());
    assert_eq!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries[&international_key]
            .scope,
        international
    );

    let mut switched = provider_panel("qwen", vec![rl_window_mins(55, None, 43_200)]);
    switched.account_scope = china.clone();
    let mut switched = snapshot_with_panels(workspace, vec![switched]);
    refresh_rate_limits(&mut switched, &runtime, &RoomLoginSet::native());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(cache.entries[&china_key].scope, china);
    assert_eq!(cache.entries[&china_key].limits.windows.len(), 1);
    assert_eq!(
        cache.entries[&china_key].limits.windows[0].duration_mins,
        Some(43_200)
    );
}
#[test]
fn reset_epoch_invalidates_oauth_usage_throttle() {
    let (_dir, workspace, runtime) = runtime();
    let old_reset = Timestamp::from_second(2_000_000_000).unwrap();
    let new_reset = old_reset + SignedDuration::from_secs(7_200);
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &kind_wide_cache(
            1,
            BTreeMap::from([(
                "codex".to_owned(),
                AgentRateLimits {
                    windows: vec![rl_window(80, Some(old_reset))],
                },
            )]),
            BTreeMap::new(),
        ),
    )
    .unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_credits_path(),
        &crate::sidebar::refresh::credits::CreditsCache {
            scoped: Default::default(),
            refreshed_at_ms: unix_now_ms(),
            logins: BTreeMap::from([(
                login_key("codex"),
                crate::sidebar::refresh::credits::ProviderCreditsEntry {
                    scope: Default::default(),
                    entitlement: Default::default(),
                    observed_at_ms: 1,
                    oauth_read_at_ms: 1234,
                    oauth_read_hint: None,
                    auth_settled: false,
                    credentials_stamp: None,
                    account_key: None,
                    plan: None,
                    ok: true,
                    extra_credits: Some(crate::agents::ExtraCredits::known(None, Some(4.0), None)),
                    reset_credits: None,
                    direct_query_claim: Some(crate::sidebar::refresh::credits::DirectQueryClaim {
                        nonce: uuid::Uuid::nil(),
                        claimed_at_ms: 1,
                        hint: None,
                        requested_scope: Default::default(),
                        credentials_stamp: None,
                        preflight_account_key: None,
                    }),
                    ..Default::default()
                },
            )]),
        },
    )
    .unwrap();
    let mut frame = snapshot_with_panels(
        workspace,
        vec![provider_panel("codex", vec![rl_window(1, Some(new_reset))])],
    );
    refresh_rate_limits(&mut frame, &runtime, &RoomLoginSet::native());

    let credits =
        crate::sidebar::refresh::credits::read_credits_cache(&runtime.shared_credits_path());
    let entry = &credits.logins[&login_key("codex")];
    assert_eq!(entry.oauth_read_at_ms, 0);
    assert_eq!(entry.oauth_floor_at_ms, 1234);
    assert!(entry.direct_query_claim.is_some());
}

/// A settled OAuth read inside its one-hour ceiling — the state that holds the
/// account probe off until the unknown display forces it.
fn seed_settled_credits(runtime: &RuntimePaths, kind: &str, oauth_read_at_ms: u64) {
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_credits_path(),
        &crate::sidebar::refresh::credits::CreditsCache {
            scoped: Default::default(),
            refreshed_at_ms: unix_now_ms(),
            logins: BTreeMap::from([(
                login_key(kind),
                crate::sidebar::refresh::credits::ProviderCreditsEntry {
                    scope: Default::default(),
                    entitlement: Default::default(),
                    observed_at_ms: oauth_read_at_ms,
                    oauth_read_at_ms,
                    oauth_read_hint: None,
                    auth_settled: true,
                    credentials_stamp: None,
                    account_key: None,
                    plan: None,
                    ok: true,
                    extra_credits: None,
                    reset_credits: None,
                    direct_query_claim: None,
                    ..Default::default()
                },
            )]),
        },
    )
    .unwrap();
}

fn oauth_read_at_ms(runtime: &RuntimePaths, kind: &str) -> u64 {
    crate::sidebar::refresh::credits::read_credits_cache(&runtime.shared_credits_path()).logins
        [&login_key(kind)]
        .oauth_read_at_ms
}

fn unknown_since_ms(runtime: &RuntimePaths, kind: &str) -> Option<u64> {
    read_rate_limits_cache(&RateLimitsCache::shared_path(runtime))
        .entries
        .get(&login_key(kind).into())
        .and_then(|entry| entry.unknown_since_ms)
}

#[test]
fn unknown_display_forces_immediate_account_refresh() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    write_claude_windows(&runtime, vec![rl_window_mins(90, Some(past), 300)]);
    seed_settled_credits(&runtime, "claude", 1_700_000_000_000);

    let mut frame = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    refresh_rate_limits(&mut frame, &runtime, &RoomLoginSet::native());

    // The display went unknown, so the settled read is dropped and the next
    // claim is due immediately rather than an hour from now.
    assert!(
        frame.providers[0]
            .windows
            .iter()
            .all(|window| window.used_percentage.is_none())
    );
    assert_eq!(oauth_read_at_ms(&runtime, "claude"), 0);
    assert!(unknown_since_ms(&runtime, "claude").is_some());
}

#[test]
fn unknown_display_forces_refresh_once_per_episode() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    write_claude_windows(&runtime, vec![rl_window_mins(90, Some(past), 300)]);
    seed_settled_credits(&runtime, "claude", 1_700_000_000_000);

    let mut first = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", Vec::new())],
    );
    refresh_rate_limits(&mut first, &runtime, &RoomLoginSet::native());
    assert_eq!(oauth_read_at_ms(&runtime, "claude"), 0);
    let forced_at = unknown_since_ms(&runtime, "claude").expect("episode marker");

    // Stand in for the forced probe completing: it restamps the read whatever
    // the outcome. A second unknown frame leaves that stamp alone, so a provider
    // with nothing to report costs one fetch rather than one per frame.
    seed_settled_credits(&runtime, "claude", 1_700_000_500_000);
    let mut second = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    refresh_rate_limits(&mut second, &runtime, &RoomLoginSet::native());

    assert_eq!(oauth_read_at_ms(&runtime, "claude"), 1_700_000_500_000);
    assert_eq!(unknown_since_ms(&runtime, "claude"), Some(forced_at));
}

#[test]
fn usable_window_rearms_the_unknown_refresh() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    write_claude_windows(&runtime, vec![rl_window_mins(90, Some(past), 300)]);
    seed_settled_credits(&runtime, "claude", 1_700_000_000_000);

    let mut unknown = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", Vec::new())],
    );
    refresh_rate_limits(&mut unknown, &runtime, &RoomLoginSet::native());
    assert!(unknown_since_ms(&runtime, "claude").is_some());

    // A live reading paints a real value again, closing the episode so the next
    // one forces its own fetch. This frame also advances the reset epoch, which
    // invalidates the read on its own account — the marker is what this asserts.
    seed_settled_credits(&runtime, "claude", 1_700_000_500_000);
    let mut known = snapshot_with_panels(
        workspace,
        vec![provider_panel(
            "claude",
            vec![rl_window_mins(35, Some(future), 300)],
        )],
    );
    refresh_rate_limits(&mut known, &runtime, &RoomLoginSet::native());

    assert_eq!(known.providers[0].windows[0].used_percentage, Some(35));
    assert_eq!(unknown_since_ms(&runtime, "claude"), None);
}

#[test]
fn cold_start_without_cached_windows_forces_refresh() {
    let (_dir, workspace, runtime) = runtime();
    seed_settled_credits(&runtime, "claude", 1_700_000_000_000);

    // No rate-limit cache at all: nothing expires, so the aged-out path never
    // trips, yet the dashboard is just as blank.
    let mut frame = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    refresh_rate_limits(&mut frame, &runtime, &RoomLoginSet::native());

    assert!(frame.providers[0].windows.is_empty());
    assert_eq!(oauth_read_at_ms(&runtime, "claude"), 0);
    assert!(unknown_since_ms(&runtime, "claude").is_some());
}

#[test]
fn fusion_pull_forwards_latch_the_ten_minute_floor() {
    let mut results = Vec::new();

    // 1. Reset epoch pull-forward latches oauth_floor_at_ms while clearing oauth_read_at_ms.
    {
        let (_dir, workspace, runtime) = runtime();
        let old_reset = Timestamp::from_second(2_000_000_000).unwrap();
        let new_reset = old_reset + SignedDuration::from_secs(7_200);
        write_rate_limits_cache(
            &RateLimitsCache::shared_path(&runtime),
            &kind_wide_cache(
                1,
                BTreeMap::from([(
                    "codex".to_owned(),
                    AgentRateLimits {
                        windows: vec![rl_window(80, Some(old_reset))],
                    },
                )]),
                BTreeMap::new(),
            ),
        )
        .unwrap();
        seed_settled_credits(&runtime, "codex", 1_700_000_000_000);
        let mut frame = snapshot_with_panels(
            workspace,
            vec![provider_panel("codex", vec![rl_window(1, Some(new_reset))])],
        );
        refresh_rate_limits(&mut frame, &runtime, &RoomLoginSet::native());
        let entry =
            crate::sidebar::refresh::credits::read_credits_cache(&runtime.shared_credits_path())
                .logins[&login_key("codex")]
                .clone();
        results.push((
            "reset-epoch",
            entry.oauth_read_at_ms == 0
                && !entry.auth_settled
                && entry.oauth_floor_at_ms == 1_700_000_000_000,
        ));
    }

    // 2. Unknown display pull-forward latches oauth_floor_at_ms while clearing oauth_read_at_ms.
    {
        let (_dir, workspace, runtime) = runtime();
        let past = Timestamp::from_second(1_000_000_000).unwrap();
        write_claude_windows(&runtime, vec![rl_window_mins(90, Some(past), 300)]);
        seed_settled_credits(&runtime, "claude", 1_700_000_000_000);
        let mut frame = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
        refresh_rate_limits(&mut frame, &runtime, &RoomLoginSet::native());
        let entry =
            crate::sidebar::refresh::credits::read_credits_cache(&runtime.shared_credits_path())
                .logins[&login_key("claude")]
                .clone();
        results.push((
            "unknown-display",
            entry.oauth_read_at_ms == 0
                && !entry.auth_settled
                && entry.oauth_floor_at_ms == 1_700_000_000_000,
        ));
    }

    assert_eq!(results, [("reset-epoch", true), ("unknown-display", true)]);
}

#[test]
fn elapsed_short_idle_window_shows_full_without_persisting_projection() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    write_claude_windows(
        &runtime,
        vec![
            rl_window_mins(90, Some(past), 300),
            rl_window_mins(70, Some(future), 10_080),
        ],
    );
    let mut idle = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    refresh_rate_limits(&mut idle, &runtime, &RoomLoginSet::native());
    assert_eq!(idle.providers[0].windows[0].used_percentage, Some(0));
    assert_eq!(idle.providers[0].windows[1].used_percentage, Some(70));

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    let raw = cache_window(&cache, "claude", RateLimitWindowKey::Duration(Some(300)));
    assert_eq!((raw.used_percentage, raw.resets_at), (Some(90), Some(past)));
}
#[test]
fn elapsed_long_live_window_rolls_forward_without_persisting_projection() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    let mut frame = snapshot_with_panels(
        workspace,
        vec![provider_panel(
            "claude",
            vec![
                rl_window_mins(40, Some(future), 300),
                rl_window_mins(80, Some(past), 10_080),
            ],
        )],
    );
    refresh_rate_limits(&mut frame, &runtime, &RoomLoginSet::native());
    assert_eq!(frame.providers[0].windows[0].used_percentage, Some(40));
    assert_eq!(frame.providers[0].windows[1].used_percentage, Some(0));
    assert!(
        frame.providers[0].windows[1]
            .resets_at
            .is_some_and(|reset| reset > frame.now)
    );

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    let raw = cache_window(&cache, "claude", RateLimitWindowKey::Duration(Some(10_080)));
    assert_eq!((raw.used_percentage, raw.resets_at), (Some(80), Some(past)));
}
#[test]
fn elapsed_longest_idle_cache_shows_unknown_without_persisting_projection() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    write_claude_windows(
        &runtime,
        vec![
            rl_window_mins(90, Some(past), 300),
            rl_window_mins(80, Some(past), 10_080),
        ],
    );
    let mut idle = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    refresh_rate_limits(&mut idle, &runtime, &RoomLoginSet::native());
    let shown = &idle.providers[0].windows;
    assert!(
        shown
            .iter()
            .all(|window| window.used_percentage.is_none() && window.resets_at.is_none())
    );
    assert_eq!(
        shown
            .iter()
            .map(|window| window.duration_mins)
            .collect::<Vec<_>>(),
        [Some(300), Some(10_080)]
    );

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache_window(&cache, "claude", RateLimitWindowKey::Duration(Some(300))).used_percentage,
        Some(90)
    );
    assert_eq!(
        cache_window(&cache, "claude", RateLimitWindowKey::Duration(Some(10_080)),).used_percentage,
        Some(80)
    );
}

#[test]
fn shortest_elapsed_undated_window_opens_unknown_refresh_episode() {
    let (_dir, workspace, runtime) = runtime();
    let observed_at = Timestamp::from_second(2_000_000_000).unwrap();
    let observed = |window| RateLimitWindow {
        observed_at: Some(observed_at),
        ..authoritative(window)
    };
    write_claude_windows(
        &runtime,
        vec![
            observed(rl_window_mins(0, None, 300)),
            observed(rl_window_mins(0, None, 10_080)),
        ],
    );

    let mut idle = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    idle.now = observed_at + SignedDuration::from_mins(301);
    refresh_rate_limits(&mut idle, &runtime, &RoomLoginSet::native());

    assert!(
        idle.providers[0]
            .windows
            .iter()
            .all(|window| window.used_percentage.is_none() && window.resets_at.is_none())
    );
    assert!(unknown_since_ms(&runtime, "claude").is_some());
}

#[test]
fn lone_undated_weekly_window_keeps_its_weeklong_ceiling() {
    let (_dir, workspace, runtime) = runtime();
    let observed_at = Timestamp::from_second(2_000_000_000).unwrap();
    write_claude_windows(
        &runtime,
        vec![RateLimitWindow {
            observed_at: Some(observed_at),
            ..authoritative(rl_window_mins(4, None, 10_080))
        }],
    );

    let mut idle = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    idle.now = observed_at + SignedDuration::from_hours(6 * 24);
    refresh_rate_limits(&mut idle, &runtime, &RoomLoginSet::native());

    assert_eq!(idle.providers[0].windows[0].used_percentage, Some(4));
    assert_eq!(unknown_since_ms(&runtime, "claude"), None);
}

#[test]
fn dated_long_window_keeps_undated_lifted_window_cache_fresh() {
    let (_dir, workspace, runtime) = runtime();
    let past = Timestamp::from_second(1_000_000_000).unwrap();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &kind_wide_cache(
            1,
            BTreeMap::from([(
                "codex".to_owned(),
                AgentRateLimits {
                    windows: vec![
                        RateLimitWindow {
                            used_percentage: None,
                            observed_at: Some(past),
                            source: WindowSource::Authoritative,
                            lifted: true,
                            ..rl_window_mins(0, None, 300)
                        },
                        RateLimitWindow {
                            observed_at: Some(past),
                            source: WindowSource::Authoritative,
                            ..rl_window_mins(4, Some(future), 10_080)
                        },
                    ],
                },
            )]),
            BTreeMap::new(),
        ),
    )
    .unwrap();

    let mut idle = snapshot_with_panels(workspace, vec![provider_panel("codex", Vec::new())]);
    refresh_rate_limits(&mut idle, &runtime, &RoomLoginSet::native());

    assert!(idle.providers[0].windows[0].lifted);
    assert_eq!(
        (
            idle.providers[0].windows[1].used_percentage,
            idle.providers[0].windows[1].resets_at,
        ),
        (Some(4), Some(future))
    );
    assert_eq!(unknown_since_ms(&runtime, "codex"), None);
}

#[test]
fn producer_keeps_in_use_readings_outside_the_dashboard_selection() {
    use crate::sidebar::enrich::{PanelScope, fold_machine_config_with};

    for selection in ["['claude']", "[]"] {
        let (_dir, workspace, runtime) = runtime();
        let config: crate::config::MachineConfig = toml::from_str(&format!(
            "[theme.display]\nprovider_list = {selection}\nprovider_tabs = 'never'\nmax_provider_blocks = 1\n"
        ))
        .unwrap();
        let logins = RoomLoginSet::native();
        let accounts = ["claude", "copilot"]
            .into_iter()
            .map(|kind| {
                (
                    login_key(kind),
                    crate::agents::AgentAccount {
                        metered: Some(true),
                        ..Default::default()
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let mut seeded = snapshot_with_panels(
            workspace.clone(),
            vec![provider_panel(
                "copilot",
                vec![rl_window(
                    30,
                    Some(Timestamp::from_second(4_000_000_000).unwrap()),
                )],
            )],
        );
        refresh_rate_limits(&mut seeded, &runtime, &logins);
        let fold = |scope| {
            fold_machine_config_with(
                snapshot_with_panels(workspace.clone(), Vec::new()),
                &config,
                accounts.clone(),
                &BTreeMap::new(),
                Default::default(),
                &config.remote_control,
                &logins,
                scope,
            )
        };
        let mut producer = fold(PanelScope::InUse);
        refresh_rate_limits(&mut producer, &runtime, &logins);
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        assert!(
            cache.entries.contains_key(&login_key("copilot").into()),
            "{selection}"
        );
        assert_eq!(
            cache.entries[&login_key("copilot").into()].limits.windows[0].used_percentage,
            Some(30)
        );
        assert!(
            producer
                .providers
                .iter()
                .any(|panel| panel.kind == "copilot")
        );
        let current = fold(PanelScope::Current);
        assert_eq!(current.providers.len(), 1);
        assert_eq!(current.providers[0].kind, "claude");
    }
}

#[test]
fn producer_cache_tracks_logged_in_panels() {
    let (_dir, workspace, runtime) = runtime();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    let mut seeded = snapshot_with_panels(
        workspace.clone(),
        vec![
            provider_panel("claude", vec![rl_window(40, Some(future))]),
            provider_panel("codex", vec![rl_window(30, Some(future))]),
        ],
    );
    refresh_rate_limits(&mut seeded, &runtime, &RoomLoginSet::native());

    let mut partial = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![rl_window(40, Some(future))])],
    );
    refresh_rate_limits(&mut partial, &runtime, &RoomLoginSet::native());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert!(cache.entries.contains_key(&login_key("claude").into()));
    assert!(!cache.entries.contains_key(&login_key("codex").into()));

    let mut consumer = snapshot_with_panels(workspace.clone(), Vec::new());
    apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert!(cache.entries.contains_key(&login_key("claude").into()));

    let mut producer = snapshot_with_panels(workspace, Vec::new());
    refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime))
            .entries
            .is_empty()
    );
}
#[test]
fn logged_out_producer_leaves_empty_cache_untouched() {
    let (_dir, workspace, runtime) = runtime();
    let mut seeded = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![rl_window(40, None)])],
    );
    refresh_rate_limits(&mut seeded, &runtime, &RoomLoginSet::native());
    let path = RateLimitsCache::shared_path(&runtime);
    assert!(!read_rate_limits_cache(&path).entries.is_empty());

    let mut logged_out = snapshot_with_panels(workspace, Vec::new());
    refresh_rate_limits(&mut logged_out, &runtime, &RoomLoginSet::native());
    assert!(read_rate_limits_cache(&path).entries.is_empty());
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

    refresh_rate_limits(&mut logged_out, &runtime, &RoomLoginSet::native());

    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
}

#[test]
fn account_merge_preserves_other_kinds() {
    let (_dir, _workspace, runtime) = runtime();
    write_claude_windows(&runtime, vec![rl_window(20, None)]);
    super::merge_account_rate_limits(
        &runtime,
        &login_key("codex"),
        Default::default(),
        AgentRateLimits {
            windows: vec![rl_window(55, None)],
        },
    );

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache_window(&cache, "codex", RateLimitWindowKey::Duration(Some(300))).used_percentage,
        Some(55)
    );
    assert!(cache.entries.contains_key(&login_key("claude").into()));
}

#[test]
fn old_account_panel_cannot_reenter_bound_claude_limits() {
    let (dir, workspace, runtime) = runtime();
    let other_workspace = WorkspaceId::from_project_root(&dir.path().join("other-workspace"));
    let other_runtime = RuntimePaths::under(other_workspace.clone(), dir.path()).unwrap();
    other_runtime.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let reset = now + SignedDuration::from_secs(3_600);
    let authoritative_limits = AgentRateLimits {
        windows: vec![
            auth(0, reset, now),
            RateLimitWindow {
                duration_mins: Some(10_080),
                ..auth(0, reset, now)
            },
        ],
    };
    super::merge_account_rate_limits(
        &runtime,
        &login_key("claude"),
        AccountUsageIdentity {
            account_key: Some("new-account".to_owned()),
            ..Default::default()
        },
        authoritative_limits.clone(),
    );

    let mut old_panel = provider_panel(
        "claude",
        vec![
            be(88, reset, now),
            RateLimitWindow {
                duration_mins: Some(10_080),
                ..be(19, reset, now)
            },
        ],
    );
    old_panel.account_key = Some("old-account".to_owned());
    let mut old_workspace = snapshot_with_panels(other_workspace, vec![old_panel]);
    refresh_rate_limits(&mut old_workspace, &other_runtime, &RoomLoginSet::native());

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    let entry = &cache.entries[&login_key("claude").into()];
    assert_eq!(entry.account_key.as_deref(), Some("new-account"));
    assert_eq!(entry.limits, authoritative_limits);
    assert_eq!(entry.bound_limits.as_ref(), Some(&authoritative_limits));
    assert!(entry.pending.is_empty());

    let mut providers_snapshot =
        snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    apply_cached_rate_limits(&mut providers_snapshot, &runtime, &RoomLoginSet::native());
    assert_eq!(
        providers_snapshot.providers[0].windows,
        authoritative_limits.windows
    );
}

#[test]
fn empty_keyed_panel_preserves_the_bound_cache_entry() {
    let (_dir, workspace, runtime) = runtime();
    let now = Timestamp::now();
    let reset = now + SignedDuration::from_secs(3_600);
    let authoritative_limits = AgentRateLimits {
        windows: vec![auth(0, reset, now)],
    };
    super::merge_account_rate_limits(
        &runtime,
        &login_key("claude"),
        AccountUsageIdentity {
            account_key: Some("new-account".to_owned()),
            ..Default::default()
        },
        authoritative_limits.clone(),
    );

    let mut panel = provider_panel("claude", Vec::new());
    panel.account_key = Some("new-account".to_owned());
    let mut snapshot = snapshot_with_panels(workspace, vec![panel]);
    refresh_rate_limits(&mut snapshot, &runtime, &RoomLoginSet::native());

    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    let entry = &cache.entries[&login_key("claude").into()];
    assert_eq!(entry.account_key.as_deref(), Some("new-account"));
    assert_eq!(entry.limits, authoritative_limits);
    assert_eq!(entry.bound_limits.as_ref(), Some(&authoritative_limits));
}

#[test]
fn mid_probe_statusline_climb_wins_in_either_arrival_order() {
    for statusline_first in [true, false] {
        let (_dir, workspace, runtime) = runtime();
        let captured = Timestamp::now() - SignedDuration::from_secs(1);
        let requested = captured - SignedDuration::from_secs(1);
        let reset = captured + SignedDuration::from_secs(3_600);
        let login = login_key("claude");
        let identity = AccountUsageIdentity {
            account_key: Some("same-account".to_owned()),
            ..Default::default()
        };
        assert!(
            merge_account_rate_limits(
                &runtime,
                &login,
                identity.clone(),
                AgentRateLimits {
                    windows: vec![auth(0, reset, requested - SignedDuration::from_secs(60))],
                },
            )
            .is_some()
        );
        let statusline = be(40, reset, captured);
        let mut panel = provider_panel("claude", vec![statusline.clone()]);
        panel.account_key = identity.account_key.clone();
        let mut producer = snapshot_with_panels(workspace, vec![panel]);
        let mut publish_statusline = || {
            refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
        };
        let merge_probe = || {
            assert!(
                merge_account_rate_limits(
                    &runtime,
                    &login,
                    identity,
                    AgentRateLimits {
                        windows: vec![auth(0, reset, requested)],
                    },
                )
                .is_some()
            );
        };
        if statusline_first {
            publish_statusline();
            merge_probe();
        } else {
            merge_probe();
            publish_statusline();
        }

        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        assert_eq!(
            cache.entries[&login.into()].limits.windows,
            [statusline],
            "statusline first: {statusline_first}"
        );
    }
}

#[test]
fn authoritative_read_supersedes_older_session_reading_and_holds() {
    for account_key in [None, Some("claude-account".to_owned())] {
        let (_dir, workspace, runtime) = runtime();
        let now = Timestamp::now();
        let older = now - SignedDuration::from_secs(60);
        let reset = now + SignedDuration::from_secs(172_800);
        let identity = AccountUsageIdentity {
            account_key,
            ..Default::default()
        };
        let session = RateLimitWindow {
            duration_mins: Some(10_080),
            ..be(95, reset, older)
        };
        let persist_session = |window: RateLimitWindow| {
            let mut context =
                crate::agents::AgentContext::new("claude", window.observed_at.unwrap());
            context.rate_limits = Some(AgentRateLimits {
                windows: vec![window],
            });
            crate::store::agent_context::write(
                &runtime, "claude", "session", &context, None, false,
            )
            .unwrap();
            crate::store::agent_context::read_one(&runtime, "claude", "session")
                .unwrap()
                .context
                .rate_limits
                .unwrap()
                .windows
        };
        persist_session(session.clone());
        super::merge_account_rate_limits(
            &runtime,
            &login_key("claude"),
            identity.clone(),
            AgentRateLimits {
                windows: vec![RateLimitWindow {
                    duration_mins: Some(10_080),
                    ..auth(18, reset, older - SignedDuration::from_secs(1))
                }],
            },
        );
        let mut producer = snapshot_with_panels(
            workspace.clone(),
            vec![provider_panel("claude", vec![session.clone()])],
        );
        refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
        assert_eq!(producer.providers[0].windows, vec![session.clone()]);

        let reading = AgentRateLimits {
            windows: vec![RateLimitWindow {
                duration_mins: Some(10_080),
                ..auth(5, reset + SignedDuration::from_secs(1), now)
            }],
        };
        super::merge_account_rate_limits(
            &runtime,
            &login_key("claude"),
            identity.clone(),
            reading.clone(),
        );
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        let entry = &cache.entries[&login_key("claude").into()];
        assert_eq!(entry.limits, reading);
        assert!(entry.pending.is_empty());
        assert_eq!(entry.account_key, identity.account_key);
        assert_eq!(
            entry.bound_limits.as_ref(),
            identity.account_key.as_ref().map(|_| &reading)
        );

        let mut consumer = snapshot_with_panels(
            workspace,
            vec![provider_panel("claude", vec![session.clone()])],
        );
        apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
        assert_eq!(consumer.providers[0].windows, reading.windows);
        for seconds in 0..3 {
            let replay = RateLimitWindow {
                observed_at: Some(now + SignedDuration::from_secs(seconds)),
                ..session.clone()
            };
            let stored = persist_session(replay);
            producer.providers[0].windows = stored.clone();
            refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
            assert_eq!(producer.providers[0].windows, reading.windows);
            consumer.providers[0].windows = stored;
            apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
            assert_eq!(consumer.providers[0].windows, reading.windows);
            assert_eq!(
                read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
                    [&login_key("claude").into()]
                    .limits,
                reading
            );
        }
        consumer.providers[0].windows = vec![session];
        apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
        assert_eq!(consumer.providers[0].windows, reading.windows);

        let overlay = RateLimitWindow {
            duration_mins: Some(10_080),
            ..be(21, reset, now + SignedDuration::from_secs(3))
        };
        producer.providers[0].windows = persist_session(overlay.clone());
        refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
        assert_eq!(producer.providers[0].windows, vec![overlay.clone()]);
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
        assert_eq!(
            cache.entries[&login_key("claude").into()].limits.windows,
            vec![overlay]
        );
        assert_eq!(
            cache.entries[&login_key("claude").into()]
                .bound_limits
                .as_ref(),
            identity.account_key.as_ref().map(|_| &reading)
        );
        assert!(
            cache.entries[&login_key("claude").into()]
                .pending
                .is_empty()
        );
    }
}

#[test]
fn post_clear_statusline_replay_cannot_displace_the_oauth_anchor() {
    for account_key in [None, Some("claude-account".to_owned())] {
        let (_dir, workspace, runtime) = runtime();
        let now = Timestamp::now();
        let owner = now - SignedDuration::from_secs(60);
        let reset = now + SignedDuration::from_secs(172_800);
        let anchor = RateLimitWindow {
            duration_mins: Some(10_080),
            ..auth(5, reset, now)
        };
        super::merge_account_rate_limits(
            &runtime,
            &login_key("claude"),
            AccountUsageIdentity {
                account_key,
                ..Default::default()
            },
            AgentRateLimits {
                windows: vec![anchor.clone()],
            },
        );
        let mut producer =
            snapshot_with_panels(workspace.clone(), vec![provider_panel("claude", vec![])]);
        let mut consumer = snapshot_with_panels(workspace, vec![provider_panel("claude", vec![])]);
        for seconds in 1..=3 {
            let capture = now + SignedDuration::from_secs(seconds);
            let mut context = crate::agents::AgentContext::new("claude", capture);
            context.rate_limits = Some(AgentRateLimits {
                windows: vec![RateLimitWindow {
                    duration_mins: Some(10_080),
                    ..be(95, reset, capture)
                }],
            });
            crate::store::agent_context::write(
                &runtime,
                "claude",
                "post-clear-session",
                &context,
                Some(owner),
                false,
            )
            .unwrap();
            let stored =
                crate::store::agent_context::read_one(&runtime, "claude", "post-clear-session")
                    .unwrap()
                    .context
                    .rate_limits
                    .unwrap();
            producer.providers[0].windows = stored.windows.clone();
            refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
            assert_eq!(producer.providers[0].windows, vec![anchor.clone()]);
            consumer.providers[0].windows = stored.windows;
            apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
            assert_eq!(consumer.providers[0].windows, vec![anchor.clone()]);
            assert_eq!(
                read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
                    [&login_key("claude").into()]
                    .limits
                    .windows,
                vec![anchor.clone()]
            );
        }
    }
}

#[test]
fn authoritative_omissions_track_lifted_duration_windows() {
    let (_dir, _workspace, runtime) = runtime();
    let five_hours = 300;
    let seven_days = 10_080;
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &kind_wide_cache(
            1,
            BTreeMap::from([(
                "codex".to_owned(),
                AgentRateLimits {
                    windows: vec![
                        authoritative(rl_window_mins(20, None, five_hours)),
                        authoritative(rl_window_mins(40, None, seven_days)),
                    ],
                },
            )]),
            BTreeMap::new(),
        ),
    )
    .unwrap();

    let only_week = AgentRateLimits {
        windows: vec![authoritative(rl_window_mins(41, None, seven_days))],
    };
    for _ in 0..2 {
        super::merge_account_rate_limits(
            &runtime,
            &login_key("codex"),
            Default::default(),
            only_week.clone(),
        );
    }
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache.entries[&login_key("codex").into()]
            .limits
            .windows
            .len(),
        2
    );
    let lifted = cache_window(
        &cache,
        "codex",
        RateLimitWindowKey::Duration(Some(five_hours)),
    );
    assert!(lifted.lifted);
    assert_eq!((lifted.used_percentage, lifted.resets_at), (None, None));
    let reported = cache_window(
        &cache,
        "codex",
        RateLimitWindowKey::Duration(Some(seven_days)),
    );
    assert_eq!(reported.used_percentage, Some(41));
    assert!(!reported.lifted);

    super::merge_account_rate_limits(
        &runtime,
        &login_key("codex"),
        Default::default(),
        AgentRateLimits {
            windows: vec![
                authoritative(rl_window_mins(2, None, five_hours)),
                authoritative(rl_window_mins(42, None, seven_days)),
            ],
        },
    );
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
            [&login_key("codex").into()]
            .limits
            .windows
            .iter()
            .all(|window| !window.lifted)
    );

    super::merge_account_rate_limits(
        &runtime,
        &login_key("codex"),
        Default::default(),
        AgentRateLimits::default(),
    );
    assert!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).entries
            [&login_key("codex").into()]
            .limits
            .windows
            .is_empty()
    );
}
#[test]
fn authoritative_account_identity_survives_publication_and_rotates_by_key() {
    let (_dir, workspace, runtime) = runtime();
    let scope = ProviderAccountScope::sub_provider("alibaba", "international");
    let usage_key = AccountUsageKey::new(login_key("qwen"), scope.clone());

    super::merge_account_rate_limits(
        &runtime,
        &login_key("qwen"),
        AccountUsageIdentity {
            scope: scope.clone(),
            account_key: Some("first".to_owned()),
            credentials_stamp: Some(1),
        },
        AgentRateLimits {
            windows: vec![rl_window_mins(20, None, 300)],
        },
    );
    let first = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        first.entries[&usage_key].account_key.as_deref(),
        Some("first")
    );

    super::merge_account_rate_limits(
        &runtime,
        &login_key("qwen"),
        AccountUsageIdentity {
            scope: scope.clone(),
            account_key: Some("second".to_owned()),
            credentials_stamp: Some(2),
        },
        AgentRateLimits {
            windows: vec![rl_window_mins(70, None, 300)],
        },
    );
    let rotated = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        rotated.entries[&usage_key].account_key.as_deref(),
        Some("second")
    );
    assert_eq!(rotated.entries[&usage_key].limits.windows.len(), 1);

    let mut snapshot = snapshot_with_panels(
        workspace,
        vec![provider_panel("qwen", vec![rl_window_mins(10, None, 300)])],
    );
    snapshot.providers[0].account_scope = scope;
    refresh_rate_limits(&mut snapshot, &runtime, &RoomLoginSet::native());
    let after_display_fusion = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        after_display_fusion.entries[&usage_key]
            .account_key
            .as_deref(),
        Some("second")
    );
    assert_eq!(
        after_display_fusion.entries[&usage_key].limits.windows[0].used_percentage,
        Some(70),
        "a scope-only panel cannot rewrite exact-account control truth"
    );
}

#[test]
fn omission_completion_requires_matching_authoritative_duration_truth() {
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let future = Timestamp::from_second(4_000_000_000).unwrap();
    let stamped = |window| RateLimitWindow {
        observed_at: Some(now),
        ..window
    };
    let scoped = |id, label, used| stamped(scoped_window(id, label, used, future));
    let cases = vec![
        (
            "same-scope authoritative prior",
            vec![stamped(authoritative(rl_window_mins(20, None, 300)))],
            AgentRateLimits {
                windows: vec![stamped(authoritative(rl_window_mins(41, None, 10_080)))],
            },
            true,
        ),
        (
            "best-effort current",
            vec![stamped(authoritative(rl_window_mins(20, None, 300)))],
            AgentRateLimits {
                windows: vec![stamped(rl_window_mins(41, None, 10_080))],
            },
            false,
        ),
        (
            "best-effort prior",
            vec![stamped(rl_window_mins(20, None, 300))],
            AgentRateLimits {
                windows: vec![stamped(authoritative(rl_window_mins(41, None, 10_080)))],
            },
            false,
        ),
        (
            "named quotas",
            vec![scoped("build_minutes", "bld", 20)],
            AgentRateLimits {
                windows: vec![scoped("deployments", "dep", 40)],
            },
            false,
        ),
        (
            "cold declared durations",
            Vec::new(),
            AgentRateLimits {
                windows: vec![stamped(authoritative(rl_window_mins(41, None, 10_080)))],
            },
            false,
        ),
    ];
    for (name, prior, mut current, expected_lift) in cases {
        complete_omitted_duration_windows(&prior, &mut current);
        assert_eq!(
            current.windows.iter().any(|window| window.lifted),
            expected_lift,
            "{name}"
        );
    }

    let (_dir, workspace, runtime) = runtime();
    let openai = ProviderAccountScope::sub_provider("openai", "oauth");
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &RateLimitsCache {
            entries: BTreeMap::from([(
                AccountUsageKey::new(login_key("pi"), openai.clone()),
                RateLimitCacheEntry {
                    scope: openai.clone(),
                    reset_spotted_at_ms: None,
                    account_key: None,
                    limits: AgentRateLimits {
                        windows: vec![
                            stamped(authoritative(rl_window_mins(20, None, 300))),
                            stamped(authoritative(rl_window_mins(40, None, 10_080))),
                        ],
                    },
                    bound_limits: None,
                    pending: Vec::new(),
                    unknown_since_ms: None,
                },
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    let weekly = stamped(authoritative(rl_window_mins(41, None, 10_080)));
    let mut matching = provider_panel("pi", vec![weekly.clone()]);
    matching.account_scope = openai;
    let mut matching = snapshot_with_panels(workspace.clone(), vec![matching]);
    apply_cached_rate_limits(&mut matching, &runtime, &RoomLoginSet::native());
    assert!(
        matching.providers[0]
            .windows
            .iter()
            .any(|window| window.lifted)
    );

    let mut mismatched = provider_panel("pi", vec![weekly]);
    mismatched.account_scope = ProviderAccountScope::sub_provider("anthropic", "oauth");
    let mut mismatched = snapshot_with_panels(workspace, vec![mismatched]);
    apply_cached_rate_limits(&mut mismatched, &runtime, &RoomLoginSet::native());
    assert_eq!(mismatched.providers[0].windows.len(), 1);
    assert!(
        mismatched.providers[0]
            .windows
            .iter()
            .all(|window| !window.lifted)
    );
}

#[test]
fn drop_kind_removes_only_target_entry() {
    let (_dir, _workspace, runtime) = runtime();
    let first_seen_at = Timestamp::from_second(2_000_000_000).unwrap();
    let pending = |used_percentage| {
        vec![PendingRefill {
            scope_id: None,
            duration_mins: Some(300),
            used_percentage,
            first_seen_at,
        }]
    };
    write_rate_limits_cache(
        &RateLimitsCache::shared_path(&runtime),
        &kind_wide_cache(
            1,
            BTreeMap::from([
                (
                    "codex".to_owned(),
                    AgentRateLimits {
                        windows: vec![rl_window(55, None)],
                    },
                ),
                (
                    "claude".to_owned(),
                    AgentRateLimits {
                        windows: vec![rl_window(20, None)],
                    },
                ),
            ]),
            BTreeMap::from([
                ("codex".to_owned(), pending(1)),
                ("claude".to_owned(), pending(2)),
            ]),
        ),
    )
    .unwrap();

    drop_account_rate_limits(&runtime, &login_key("codex").into());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert!(!cache.entries.contains_key(&login_key("codex").into()));
    assert_eq!(
        cache.entries[&login_key("claude").into()].pending[0].used_percentage,
        2
    );
    assert_eq!(
        cache.entries[&login_key("claude").into()].limits.windows[0].used_percentage,
        Some(20)
    );

    let refreshed_at_ms = cache.refreshed_at_ms;
    drop_account_rate_limits(&runtime, &login_key("missing").into());
    assert_eq!(
        read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime)).refreshed_at_ms,
        refreshed_at_ms
    );
}

#[test]
fn rate_limit_writers_leave_other_versions_and_the_legacy_lock_untouched() {
    let (_dir, workspace, runtime) = runtime();
    let version = RateLimitsCache::default().version;
    let legacy_path = runtime.persistent_shared_root.join("rate_limits.json");
    let legacy = serde_json::to_vec(&serde_json::json!({
        "version": 6,
        "refreshed_at_ms": 123,
        "entries": {"claude@default": {"limits": {"windows": []}}}
    }))
    .unwrap();
    std::fs::write(&legacy_path, &legacy).unwrap();
    let other_path = runtime.shared_rate_limits_path(version + 1);
    let other = serde_json::to_vec(&serde_json::json!({
        "version": version + 1,
        "refreshed_at_ms": 456,
        "entries": {"codex@default": {"unknown_since_ms": 42}}
    }))
    .unwrap();
    std::fs::write(&other_path, &other).unwrap();
    let _legacy_lock =
        crate::disk::lock::WorkspaceLock::acquire(&runtime.shared_root.join("rate_limits.lock"))
            .unwrap();

    let mut snapshot = snapshot_with_panels(
        workspace,
        vec![provider_panel("claude", vec![rl_window(35, None)])],
    );
    refresh_rate_limits(&mut snapshot, &runtime, &RoomLoginSet::native());
    let published = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(published.version, version);
    assert_eq!(
        published
            .entries
            .get(&login_key("claude").into())
            .map(|entry| entry.limits.windows[0].used_percentage),
        Some(Some(35)),
        "the producer must publish while the legacy lock is held"
    );

    merge_account_rate_limits(
        &runtime,
        &login_key("codex"),
        Default::default(),
        AgentRateLimits {
            windows: vec![authoritative(rl_window(55, None))],
        },
    );
    let merged = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(merged.entries.len(), 2);
    assert_eq!(
        merged.entries[&login_key("codex").into()].limits.windows[0].used_percentage,
        Some(55)
    );
    drop_account_rate_limits(&runtime, &login_key("codex").into());
    let remaining = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(remaining.entries.len(), 1);
    assert_eq!(
        remaining.entries[&login_key("claude").into()],
        published.entries[&login_key("claude").into()]
    );
    assert_eq!(std::fs::read(legacy_path).unwrap(), legacy);
    assert_eq!(std::fs::read(other_path).unwrap(), other);
}

#[test]
fn producer_lock_contention_degrades_to_read_only() {
    let (_dir, workspace, runtime) = runtime();
    write_claude_windows(&runtime, vec![rl_window(20, None)]);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(RateLimitsCache::shared_lock(&runtime))
        .unwrap();
    lock_file.try_lock().unwrap();

    let mut contending = snapshot_with_panels(
        workspace,
        vec![provider_panel("codex", vec![rl_window(55, None)])],
    );
    refresh_rate_limits(&mut contending, &runtime, &RoomLoginSet::native());
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert_eq!(
        cache_window(&cache, "claude", RateLimitWindowKey::Duration(Some(300))).used_percentage,
        Some(20)
    );
    assert!(!cache.entries.contains_key(&login_key("codex").into()));
    lock_file.unlock().unwrap();
}

#[test]
fn detached_merge_waits_for_lock_and_preserves_other_kinds() {
    let (_dir, _workspace, runtime) = runtime();
    write_claude_windows(&runtime, vec![rl_window(20, None)]);
    let held =
        crate::disk::lock::WorkspaceLock::acquire(&RateLimitsCache::shared_lock(&runtime)).unwrap();
    let worker_runtime = runtime.clone();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        super::merge_account_rate_limits(
            &worker_runtime,
            &login_key("codex"),
            Default::default(),
            AgentRateLimits {
                windows: vec![authoritative(rl_window(55, None))],
            },
        );
        finished_tx.send(()).unwrap();
    });
    assert!(
        finished_rx
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err()
    );

    drop(held);
    finished_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    worker.join().unwrap();
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(&runtime));
    assert!(cache.entries.contains_key(&login_key("claude").into()));
    assert!(cache.entries.contains_key(&login_key("codex").into()));
}

fn fuse_now() -> Timestamp {
    Timestamp::from_second(2_000_000_000).unwrap()
}

fn be(used: u8, resets_at: Timestamp, observed_at: Timestamp) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(resets_at),
        duration_mins: Some(300),
        observed_at: Some(observed_at),
        source: WindowSource::BestEffort,
        ..Default::default()
    }
}

fn auth(used: u8, resets_at: Timestamp, observed_at: Timestamp) -> RateLimitWindow {
    RateLimitWindow {
        source: WindowSource::Authoritative,
        ..be(used, resets_at, observed_at)
    }
}

#[test]
fn parked_refill_requests_refresh_once_then_authoritative_read_corrects_display() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(7 * 24 * 3_600);
    let window = RateLimitWindow {
        duration_mins: Some(10_080),
        ..auth(58, reset, now - SignedDuration::from_secs(60))
    };
    let mut cache = kind_wide_cache(
        1,
        BTreeMap::from([(
            "claude".to_owned(),
            AgentRateLimits {
                windows: vec![window.clone()],
            },
        )]),
        BTreeMap::new(),
    );
    let workspace = WorkspaceId::from_project_root(Path::new("/refill"));
    let mut live = RateLimitWindow {
        used_percentage: Some(2),
        observed_at: Some(now),
        source: WindowSource::BestEffort,
        ..window
    };

    for (producer, expected_refresh) in
        [(false, false), (true, true), (true, false), (false, false)]
    {
        let mut frame = snapshot_with_panels(
            workspace.clone(),
            vec![provider_panel("claude", vec![live.clone()])],
        );
        frame.now = now;
        let (next, refresh) = project_rate_limits(
            &mut frame,
            &cache,
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            producer,
            None,
        );
        assert_eq!(frame.providers[0].windows[0].used_percentage, Some(58));
        assert_eq!(
            refresh,
            if expected_refresh {
                vec![login_key("claude").into()]
            } else {
                vec![]
            }
        );
        if expected_refresh {
            cache = next.unwrap();
            assert_eq!(cache.entries[&login_key("claude").into()].pending.len(), 1);
        } else {
            assert!(next.is_none());
        }
    }

    live.source = WindowSource::Authoritative;
    let mut frame = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![live])],
    );
    frame.now = now;
    let (next, refresh) = project_rate_limits(
        &mut frame,
        &cache,
        &BTreeMap::new(),
        &RoomLoginSet::native(),
        true,
        None,
    );
    let corrected = next.unwrap();
    assert_eq!(frame.providers[0].windows[0].used_percentage, Some(2));
    assert!(
        corrected.entries[&login_key("claude").into()]
            .pending
            .is_empty()
    );
    assert!(refresh.is_empty());

    let mut consumer = snapshot_with_panels(workspace, vec![provider_panel("claude", vec![])]);
    consumer.now = now;
    let (next, refresh) = project_rate_limits(
        &mut consumer,
        &corrected,
        &BTreeMap::new(),
        &RoomLoginSet::native(),
        false,
        None,
    );
    assert_eq!(consumer.providers[0].windows[0].used_percentage, Some(2));
    assert!(next.is_none());
    assert!(refresh.is_empty());
}

#[test]
fn parked_refill_refresh_transition_is_per_window() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let mut cache = kind_wide_cache(
        1,
        BTreeMap::from([(
            "claude".to_owned(),
            AgentRateLimits {
                windows: vec![
                    auth(58, reset, now - SignedDuration::from_secs(60)),
                    RateLimitWindow {
                        duration_mins: Some(10_080),
                        ..auth(58, reset, now - SignedDuration::from_secs(60))
                    },
                ],
            },
        )]),
        BTreeMap::from([(
            "claude".to_owned(),
            vec![PendingRefill {
                scope_id: None,
                duration_mins: Some(10_080),
                used_percentage: 2,
                first_seen_at: now,
            }],
        )]),
    );
    let workspace = WorkspaceId::from_project_root(Path::new("/refill"));
    for (windows, should_refresh, should_publish) in [
        (vec![be(2, reset, now)], true, true),
        (vec![], false, false),
        (vec![be(3, reset, now)], false, true),
    ] {
        let mut frame =
            snapshot_with_panels(workspace.clone(), vec![provider_panel("claude", windows)]);
        frame.now = now;
        let (next, refresh) = project_rate_limits(
            &mut frame,
            &cache,
            &BTreeMap::new(),
            &RoomLoginSet::native(),
            true,
            None,
        );
        assert_eq!(
            refresh,
            if should_refresh {
                vec![login_key("claude").into()]
            } else {
                vec![]
            }
        );
        assert_eq!(next.is_some(), should_publish);
        if let Some(next) = next {
            cache = next;
        }
        assert_eq!(cache.entries[&login_key("claude").into()].pending.len(), 2);
        assert_eq!(
            cache.entries[&login_key("claude").into()].pending[0].duration_mins,
            Some(300)
        );
    }
}

#[test]
fn fuse_window_selects_truth_by_source_freshness_and_epoch() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let later_reset = reset + SignedDuration::from_secs(7_200);
    let older = now - SignedDuration::from_secs(60);
    let stale = now - SignedDuration::from_secs(LIVE_HORIZON_SECS + 1);
    let parked = PendingRefill {
        scope_id: None,
        duration_mins: Some(300),
        used_percentage: 2,
        first_seen_at: now,
    };
    let lifted = RateLimitWindow {
        duration_mins: Some(300),
        observed_at: Some(now),
        source: WindowSource::Authoritative,
        lifted: true,
        ..Default::default()
    };
    let cases = vec![
        (
            "no live input carries truth and pending",
            Some(be(50, reset, now)),
            None,
            Some(parked.clone()),
            true,
            Some(be(50, reset, now)),
            Some(parked.clone()),
        ),
        (
            "cold live input becomes truth",
            None,
            Some(be(30, reset, now)),
            None,
            true,
            Some(be(30, reset, now)),
            None,
        ),
        (
            "cold old authoritative input becomes truth",
            None,
            Some(auth(30, reset, stale)),
            None,
            true,
            Some(auth(30, reset, stale)),
            None,
        ),
        (
            "climb clears pending",
            Some(be(20, reset, now)),
            Some(be(35, reset, now)),
            Some(parked.clone()),
            true,
            Some(be(35, reset, now)),
            None,
        ),
        (
            "newer authoritative drop replaces authoritative truth",
            Some(auth(80, reset, older)),
            Some(auth(2, reset, now)),
            None,
            true,
            Some(auth(2, reset, now)),
            None,
        ),
        (
            "authoritative drop supersedes unprovenanced truth",
            Some(RateLimitWindow {
                observed_at: None,
                ..be(80, reset, now)
            }),
            Some(auth(2, reset, now)),
            None,
            true,
            Some(auth(2, reset, now)),
            None,
        ),
        (
            "stale authoritative drop holds newer truth",
            Some(auth(80, reset, now)),
            Some(auth(2, reset, older)),
            None,
            true,
            Some(auth(80, reset, now)),
            None,
        ),
        (
            "authoritative reset advance proves a new epoch",
            Some(be(80, reset, now)),
            Some(auth(2, later_reset, now)),
            None,
            true,
            Some(auth(2, later_reset, now)),
            None,
        ),
        (
            "authoritative drop replaces epoch-less truth",
            Some(RateLimitWindow {
                resets_at: None,
                ..be(80, reset, now)
            }),
            Some(auth(2, reset, now)),
            None,
            true,
            Some(auth(2, reset, now)),
            None,
        ),
        (
            "reset advance proves a new epoch",
            Some(be(80, reset, now)),
            Some(be(1, later_reset, now)),
            None,
            true,
            Some(be(1, later_reset, now)),
            None,
        ),
        (
            "stale live sample is ignored",
            Some(be(50, reset, now)),
            Some(be(2, reset, stale)),
            None,
            true,
            Some(be(50, reset, now)),
            None,
        ),
        (
            "producer adopts newer authoritative drop and clears pending",
            Some(be(75, reset, older)),
            Some(auth(1, reset, now)),
            Some(parked.clone()),
            true,
            Some(auth(1, reset, now)),
            None,
        ),
        (
            "consumer adopts newer authoritative drop and clears pending",
            Some(be(75, reset, older)),
            Some(auth(1, reset, now)),
            Some(parked.clone()),
            false,
            Some(auth(1, reset, now)),
            None,
        ),
        (
            "older best-effort climb cannot overwrite authoritative truth",
            Some(auth(4, reset, now)),
            Some(be(19, reset, older)),
            None,
            true,
            Some(auth(4, reset, now)),
            None,
        ),
        (
            "newer best-effort climb overlays authoritative truth",
            Some(auth(4, reset, older)),
            Some(be(19, reset, now)),
            None,
            true,
            Some(be(19, reset, now)),
            None,
        ),
        (
            "newer best-effort refill parks against authoritative truth",
            Some(auth(80, reset, older)),
            Some(be(2, reset, now)),
            None,
            true,
            Some(auth(80, reset, older)),
            Some(parked.clone()),
        ),
        (
            "newer best-effort refill confirms against authoritative truth",
            Some(auth(
                80,
                reset,
                now - SignedDuration::from_secs(REFILL_CONFIRM_SECS + 1),
            )),
            Some(be(2, reset, now)),
            Some(PendingRefill {
                first_seen_at: now - SignedDuration::from_secs(REFILL_CONFIRM_SECS),
                ..parked.clone()
            }),
            true,
            Some(be(2, reset, now)),
            None,
        ),
        (
            "authoritative truth wins equal stamps",
            Some(auth(4, reset, now)),
            Some(be(19, reset, now)),
            None,
            true,
            Some(auth(4, reset, now)),
            None,
        ),
        (
            "unstamped best-effort cannot overwrite authoritative truth",
            Some(auth(4, reset, now)),
            Some(RateLimitWindow {
                observed_at: None,
                ..be(19, reset, now)
            }),
            None,
            true,
            Some(auth(4, reset, now)),
            None,
        ),
        (
            "older authoritative climb cannot overwrite newer truth",
            Some(be(4, reset, now)),
            Some(auth(19, reset, older)),
            None,
            true,
            Some(be(4, reset, now)),
            None,
        ),
        (
            "unstamped authoritative climb cannot overwrite prior truth",
            Some(be(4, reset, now)),
            Some(RateLimitWindow {
                observed_at: None,
                ..auth(19, reset, now)
            }),
            None,
            true,
            Some(be(4, reset, now)),
            None,
        ),
        (
            "mid-range jitter never confirms",
            Some(be(80, reset, now)),
            Some(be(70, reset, now)),
            None,
            true,
            Some(be(80, reset, now)),
            None,
        ),
        (
            "lifted row carries without live input",
            Some(lifted.clone()),
            None,
            None,
            true,
            Some(lifted.clone()),
            None,
        ),
        (
            "real reading replaces lifted row",
            Some(lifted),
            Some(auth(1, reset, now)),
            None,
            true,
            Some(auth(1, reset, now)),
            None,
        ),
    ];

    for (name, prior, live, pending, producer, expected_truth, expected_pending) in cases {
        let actual = fuse_window(
            prior.as_ref(),
            live.as_ref(),
            pending.as_ref(),
            now,
            producer,
        );
        assert_eq!(actual, (expected_truth, expected_pending), "{name}");
    }
}

#[test]
fn best_effort_refill_requires_sustained_low_reading() {
    let now = fuse_now();
    let reset = now + SignedDuration::from_secs(3_600);
    let (truth, pending) = fuse_window(
        Some(&be(75, reset, now)),
        Some(&be(1, reset, now)),
        None,
        now,
        true,
    );
    assert_eq!(truth.unwrap().used_percentage, Some(75));
    let parked = pending.unwrap();
    assert_eq!(parked.used_percentage, 1);

    let before = now + SignedDuration::from_secs(REFILL_CONFIRM_SECS - 1);
    let (truth, pending) = fuse_window(
        Some(&be(75, reset, before)),
        Some(&be(2, reset, before)),
        Some(&parked),
        before,
        true,
    );
    assert_eq!(truth.unwrap().used_percentage, Some(75));
    assert!(pending.is_some());

    let after = now + SignedDuration::from_secs(REFILL_CONFIRM_SECS + 1);
    let (truth, pending) = fuse_window(
        Some(&be(75, reset, after)),
        Some(&be(3, reset, after)),
        Some(&parked),
        after,
        true,
    );
    assert_eq!(truth.unwrap().used_percentage, Some(3));
    assert!(pending.is_none());

    let (_, pending) = fuse_window(
        Some(&be(40, reset, now)),
        Some(&be(2, reset, now)),
        None,
        now,
        true,
    );
    let next = now + SignedDuration::from_secs(5);
    let (truth, pending) = fuse_window(
        Some(&be(40, reset, next)),
        Some(&be(41, reset, next)),
        pending.as_ref(),
        next,
        true,
    );
    assert_eq!(truth.unwrap().used_percentage, Some(41));
    assert!(pending.is_none());
}

fn write_claude_floor(runtime: &RuntimePaths, floor: Timestamp) {
    let record = crate::agents::account::ProviderRecord {
        stamps: crate::agents::account::AccountStamps {
            floor_at_ms: Some(u64::try_from(floor.as_millisecond()).unwrap()),
            ..Default::default()
        },
        ..Default::default()
    };
    super::super::accounts::write_accounts_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: BTreeMap::from([(login_key("claude"), record)]),
        },
    );
}

fn claude_durations(runtime: &RuntimePaths) -> Vec<Option<u32>> {
    let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(runtime));
    cache
        .entries
        .get(&login_key("claude").into())
        .map(|entry| {
            entry
                .limits
                .windows
                .iter()
                .map(|w| w.duration_mins)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn stored_windows_observed_before_the_identity_floor_are_not_prior_truth() {
    let floor = fuse_now();
    let reset = floor + SignedDuration::from_hours(4);
    let before = be(70, reset, floor - SignedDuration::from_hours(1));
    let after = RateLimitWindow {
        duration_mins: Some(10_080),
        ..be(
            40,
            reset + SignedDuration::from_hours(48),
            floor + SignedDuration::from_mins(1),
        )
    };
    for floored in [false, true] {
        let (_dir, workspace, runtime) = runtime();
        write_claude_windows(&runtime, vec![before.clone(), after.clone()]);
        if floored {
            write_claude_floor(&runtime, floor);
        }
        let mut producer = snapshot_with_panels(
            workspace.clone(),
            vec![provider_panel("claude", Vec::new())],
        );
        producer.now = fuse_now();
        refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
        let mut consumer =
            snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
        consumer.now = fuse_now();
        apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
        let shown: Vec<_> = consumer.providers[0]
            .windows
            .iter()
            .map(|window| window.duration_mins)
            .collect();
        let expected = if floored {
            vec![Some(10_080)]
        } else {
            vec![Some(300), Some(10_080)]
        };
        assert_eq!(shown, expected, "consumer display, floored: {floored}");
        assert_eq!(
            claude_durations(&runtime),
            expected,
            "persisted, floored: {floored}"
        );
    }
}

#[test]
fn live_windows_observed_before_the_identity_floor_stay_out_of_the_cache() {
    let floor = fuse_now();
    let reset = floor + SignedDuration::from_hours(4);
    for floored in [false, true] {
        let (_dir, workspace, runtime) = runtime();
        if floored {
            write_claude_floor(&runtime, floor);
        }
        let live = be(70, reset, floor - SignedDuration::from_secs(1));
        let mut producer =
            snapshot_with_panels(workspace, vec![provider_panel("claude", vec![live])]);
        producer.now = fuse_now();
        refresh_rate_limits(&mut producer, &runtime, &RoomLoginSet::native());
        let expected = if floored { vec![] } else { vec![Some(300)] };
        assert_eq!(claude_durations(&runtime), expected, "floored: {floored}");
    }
}

#[test]
fn a_usage_read_started_before_the_identity_floor_writes_nothing() {
    let (_dir, _workspace, runtime) = runtime();
    let floor = fuse_now();
    write_claude_floor(&runtime, floor);
    let reset = floor + SignedDuration::from_hours(4);
    let written = merge_account_rate_limits(
        &runtime,
        &login_key("claude"),
        AccountUsageIdentity::default(),
        AgentRateLimits {
            windows: vec![auth(70, reset, floor - SignedDuration::from_secs(1))],
        },
    );
    assert!(written.is_none());
    assert!(claude_durations(&runtime).is_empty());
}

#[test]
fn a_display_read_drops_cached_windows_from_before_the_identity_floor() {
    let floor = fuse_now();
    let reset = floor + SignedDuration::from_hours(4);
    let (_dir, workspace, runtime) = runtime();
    let after = RateLimitWindow {
        duration_mins: Some(10_080),
        ..be(40, reset, floor + SignedDuration::from_mins(1))
    };
    write_claude_windows(
        &runtime,
        vec![be(70, reset, floor - SignedDuration::from_hours(1)), after],
    );
    write_claude_floor(&runtime, floor);
    let mut consumer = snapshot_with_panels(workspace, vec![provider_panel("claude", Vec::new())]);
    consumer.now = fuse_now();
    apply_cached_rate_limits(&mut consumer, &runtime, &RoomLoginSet::native());
    let shown: Vec<_> = consumer.providers[0]
        .windows
        .iter()
        .map(|window| window.duration_mins)
        .collect();
    assert_eq!(shown, [Some(10_080)]);
}

#[test]
fn unchanged_populated_producer_pass_leaves_cache_file_and_mtime_untouched() {
    let (_dir, workspace, runtime) = runtime();
    let now = fuse_now();
    let reset = now + SignedDuration::from_hours(4);
    let live = auth(42, reset, now);
    let path = RateLimitsCache::shared_path(&runtime);
    let counters = crate::testkit::host_pass::thread_counters();

    let mut first = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![live.clone()])],
    );
    first.now = now;
    let before_seed = counters.get(crate::testkit::host_pass::Counter::RateLimitPublish);
    refresh_rate_limits(&mut first, &runtime, &RoomLoginSet::native());
    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::RateLimitPublish) - before_seed,
        1
    );

    let prior_mtime = std::time::SystemTime::now() - std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(prior_mtime)
        .unwrap();
    let expected_bytes = std::fs::read(&path).unwrap();
    let expected_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    let mut second = snapshot_with_panels(workspace, vec![provider_panel("claude", vec![live])]);
    second.now = now;
    let before_warm = counters.get(crate::testkit::host_pass::Counter::RateLimitPublish);
    refresh_rate_limits(&mut second, &runtime, &RoomLoginSet::native());

    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::RateLimitPublish) - before_warm,
        0
    );
    assert_eq!(std::fs::read(&path).unwrap(), expected_bytes);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        expected_mtime
    );
    assert_eq!(second.providers[0].windows[0].used_percentage, Some(42));
}

#[test]
fn changed_entry_publishes_rate_limits_cache_once() {
    let (_dir, workspace, runtime) = runtime();
    let now = fuse_now();
    let reset = now + SignedDuration::from_hours(4);
    let path = RateLimitsCache::shared_path(&runtime);
    let counters = crate::testkit::host_pass::thread_counters();

    let mut seed = snapshot_with_panels(
        workspace.clone(),
        vec![provider_panel("claude", vec![auth(42, reset, now)])],
    );
    seed.now = now;
    refresh_rate_limits(&mut seed, &runtime, &RoomLoginSet::native());

    let mut changed = snapshot_with_panels(
        workspace,
        vec![provider_panel("claude", vec![auth(55, reset, now)])],
    );
    changed.now = now;
    let before = counters.get(crate::testkit::host_pass::Counter::RateLimitPublish);
    refresh_rate_limits(&mut changed, &runtime, &RoomLoginSet::native());

    assert_eq!(
        counters.get(crate::testkit::host_pass::Counter::RateLimitPublish) - before,
        1
    );
    let persisted = read_rate_limits_cache(&path);
    assert!(persisted.refreshed_at_ms > 0);
    assert_eq!(
        persisted.entries[&login_key("claude").into()]
            .limits
            .windows[0]
            .used_percentage,
        Some(55)
    );
}
