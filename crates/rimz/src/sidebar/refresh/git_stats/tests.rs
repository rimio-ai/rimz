use super::*;
use crate::ids::WorkspaceId;
use crate::sidebar::test_support::{activity_row, pane, root_agent, worktree_group};
use crate::sidebar::timing::GIT_ACTIVITY_WINDOW;
use crate::store::snapshot::SidebarWorktreeKind;
use jiff::Timestamp;
use std::process::Command;

mod index_refresh;

#[test]
fn marked_subfolder_shell_demands_checkout_root_not_its_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("worktrees/link-notices");
    let subfolder = worktree.join(".rimz");
    std::fs::create_dir_all(&subfolder).unwrap();
    for with_agent in [true, false] {
        let mut agent = root_agent("claude", "stamped", None);
        agent.channel = Some("link-notices".to_owned());
        agent.worktree_path = Some(worktree.display().to_string());
        agent.worktree_branch = Some("link-notices".to_owned());
        agent.pane = Some(pane("%1", "claude", worktree.to_str().unwrap()));
        let mut panes = vec![pane("%2", "zsh", subfolder.to_str().unwrap())];
        if with_agent {
            panes.push(agent.pane.clone().unwrap());
        }
        let snapshot = SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(dir.path()),
            if with_agent { vec![agent] } else { Vec::new() },
            Timestamp::now(),
        )
        .with_project_root(Some(dir.path().to_path_buf()))
        .with_worktree_roots(
            vec![worktree.clone()],
            BTreeMap::from([(worktree.clone(), "link-notices".to_owned())]),
        )
        .with_live_panes(panes, None);
        assert_eq!(
            snapshot
                .worktree_groups
                .iter()
                .map(|group| group.key.as_str())
                .collect::<Vec<_>>(),
            ["channel:link-notices"]
        );
        assert_eq!(
            needed_worktree_paths(&snapshot, Default::default()),
            [worktree.display().to_string()]
        );
    }
}

#[test]
fn rowless_active_and_parked_groups_supply_the_run_scope_to_git_demand() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let path = dir.path().to_string_lossy().into_owned();
    let marker = crate::worktree::WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 1,
        name: "lane".into(),
        branch: "lane".into(),
        base_branch: None,
        from_pr: None,
        base_ref: "HEAD".into(),
        repo_root: dir.path().to_path_buf(),
        worktree_path: dir.path().to_path_buf(),
        created_at: Timestamp::UNIX_EPOCH,
        pr_head: None,
    };
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(
        dir.path().join(".git/rimz-worktree.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    {
        let mut snapshot =
            SidebarSnapshot::build_with_agents(workspace.clone(), vec![], Timestamp::UNIX_EPOCH);
        let mut group = worktree_group(dir.path(), Vec::new());
        group.kind = SidebarWorktreeKind::Channel;
        group.key = "channel:lane".into();
        group.label = "lane".into();
        group.workflows = vec![
            serde_json::from_value(serde_json::json!({
                "run": crate::ids::WorkflowRunId::new(), "workflow":"land", "scope_path":path,
                "step":{"summary":"watch", "word":"watching", "asking":false, "opened":snapshot.now},
                "open":1, "created_at":snapshot.now, "agent":null
            }))
            .unwrap(),
        ];
        snapshot.worktree_groups = vec![group].into();
        assert_eq!(
            needed_worktree_paths(&snapshot, BTreeSet::new()),
            std::slice::from_ref(&path),
            "a live run's checkout stays probed"
        );
        assert!(
            hot_worktree_paths(&snapshot).is_empty(),
            "a run alone supplies no row heat"
        );
    }
}

fn hot_paths(paths: impl IntoIterator<Item = String>) -> BTreeMap<String, HotWorktree> {
    paths
        .into_iter()
        .map(|path| {
            (
                path,
                HotWorktree {
                    latest_activity_ms: 0,
                    tool_hooked: false,
                },
            )
        })
        .collect()
}

#[test]
fn hot_git_gate_obeys_floor_activity_and_quiet_fallback() {
    let path = "/wt".to_owned();
    let needed = [path.clone()];
    let cache = DiffStatsCache {
        entries: BTreeMap::from([(
            path.clone(),
            DiffStatsCacheEntry {
                refreshed_at_ms: 1_000,
                commit_refreshed_at_ms: Some(1_000),
                ..Default::default()
            },
        )]),
    };
    for (activity, hooked, at, expected) in [
        (999, true, 6_001, false),
        (999, true, 61_000, false),
        (999, true, 61_001, true),
        (1_000, true, 6_000, false),
        (1_000, true, 6_001, true),
        (1_001, true, 6_000, false),
        (1_001, true, 6_001, true),
        (90_000, true, 6_001, true),
        (90_000, true, 500, false),
        (999, false, 6_000, false),
        (999, false, 6_001, true),
    ] {
        let hot = BTreeMap::from([(
            path.clone(),
            HotWorktree {
                latest_activity_ms: activity,
                tool_hooked: hooked,
            },
        )]);
        let due = stale_paths(
            &cache,
            &HashMap::new(),
            &needed,
            &BTreeSet::new(),
            &hot,
            &BTreeSet::new(),
            &BTreeMap::new(),
            at,
        );
        assert_eq!(
            due,
            if expected {
                vec![(path.clone(), DueFacts::all())]
            } else {
                vec![]
            },
            "activity={activity}, hooked={hooked}, at={at}"
        );
    }

    for (local, commit) in [(1_000, 6_000), (6_000, 1_000)] {
        let mut split = cache.clone();
        let entry = split.entries.get_mut(&path).unwrap();
        entry.refreshed_at_ms = local;
        entry.commit_refreshed_at_ms = Some(commit);
        let hot = BTreeMap::from([(
            path.clone(),
            HotWorktree {
                latest_activity_ms: 2_000,
                tool_hooked: true,
            },
        )]);
        assert_eq!(
            stale_paths(
                &split,
                &HashMap::new(),
                &needed,
                &BTreeSet::new(),
                &hot,
                &BTreeSet::new(),
                &BTreeMap::new(),
                6_501,
            ),
            vec![(path.clone(), DueFacts::all())],
            "each half compares activity with its own stamp"
        );
    }
    let hot = BTreeMap::from([(
        path.clone(),
        HotWorktree {
            latest_activity_ms: 999,
            tool_hooked: true,
        },
    )]);
    for (at, local, commit) in [
        (4_000, false, false),
        (4_001, true, false),
        (11_000, true, false),
        (11_001, true, true),
    ] {
        assert_eq!(
            stale_paths(
                &cache,
                &HashMap::new(),
                &needed,
                &BTreeSet::from([path.clone()]),
                &hot,
                &BTreeSet::new(),
                &BTreeMap::new(),
                at,
            ),
            if local || commit {
                vec![(path.clone(), DueFacts { local, commit })]
            } else {
                vec![]
            },
            "focused facts ignore quiet hot activity at {at}"
        );
    }
}

#[test]
fn hot_map_merges_activity_and_hook_coverage_across_agent_groups() {
    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::from_second(1_750_000_000).unwrap();
    let latest = now - SignedDuration::from_secs(1);
    let (cold, warm) = (180, 30);
    for (running_kind, recent_kind, split, hooked) in [
        ("claude", "claude", Some(("claude", cold)), true),
        ("claude", "claude", Some(("unregistered", cold)), true),
        ("unregistered", "unregistered", None, false),
        ("claude", "unregistered", None, false),
        ("claude", "claude", Some(("unregistered", warm)), false),
    ] {
        let mut running = activity_row(
            true,
            Some(AgentStatus::Running),
            now - SignedDuration::from_secs(120),
            dir.path(),
        );
        running.name = running_kind.into();
        let mut recent = activity_row(true, Some(AgentStatus::Idle), latest, dir.path());
        recent.name = recent_kind.into();
        let process = activity_row(
            false,
            None,
            now + SignedDuration::from_secs(120),
            dir.path(),
        );
        let mut groups = vec![worktree_group(dir.path(), vec![running, recent, process])];
        if let Some((kind, age)) = split {
            let mut row = activity_row(
                true,
                Some(AgentStatus::Idle),
                now - SignedDuration::from_secs(age),
                dir.path(),
            );
            row.name = kind.into();
            let mut group = worktree_group(dir.path(), vec![row]);
            group.key.push_str("\nother-branch");
            groups.push(group);
        }
        let mut snapshot =
            SidebarSnapshot::build(WorkspaceId::from_project_root(dir.path()), vec![], now);
        snapshot.worktree_groups = groups.into();
        assert_eq!(
            hot_worktree_paths(&snapshot),
            BTreeMap::from([(
                dir.path().display().to_string(),
                HotWorktree {
                    latest_activity_ms: latest.as_millisecond() as u64,
                    tool_hooked: hooked,
                },
            )]),
            "running={running_kind}, recent={recent_kind}, split={split:?}"
        );
    }
}

#[test]
fn diff_stats_pass_stamp_keeps_a_tool_call_during_git_due() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let (_dir, runtime) = runtime_for(repo.path());
    let path = repo.path_str().to_owned();
    let started = BACKLOG_NOW_MS;
    let cache = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &hot_paths([path.clone()]),
        &BTreeSet::new(),
        started,
        RefreshPass::Host,
        0,
        &mut GitRefreshState::default(),
    );
    let mut snapshot = SidebarSnapshot::build(
        runtime.workspace_id.clone(),
        vec![],
        Timestamp::from_millisecond((started + 5_001) as i64).unwrap(),
    );
    snapshot.worktree_groups = vec![worktree_group(
        repo.path(),
        vec![activity_row(
            true,
            Some(AgentStatus::Running),
            Timestamp::from_millisecond((started + 1) as i64).unwrap(),
            repo.path(),
        )],
    )]
    .into();
    let due = stale_paths(
        &cache,
        &HashMap::new(),
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &hot_worktree_paths(&snapshot),
        &BTreeSet::new(),
        &BTreeMap::new(),
        started + 5_001,
    );
    let entry = &cache.entries[&path];
    assert_eq!(
        (entry.refreshed_at_ms, entry.commit_refreshed_at_ms, due),
        (started, Some(started), vec![(path, DueFacts::all())]),
    );
}

#[test]
fn condition_scopes_union_with_panes_without_duplicates() {
    let pane_dir = tempfile::tempdir().unwrap();
    let condition_dir = tempfile::tempdir().unwrap();
    let mut snapshot = SidebarSnapshot::build(
        WorkspaceId::from_project_root(pane_dir.path()),
        vec![],
        Timestamp::now(),
    );
    snapshot.worktree_groups = vec![worktree_group(pane_dir.path(), vec![])].into();
    let scopes = BTreeSet::from([
        pane_dir.path().display().to_string(),
        condition_dir.path().display().to_string(),
    ]);
    let needed = needed_worktree_paths(&snapshot, scopes.clone());
    assert_eq!(needed.len(), 2);
    assert_eq!(needed.into_iter().collect::<BTreeSet<_>>(), scopes);
}

#[test]
fn condition_catalog_supplies_pane_free_probe_scopes() {
    use crate::config::{TaskEntry, Tasks};
    use crate::harness::schedule::{arming, probe};

    let root = tempfile::tempdir().unwrap();
    let scope = root.path().join("checkout");
    std::fs::create_dir(&scope).unwrap();
    let paths = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime =
        crate::RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path())
            .unwrap();
    let entry = TaskEntry {
        root: root.path().to_owned(),
        dir: Some(scope.clone()),
        when: Some(vec!["ci=passed".to_owned()]),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    };
    let tasks = Tasks(BTreeMap::from([
        ("live".to_owned(), entry.clone()),
        (
            "pr".to_owned(),
            TaskEntry {
                dir: Some(root.path().to_owned()),
                when: Some(vec![
                    "pr[feat/x]=merged && pr.queue[feat/x]=queued && ci[other]!=failed".to_owned(),
                ]),
                ..entry.clone()
            },
        ),
        (
            "disabled".to_owned(),
            TaskEntry {
                dir: Some(root.path().to_owned()),
                ..entry.clone()
            },
        ),
        (
            "paused".to_owned(),
            TaskEntry {
                dir: Some(root.path().to_owned()),
                ..entry.clone()
            },
        ),
        (
            "invalid".to_owned(),
            TaskEntry {
                when: Some(vec!["ci=typo".to_owned()]),
                ..entry.clone()
            },
        ),
        (
            "stage".to_owned(),
            TaskEntry {
                dir: Some(root.path().to_owned()),
                when: Some(vec!["team.stage=Done".to_owned()]),
                ..entry.clone()
            },
        ),
        (
            "missing".to_owned(),
            TaskEntry {
                dir: Some(root.path().join("missing")),
                ..entry.clone()
            },
        ),
        (
            "foreign".to_owned(),
            TaskEntry {
                root: scope.clone(),
                ..entry
            },
        ),
    ]));
    let catalog_path = crate::StatePaths::class_path(
        &paths.root,
        crate::disk::paths::Class::Records,
        "loop-instances.json",
    );
    std::fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
    std::fs::write(&catalog_path, serde_json::to_vec(&tasks).unwrap()).unwrap();
    let catalog = crate::harness::schedule::catalog::TaskCatalog::load_lenient(Some(root.path()));
    arming::disable(&catalog.visible()["disabled"].binding("disabled"), None).unwrap();
    let paused = &catalog.visible()["paused"];
    arming::pause(
        &paused.binding("paused"),
        paused.source(),
        Timestamp::now()
            .checked_add(std::time::Duration::from_secs(3600))
            .unwrap(),
    )
    .unwrap();
    let snapshot = SidebarSnapshot::build(runtime.workspace_id.clone(), vec![], Timestamp::now());
    let demand = probe::probe_demand(&runtime, Some(root.path()));
    assert_eq!(
        demand.get(&root.path().display().to_string()),
        Some(&BTreeSet::from(["feat/x".to_owned(), "other".to_owned()]))
    );
    assert!(demand[&scope.display().to_string()].is_empty());
    let needed = needed_worktree_paths(&snapshot, demand.into_keys().collect());
    assert_eq!(
        needed,
        vec![
            root.path().display().to_string(),
            scope.display().to_string()
        ]
    );
    std::fs::remove_file(catalog_path).unwrap();
    assert!(probe::probe_demand(&runtime, Some(root.path())).is_empty());
}

#[test]
fn live_forge_signal_tasks_hold_their_literal_branch_under_the_project_root() {
    use crate::config::{TaskEntry, Tasks};
    use crate::harness::schedule::{arming, probe};

    let root = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime =
        crate::RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path())
            .unwrap();
    let signal = |selector: &str, matches: &[(&str, &str)]| TaskEntry {
        root: root.path().to_owned(),
        signal: Some(selector.to_owned()),
        matches: Some(
            matches
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        ),
        // A row on a signal is a team binding's, the one writer of such a row.
        team: Some("binding#root".parse().unwrap()),
        repeat: true,
        ..TaskEntry::default()
    };
    let tasks = Tasks(BTreeMap::from([
        (
            "exact".to_owned(),
            signal("ci.passed", &[("branch", "sig/a")]),
        ),
        ("family".to_owned(), signal("pr.*", &[("branch", "sig/b")])),
        (
            "condition".to_owned(),
            TaskEntry {
                signal: None,
                matches: None,
                repeat: false,
                when: Some(vec!["ci[sig/a]=passed".to_owned()]),
                dir: Some(root.path().to_owned()),
                team: None,
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                ..signal("", &[])
            },
        ),
        ("wildcard".to_owned(), signal("ci.*", &[("branch", "*")])),
        ("path".to_owned(), signal("ci.failed", &[("path", "/repo")])),
        (
            "other".to_owned(),
            signal("deploy.done", &[("branch", "sig/c")]),
        ),
        (
            "paused".to_owned(),
            signal("ci.passed", &[("branch", "sig/d")]),
        ),
        (
            "disabled".to_owned(),
            signal("pr.merged", &[("branch", "sig/e")]),
        ),
    ]));
    let catalog_path = crate::StatePaths::class_path(
        &paths.root,
        crate::disk::paths::Class::Records,
        "loop-instances.json",
    );
    std::fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
    std::fs::write(&catalog_path, serde_json::to_vec(&tasks).unwrap()).unwrap();
    let catalog = crate::harness::schedule::catalog::TaskCatalog::load_lenient(Some(root.path()));
    arming::disable(&catalog.visible()["disabled"].binding("disabled"), None).unwrap();
    let paused = &catalog.visible()["paused"];
    arming::pause(
        &paused.binding("paused"),
        paused.source(),
        Timestamp::now()
            .checked_add(std::time::Duration::from_secs(3600))
            .unwrap(),
    )
    .unwrap();

    assert_eq!(
        probe::probe_demand(&runtime, Some(root.path())),
        BTreeMap::from([(
            root.path().display().to_string(),
            BTreeSet::from(["sig/a".to_owned(), "sig/b".to_owned()])
        )]),
        "a signal and a condition on one branch share one demand entry"
    );
    std::fs::remove_file(catalog_path).unwrap();
    assert!(probe::probe_demand(&runtime, Some(root.path())).is_empty());
}

#[test]
fn active_workflows_supply_pane_free_forge_scopes_and_branches() {
    use crate::config::{TaskEntry, Tasks};
    use crate::harness::schedule::probe;
    use crate::ids::WorkflowRunId;
    use crate::store::workflow_run::{Ended, Ending, Record, Work};

    let root = tempfile::tempdir().unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let checkout = root.path().join("checkout");
    let unscoped = root.path().join("unscoped");
    let now = Timestamp::now();
    for (scope, ended, work, when) in [
        (
            "checkout",
            false,
            Work::Watch,
            "ci=passed && (pr[feat/x]=merged || pr.queue[queue/x]=queued)",
        ),
        (
            "checkout",
            false,
            Work::Watch,
            "ci[other]=passed && pr[feat/x]=open",
        ),
        ("unscoped", false, Work::Watch, "pr=open"),
        ("stage", false, Work::Watch, "team.stage=Done"),
        ("window", false, Work::Watch, "window.5h.left>=40"),
        ("agent", false, Work::Due, "pr=open"),
        ("ended", true, Work::Watch, "pr=open"),
        ("invalid", false, Work::Watch, "ci=typo"),
    ] {
        let scope = root.path().join(scope);
        std::fs::create_dir_all(&scope).unwrap();
        let id = WorkflowRunId::new();
        let mut record = Record {
            created_at: now,
            ended: ended.then_some(Ended {
                ending: Ending::Canceled,
                at: now,
                open: Vec::new(),
            }),
            ..Record::sample(id.clone(), &scope.canonicalize().unwrap())
        }
        .with_step(1, "probe", work);
        record.open.get_mut(&1).unwrap().object = serde_json::json!({ "when": when });
        let paths = state.workflow_run(&id);
        std::fs::create_dir_all(&paths.home).unwrap();
        std::fs::write(paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    }
    let catalog_path = crate::StatePaths::class_path(
        &state.root,
        crate::disk::paths::Class::Records,
        "loop-instances.json",
    );
    let tasks = Tasks(BTreeMap::from([(
        "loop".to_owned(),
        TaskEntry {
            root: root.path().to_owned(),
            dir: Some(checkout.clone()),
            when: Some(vec!["ci[loop]=passed".into()]),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            ..TaskEntry::default()
        },
    )]));
    std::fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
    std::fs::write(catalog_path, serde_json::to_vec(&tasks).unwrap()).unwrap();

    let demand = probe::probe_demand(&runtime, Some(root.path()));
    assert_eq!(
        demand,
        BTreeMap::from([
            (
                checkout.display().to_string(),
                BTreeSet::from_iter(["feat/x", "loop", "other", "queue/x"].map(str::to_owned))
            ),
            (unscoped.display().to_string(), BTreeSet::new())
        ])
    );
    let snapshot = SidebarSnapshot::build(runtime.workspace_id.clone(), vec![], now);
    assert_eq!(
        needed_worktree_paths(&snapshot, demand.into_keys().collect()),
        vec![
            checkout.display().to_string(),
            unscoped.display().to_string()
        ]
    );
    assert!(probe::probe_demand(&runtime, None).is_empty());

    let runs = state.workflow_run(&WorkflowRunId::new());
    let runs_dir = runs.home.parent().unwrap();
    std::fs::remove_dir_all(runs_dir).unwrap();
    std::fs::write(runs_dir, "not a directory").unwrap();
    assert_eq!(
        probe::probe_demand(&runtime, Some(root.path())),
        BTreeMap::from([(
            checkout.display().to_string(),
            BTreeSet::from(["loop".to_owned()])
        )])
    );
}

#[test]
fn git_cache_freshness_boundaries_are_inclusive() {
    let entry = DiffStatsCacheEntry {
        refreshed_at_ms: 1_000,
        commit_refreshed_at_ms: Some(1_000),
        added: None,
        removed: None,
        commits: None,
        behind: None,
        trunk: None,
        branch: None,
        clean: None,
        landed: None,
        did_work: None,
        merge_in_progress: None,
        ..DiffStatsCacheEntry::default()
    };
    let fast = DIFF_STATS_TTL.as_millis() as u64;
    let idle = DIFF_STATS_IDLE_TTL.as_millis() as u64;

    assert!(entry.local_fresh_for(1_000 + fast, DIFF_STATS_TTL));
    assert!(!entry.local_fresh_for(1_001 + fast, DIFF_STATS_TTL));
    assert!(entry.commit_fresh_for(1_000 + fast, DIFF_STATS_TTL));
    assert!(!entry.commit_fresh_for(1_001 + fast, DIFF_STATS_TTL));
    assert!(entry.local_fresh_for(1_000 + idle, DIFF_STATS_IDLE_TTL));
    assert!(!entry.local_fresh_for(1_001 + idle, DIFF_STATS_IDLE_TTL));
    // The tiering's whole point: a hot-stale entry is idle-fresh, so an idle
    // worktree skips the forks a hot one pays.
    assert!(entry.local_fresh_for(1_001 + fast, DIFF_STATS_IDLE_TTL));

    // The populated fields round-trip through the cache entry.
    let populated = DiffStatsCacheEntry {
        refreshed_at_ms: 1_000,
        commit_refreshed_at_ms: Some(1_000),
        added: Some(2),
        removed: Some(1),
        commits: Some(4),
        behind: Some(2),
        trunk: Some("main".to_owned()),
        branch: Some("feature-migration".to_owned()),
        clean: Some(true),
        landed: Some(true),
        did_work: Some(true),
        merge_in_progress: Some(false),
        ..DiffStatsCacheEntry::default()
    };
    assert_eq!(
        populated.stats(),
        Some(DiffStats {
            added: 2,
            removed: 1,
        })
    );

    // An old producer's cache entry predates the `clean`, `landed`, and
    // `from_pr` columns; serde defaults read them back as "not probed" (`None`),
    // never facts it cannot prove.
    let legacy: DiffStatsCacheEntry = serde_json::from_str(
            r#"{"refreshed_at_ms":1000,"added":0,"removed":0,"commits":0,"behind":3,"trunk":"main","branch":"feat"}"#,
        )
        .unwrap();
    assert_eq!(legacy.clean, None);
    assert_eq!(legacy.landed, None);
    assert_eq!(legacy.from_pr, None);
    assert_eq!(legacy.stats(), Some(DiffStats::default()));
    assert!(
        !legacy.commit_fresh_for(1_000, DIFF_STATS_TTL),
        "pre-split entries refresh commit facts once"
    );

    let cache = WorktreeRootsCache {
        refreshed_at_ms: 1_000,
        roots: Vec::new(),
        marker_names: Default::default(),
    };
    let ttl = WORKTREE_ROOTS_TTL.as_millis() as u64;
    assert!(cache.is_fresh(1_000 + ttl));
    assert!(!cache.is_fresh(1_001 + ttl));
    // A clock that ran backwards reads fresh (saturating).
    assert!(cache.is_fresh(500));
}

#[test]
fn hibernated_tier_sits_below_focus_and_hot_above_idle() {
    let none = BTreeSet::new();
    let held = BTreeSet::from(["/wt".to_owned()]);
    let entry = DiffStatsCacheEntry {
        refreshed_at_ms: 1_000,
        commit_refreshed_at_ms: Some(1_000),
        clean: Some(true),
        landed: Some(true),
        ..Default::default()
    };
    let ttl = crate::sidebar::timing::DIFF_STATS_HIBERNATED_TTL;
    assert_eq!(ttl, Duration::from_secs(600));
    let hot = hot_paths(held.clone());
    assert_eq!(
        diff_stats_tier("/wt", &none, &BTreeMap::new(), &held),
        (ttl, ttl)
    );
    assert_eq!(
        diff_stats_tier("/wt", &held, &hot, &held),
        (DIFF_STATS_FOCUSED_LOCAL_TTL, DIFF_STATS_FOCUSED_COMMIT_TTL)
    );
    assert_eq!(
        diff_stats_tier("/wt", &none, &hot, &held),
        (DIFF_STATS_TTL, DIFF_STATS_TTL)
    );
    let cache = DiffStatsCache {
        entries: BTreeMap::from([("/wt".into(), entry)]),
    };
    for (at, held_paths, due) in [
        (1_000 + ttl.as_millis() as u64, &held, false),
        (1_001 + ttl.as_millis() as u64, &held, true),
        (1_001 + DIFF_STATS_IDLE_TTL.as_millis() as u64, &none, true),
    ] {
        assert_eq!(
            !stale_paths(
                &cache,
                &HashMap::new(),
                &["/wt".into()],
                &none,
                &BTreeMap::new(),
                held_paths,
                &BTreeMap::new(),
                at
            )
            .is_empty(),
            due
        );
    }
}

#[test]
fn hibernated_paths_require_every_row_sharing_the_place_and_ignore_conditions() {
    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::now();
    let mut held = root_agent("claude", "held", None);
    held.hibernation = Some(crate::agents::state::Hibernation {
        frozen_at: now,
        reclaimed_bytes: 0,
        step: 0,
        wake_error: None,
        unloaded_at: None,
    });
    let mut ended = root_agent("claude", "ended", None);
    ended.ended_at = Some(now);
    let live = root_agent("claude", "live", None);
    let mut snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(dir.path()),
        vec![held, ended, live],
        now,
    );
    let path = dir.path().to_str().unwrap().to_owned();
    let only = BTreeSet::from([path.clone()]);
    for (other, is_agent, demanded, expected) in [
        ("ended", true, false, only.clone()),
        ("ended", false, false, BTreeSet::new()),
        ("live", true, false, BTreeSet::new()),
        ("missing", true, false, BTreeSet::new()),
        ("ended", true, true, BTreeSet::new()),
    ] {
        let mut first = activity_row(true, Some(AgentStatus::Idle), now, dir.path());
        first.id = "held".into();
        let mut second = activity_row(is_agent, Some(AgentStatus::Idle), now, dir.path());
        second.id = other.into();
        let mut named_lane = worktree_group(dir.path(), vec![second]);
        named_lane.key = "channel:other".to_owned();
        snapshot.worktree_groups = vec![worktree_group(dir.path(), vec![first]), named_lane].into();
        let scopes = if demanded {
            only.clone()
        } else {
            BTreeSet::new()
        };
        assert_eq!(
            hibernated_worktree_paths(&snapshot, &scopes),
            expected,
            "other={other} is_agent={is_agent} demanded={demanded}"
        );
    }
    let mut thawed = snapshot.clone();
    std::sync::Arc::make_mut(&mut thawed.agents)[0].hibernation = None;
    assert!(hibernated_worktree_paths(&thawed, &BTreeSet::new()).is_empty());
    let ended = &mut std::sync::Arc::make_mut(&mut snapshot.agents)[0];
    ended.ended_at = Some(now);
    assert!(
        hibernated_worktree_paths(&snapshot, &BTreeSet::new()).is_empty(),
        "at least one open hibernated agent is required"
    );
}

#[test]
fn thaw_force_accepts_only_peer_stamps_after_both_baselines() {
    let path = "/wt".to_owned();
    let needed = [path.clone()];
    let thawed = BTreeMap::from([(path.clone(), (1_000, 1_000))]);
    let none = BTreeSet::new();
    let mut observations = Vec::new();
    for (local, commit) in [
        (1_000, Some(1_000)),
        (1_001, Some(1_000)),
        (1_000, Some(1_001)),
        (1_001, Some(1_001)),
        (1_001, None),
    ] {
        let cache = DiffStatsCache {
            entries: BTreeMap::from([(
                path.clone(),
                DiffStatsCacheEntry {
                    refreshed_at_ms: local,
                    commit_refreshed_at_ms: commit,
                    ..Default::default()
                },
            )]),
        };
        observations.push(
            !stale_paths(
                &cache,
                &HashMap::new(),
                &needed,
                &none,
                &BTreeMap::new(),
                &none,
                &thawed,
                1_001,
            )
            .is_empty(),
        );
    }
    assert_eq!(observations, [true, true, true, false, true]);
}

#[test]
fn idle_tier_boundaries_and_precedence() {
    let path = "/wt";
    let settled = DiffStatsCacheEntry {
        refreshed_at_ms: 1_000,
        commit_refreshed_at_ms: Some(1_000),
        clean: Some(true),
        landed: Some(true),
        ..DiffStatsCacheEntry::default()
    };
    let none = BTreeSet::new();
    let only = BTreeSet::from([path.to_owned()]);
    let needed = [path.to_owned()];
    let due_at = |entry: &DiffStatsCacheEntry,
                  focused: &BTreeSet<String>,
                  hot: &BTreeMap<String, HotWorktree>,
                  at: u64| {
        let cache = DiffStatsCache {
            entries: BTreeMap::from([(path.to_owned(), entry.clone())]),
        };
        !stale_paths(
            &cache,
            &HashMap::new(),
            &needed,
            focused,
            hot,
            &none,
            &BTreeMap::new(),
            at,
        )
        .is_empty()
    };
    let idle = DIFF_STATS_IDLE_TTL.as_millis() as u64;
    assert_eq!(DIFF_STATS_IDLE_TTL, Duration::from_secs(300));

    assert!(!due_at(&settled, &none, &BTreeMap::new(), 1_000 + idle));
    assert!(due_at(&settled, &none, &BTreeMap::new(), 1_001 + idle));

    // Focused and hot win over idle, including clean and landed entries.
    assert!(due_at(&settled, &only, &BTreeMap::new(), 1_000 + 11_000));
    assert!(due_at(
        &settled,
        &none,
        &hot_paths(only),
        1_001 + DIFF_STATS_TTL.as_millis() as u64
    ));

    // Clean and landed facts do not change the idle cadence.
    for unsettled in [
        DiffStatsCacheEntry {
            clean: None,
            ..settled.clone()
        },
        DiffStatsCacheEntry {
            clean: Some(false),
            ..settled.clone()
        },
        DiffStatsCacheEntry {
            landed: None,
            ..settled.clone()
        },
        DiffStatsCacheEntry {
            landed: Some(false),
            ..settled.clone()
        },
    ] {
        assert!(!due_at(&unsettled, &none, &BTreeMap::new(), 1_000 + idle));
        assert!(due_at(&unsettled, &none, &BTreeMap::new(), 1_001 + idle));
    }

    // A missing entry is due in full.
    let empty = DiffStatsCache::default();
    assert_eq!(
        stale_paths(
            &empty,
            &HashMap::new(),
            &needed,
            &none,
            &BTreeMap::new(),
            &none,
            &BTreeMap::new(),
            1
        ),
        vec![(path.to_owned(), DueFacts::all())]
    );
}

/// A minimal agent/process row for the hot-set tests: only the fields
/// `hot_worktree_paths` reads vary.
/// The hot set, boundary-exact at `GIT_ACTIVITY_WINDOW`: running rows are hot
/// regardless of activity age, recent activity is hot through exactly the
/// window, process-only and `External`-kind groups are cold, and a dead dir
/// is excluded just as `needed_worktree_paths` excludes it.
#[test]
fn hot_worktree_paths_keys_on_running_or_recent_agent_rows() {
    let dir = tempfile::tempdir().unwrap();
    let wt = |name: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let now = Timestamp::from_second(1_750_000_000).unwrap();
    let window = SignedDuration::try_from(GIT_ACTIVITY_WINDOW).unwrap();
    let stale_activity = now - window - SignedDuration::from_secs(1);

    let running = wt("running");
    let recent = wt("recent");
    let boundary = wt("boundary");
    let idle = wt("idle");
    let procs = wt("procs");
    let external_kind = wt("external-kind");
    let dead = dir.path().join("dead-dir");

    let mut snapshot =
        SidebarSnapshot::build(WorkspaceId::from_project_root(dir.path()), Vec::new(), now);
    snapshot.worktree_groups = vec![
        // Running carries hotness on its own — its activity stamp is stale.
        worktree_group(
            &running,
            vec![activity_row(
                true,
                Some(AgentStatus::Running),
                stale_activity,
                &running,
            )],
        ),
        worktree_group(
            &recent,
            vec![activity_row(
                true,
                Some(AgentStatus::Idle),
                now - SignedDuration::from_secs(1),
                &recent,
            )],
        ),
        // Exactly the window boundary stays hot (<=, matching the TTL gates).
        worktree_group(
            &boundary,
            vec![activity_row(
                true,
                Some(AgentStatus::Idle),
                now - window,
                &boundary,
            )],
        ),
        worktree_group(
            &idle,
            vec![activity_row(
                true,
                Some(AgentStatus::Idle),
                stale_activity,
                &idle,
            )],
        ),
        // A busy process row is not an agent row: cold by definition.
        worktree_group(&procs, vec![activity_row(false, None, now, &procs)]),
        // An External-kind group never reaches the git refresh.
        {
            let mut group = worktree_group(
                &external_kind,
                vec![activity_row(
                    true,
                    Some(AgentStatus::Running),
                    now,
                    &external_kind,
                )],
            );
            group.kind = crate::store::snapshot::SidebarWorktreeKind::External;
            group
        },
        // A running agent in a since-removed dir: hot <= needed, so excluded.
        worktree_group(
            &dead,
            vec![activity_row(true, Some(AgentStatus::Running), now, &dead)],
        ),
    ]
    .into();

    let hot = hot_worktree_paths(&snapshot);

    let path_of = |p: &Path| p.display().to_string();
    assert!(hot.contains_key(&path_of(&running)));
    assert!(hot.contains_key(&path_of(&recent)));
    assert!(
        hot.contains_key(&path_of(&boundary)),
        "boundary-exact: <= window"
    );
    assert!(!hot.contains_key(&path_of(&idle)), "stale activity is cold");
    assert!(
        !hot.contains_key(&path_of(&procs)),
        "process rows carry no heat"
    );
    assert!(!hot.contains_key(&path_of(&external_kind)));
    assert!(
        !hot.contains_key(&path_of(&dead)),
        "hot is a subset of needed"
    );
    assert_eq!(hot.len(), 3);
}

/// A future-stamped row (clock skew between writers) reads as hot — the safe
/// direction, mirroring the saturating TTL convention.
#[test]
fn hot_worktree_paths_treats_future_activity_as_hot() {
    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::from_second(1_750_000_000).unwrap();
    let mut snapshot =
        SidebarSnapshot::build(WorkspaceId::from_project_root(dir.path()), Vec::new(), now);
    snapshot.worktree_groups = vec![worktree_group(
        dir.path(),
        vec![activity_row(
            true,
            Some(AgentStatus::Idle),
            now + SignedDuration::from_secs(120),
            dir.path(),
        )],
    )]
    .into();

    assert!(hot_worktree_paths(&snapshot).contains_key(&dir.path().display().to_string()));
}

#[test]
fn focused_worktree_paths_keys_on_viewed_row_panes() {
    let dir = tempfile::tempdir().unwrap();
    let wt = |name: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let focused = wt("focused");
    let background = wt("background");
    let external_kind = wt("external-kind");
    let dead = dir.path().join("dead-dir");
    let now = Timestamp::from_second(1_750_000_000).unwrap();

    let row = |raw: &str, path: &Path| {
        let mut row = activity_row(false, None, now, path);
        row.pane = Some(pane(raw, "zsh", &path.display().to_string()));
        row
    };
    let focused_pane = row("terminal_1", &focused)
        .pane
        .as_ref()
        .unwrap()
        .pane_id
        .clone();
    let dead_pane = pane("terminal_4", "zsh", &dead.display().to_string()).pane_id;
    let mut snapshot =
        SidebarSnapshot::build(WorkspaceId::from_project_root(dir.path()), Vec::new(), now);
    snapshot.viewed_panes = vec![focused_pane, dead_pane];
    snapshot.worktree_groups = vec![
        worktree_group(&focused, vec![row("terminal_1", &focused)]),
        worktree_group(&background, vec![row("terminal_2", &background)]),
        {
            let mut group = worktree_group(&external_kind, vec![row("terminal_3", &external_kind)]);
            group.kind = crate::store::snapshot::SidebarWorktreeKind::External;
            group
        },
        worktree_group(&dead, vec![row("terminal_4", &dead)]),
    ]
    .into();

    let focused_paths = focused_worktree_paths(&snapshot);
    let needed: std::collections::BTreeSet<_> =
        needed_worktree_paths(&snapshot, Default::default())
            .into_iter()
            .collect();

    assert_eq!(
        focused_paths,
        std::collections::BTreeSet::from([focused.display().to_string()])
    );
    assert!(
        focused_paths.is_subset(&needed),
        "focused paths stay inside live needed worktrees"
    );
}

#[test]
fn repo_root_pane_is_included_in_git_reads() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let root_cwd = dir.path().to_string_lossy().into_owned();
    let snapshot = SidebarSnapshot::build_with_agents(workspace, vec![], Timestamp::now())
        .with_root_class(crate::workspace::RootClass::Repo)
        .with_project_root(Some(dir.path().to_path_buf()))
        .with_live_panes(vec![pane("terminal_0", "zsh", &root_cwd)], None);
    assert_eq!(snapshot.worktree_groups.len(), 1);
    assert_eq!(snapshot.worktree_groups[0].git_checkout(), Some(dir.path()));
    assert_eq!(
        snapshot.worktree_groups[0].kind,
        SidebarWorktreeKind::Worktree
    );
    assert_eq!(
        needed_worktree_paths(&snapshot, Default::default()),
        vec![root_cwd]
    );
}

#[test]
fn root_pod_is_excluded_from_git_reads() {
    // The root pod of a non-repo room is a known non-repo: it never enters
    // the producer's git fan-out, while a git-backed row's resolved worktree
    // pod does.
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let child = dir.path().join("query-engine");
    std::fs::create_dir_all(&child).unwrap();
    let root_cwd = dir.path().to_string_lossy().into_owned();
    let child_cwd = child.to_string_lossy().into_owned();
    let child_pane = pane("terminal_1", "claude", &child_cwd);
    let mut agent = root_agent("claude", "child", None);
    agent.pane = Some(child_pane.clone());
    agent.worktree_path = Some(child_cwd.clone());
    agent.worktree_branch = Some("main".to_owned());

    let snapshot = SidebarSnapshot::build_with_agents(workspace, vec![agent], Timestamp::now())
        .with_root_class(crate::workspace::RootClass::Directory)
        .with_project_root(Some(dir.path().to_path_buf()))
        .with_live_panes(vec![pane("terminal_0", "zsh", &root_cwd), child_pane], None);

    let kinds: Vec<SidebarWorktreeKind> = snapshot
        .worktree_groups
        .iter()
        .map(|group| group.kind)
        .collect();
    assert_eq!(snapshot.worktree_groups[0].git_checkout(), None);
    assert_eq!(
        snapshot.worktree_groups[1].git_checkout(),
        Some(child.as_path())
    );
    assert_eq!(
        kinds,
        vec![SidebarWorktreeKind::Root, SidebarWorktreeKind::Worktree]
    );
    assert_eq!(
        needed_worktree_paths(&snapshot, Default::default()),
        vec![child_cwd]
    );
}

#[test]
fn git_line_returns_the_first_non_empty_line() {
    let fixture = GitFixture::init(&["init", "-b", "main"]);
    assert!(fixture.initialized);
    assert!(fixture.git(&["commit", "--allow-empty", "-m", "initial"]));
    assert_eq!(
        git_line(fixture.path(), &["rev-parse", "HEAD", "HEAD"]),
        git_line(fixture.path(), &["rev-parse", "HEAD"])
    );
}

struct GitFixture {
    dir: tempfile::TempDir,
    initialized: bool,
}

impl GitFixture {
    fn init(args: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let initialized = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        let fixture = Self { dir, initialized };
        if initialized {
            let _ = fixture.git(&["config", "user.email", "t@example.com"]);
            let _ = fixture.git(&["config", "user.name", "t"]);
        }
        fixture
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn path_str(&self) -> &str {
        self.path().to_str().unwrap()
    }

    fn git(&self, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(self.path())
            .args(args)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    fn write(&self, name: &str, body: &str) {
        std::fs::write(self.path().join(name), body).unwrap();
    }
}

fn runtime_for(path: &Path) -> (tempfile::TempDir, crate::RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        crate::RuntimePaths::under(crate::ids::WorkspaceId::from_project_root(path), dir.path())
            .unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn write_rimz_worktree_marker(repo: &GitFixture, base_ref: &str) {
    write_rimz_worktree_marker_with_pr(repo, "feature", base_ref, None);
}

fn write_rimz_worktree_marker_with_pr(
    repo: &GitFixture,
    name: &str,
    base_ref: &str,
    from_pr: Option<u64>,
) {
    write_marker_at(repo.path(), repo.path(), name, "feature", base_ref, from_pr);
}

fn write_marker_at(
    worktree: &Path,
    repo_root: &Path,
    name: &str,
    branch: &str,
    base_ref: &str,
    from_pr: Option<u64>,
) {
    let marker = crate::worktree::WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 1,
        name: name.to_owned(),
        branch: branch.to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr,
        base_ref: base_ref.to_owned(),
        repo_root: repo_root.to_path_buf(),
        worktree_path: worktree.to_path_buf(),
        created_at: jiff::Timestamp::now(),
        pr_head: None,
    };
    let git_dir = crate::worktree::git_admin_dir_from_checkout_metadata(worktree)
        .unwrap()
        .expect("git admin dir");
    crate::disk::atomic::write_temp_then_rename(&git_dir.join("rimz-worktree.json"), &marker)
        .unwrap();
}

#[test]
fn is_trunk_branch_rejects_main_when_resolved_trunk_is_develop() {
    let cases = [
        ("main", None, false),
        ("main", Some("develop"), false),
        ("main", Some("origin/develop"), false),
        ("main", Some("main"), true),
        ("main", Some("origin/main"), true),
        ("develop", Some("develop"), true),
        ("develop", Some("origin/develop"), true),
        ("feature", Some("origin/main"), false),
        ("origin/main", Some("origin/main"), false),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|&(branch, trunk, _)| (branch, trunk, is_trunk_branch(branch, trunk)))
        .collect();
    let expected: Vec<_> = cases.to_vec();
    assert_eq!(actual, expected);
}

#[test]
fn from_pr_marker_stamps_the_diff_cache_entry() {
    let repo = GitFixture::init(&["init", "-q"]);
    write_rimz_worktree_marker_with_pr(&repo, "feature", "HEAD", Some(69));

    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());

    assert_eq!(entry.from_pr, Some(69));
}

fn channel_group(label: &str, path: &Path) -> SidebarWorktreeGroup {
    SidebarWorktreeGroup {
        stalled_since: None,
        pr_stack: Default::default(),
        key: format!("channel:{label}"),
        label: label.to_owned(),
        label_qualifier: None,
        branch: None,
        kind: SidebarWorktreeKind::Channel,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        status_counts: Vec::new(),
        rows: vec![activity_row(false, None, Timestamp::now(), path)].into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: None,
        place: None,
        root_lane: false,
        inactive: None,
        clean: None,
        landed: None,
        trunk_sync: None,
        pr_state: None,
        pr_queue: None,
        pr_conflicting: false,
        ci: None,
        pr_number: None,
        pr_url: None,
    }
}

#[test]
fn place_based_git_admission_accepts_worktrees_and_marked_channels() {
    let repo = GitFixture::init(&["init", "-q"]);
    let mut worktree = crate::sidebar::test_support::worktree_group(repo.path(), Vec::new());
    worktree.place = Some(crate::store::snapshot::SidebarPlace {
        path: repo.path().to_path_buf(),
        foreign: false,
    });
    assert_eq!(worktree.git_checkout(), Some(repo.path()));

    let mut root = worktree.clone();
    root.kind = SidebarWorktreeKind::Root;
    assert_eq!(root.git_checkout(), None);

    let mut external = worktree.clone();
    external.kind = SidebarWorktreeKind::External;
    assert_eq!(external.git_checkout(), None);

    let unmarked = channel_group("feature", repo.path());
    assert_eq!(unmarked.git_checkout(), None);
    assert!(!unmarked.worktree_backed());

    let mut marked = channel_group("feature", repo.path());
    marked.place = worktree.place.clone();
    assert_eq!(marked.git_checkout(), Some(repo.path()));
    assert!(marked.worktree_backed());
    assert_eq!(
        channel_group("design", repo.path()).git_checkout(),
        None,
        "named channels inside a RimZ worktree do not borrow the worktree story"
    );
}

#[test]
fn parse_numstat_sums_text_diff_and_ignores_binary_rows() {
    let stats = parse_numstat("12\t4\tsrc/lib.rs\n-\t-\tassets/logo.png\n3\t0\tREADME.md\n");

    assert_eq!(
        stats,
        DiffStats {
            added: 15,
            removed: 4,
        }
    );
}

#[test]
fn parse_status_entries_reads_clean_dirty_and_untracked() {
    let clean = parse_status_entries("", |_| unreachable!("no entries to count"), |_, _| {});
    assert!(clean.clean);
    assert_eq!(clean.untracked_added, 0);

    // One modified + two untracked entries; only the `??` paths feed the
    // line counter, and any entry at all reads dirty.
    let status = parse_status_entries(
        " M src/lib.rs\0?? notes.txt\0?? docs/new.md\0",
        |path| match path {
            "notes.txt" => 3,
            "docs/new.md" => 4,
            other => panic!("unexpected untracked path {other}"),
        },
        |_, _| {},
    );
    assert!(!status.clean);
    assert_eq!(status.untracked_added, 7);

    // A rename entry — staged (`R `) or detected in the worktree column
    // (` R`) — carries its source path as a second NUL token; it must not
    // read as an entry (or an untracked path) of its own.
    let renamed = parse_status_entries(
        "R  new.rs\0old.rs\0 R moved.rs\0was.rs\0?? x.txt\0",
        |path| {
            assert_eq!(path, "x.txt");
            1
        },
        |_, _| {},
    );

    assert!(!renamed.clean);
    assert_eq!(renamed.untracked_added, 1);
}

#[test]
fn count_added_lines_counts_text_and_skips_binary() {
    assert_eq!(count_added_lines(b""), 0);
    assert_eq!(count_added_lines(b"a\nb\n"), 2);
    // A trailing partial line still counts, the way numstat counts one.
    assert_eq!(count_added_lines(b"a\nb"), 2);
    // A NUL reads as binary — mirroring numstat's `-` cells, count nothing.
    assert_eq!(count_added_lines(b"a\x00b\n"), 0);
}

#[test]
fn untracked_added_lines_spends_a_shared_read_budget() {
    let dir = tempfile::tempdir().unwrap();
    let small = dir.path().join("small.txt");
    let big = dir.path().join("big.txt");
    std::fs::write(&small, "a\nb\n").unwrap();
    std::fs::write(&big, "c\nd\ne\n").unwrap();

    // The first file fits and spends its bytes; the second overflows what's
    // left, counts nothing (its status entry still dirties the tree), and
    // leaves the remainder intact.
    let mut budget = 6;
    let prior = UntrackedLineMemo::new();
    let mut next = UntrackedLineMemo::new();
    assert_eq!(
        memoized_untracked_added_lines(dir.path(), "small.txt", &prior, &mut next, &mut budget),
        2
    );
    assert_eq!(budget, 2);
    assert_eq!(
        memoized_untracked_added_lines(dir.path(), "big.txt", &prior, &mut next, &mut budget),
        0
    );
    assert_eq!(budget, 2);
}

#[test]
fn untracked_line_memo_skips_stable_content_reads_and_spends_logical_budget() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("new.txt"), b"one\ntwo\n").unwrap();
    let mut first = UntrackedLineMemo::new();
    let mut budget = 8;
    let mut reads = 0;
    let added = memoized_untracked_added_lines_with(
        dir.path(),
        "new.txt",
        &Default::default(),
        &mut first,
        &mut budget,
        &mut |path| {
            reads += 1;
            std::fs::read(path)
        },
    );
    assert_eq!(added, 2);
    assert_eq!(reads, 1);
    assert_eq!(budget, 0);

    let mut second = UntrackedLineMemo::new();
    let mut budget = 8;
    let added = memoized_untracked_added_lines_with(
        dir.path(),
        "new.txt",
        &first,
        &mut second,
        &mut budget,
        &mut |_| {
            reads += 1;
            Err(std::io::Error::other("memo hit must not read"))
        },
    );
    assert_eq!(added, 2);
    assert_eq!(reads, 1);
    assert_eq!(budget, 0, "hits consume the same logical bytes as misses");
    assert_eq!(second, first);
}

#[test]
fn untracked_line_memo_invalidates_on_length_and_caches_binary_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.bin");
    std::fs::write(&path, b"a\0b").unwrap();
    let mut first = UntrackedLineMemo::new();
    let mut budget = 16;
    let mut reads = 0;
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "new.bin",
            &Default::default(),
            &mut first,
            &mut budget,
            &mut |path| {
                reads += 1;
                std::fs::read(path)
            },
        ),
        0
    );
    let mut hit = UntrackedLineMemo::new();
    let mut budget = 16;
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "new.bin",
            &first,
            &mut hit,
            &mut budget,
            &mut |_| panic!("binary zero is a cacheable hit"),
        ),
        0
    );

    std::fs::write(&path, b"one\ntwo\n").unwrap();
    let mut changed = UntrackedLineMemo::new();
    let mut budget = 16;
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "new.bin",
            &hit,
            &mut changed,
            &mut budget,
            &mut |path| {
                reads += 1;
                std::fs::read(path)
            },
        ),
        2
    );
    assert_eq!(reads, 2);
}

#[test]
fn untracked_line_memo_invalidates_same_length_mtime_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.txt");
    std::fs::write(&path, b"a\nb\n").unwrap();
    let mut first = UntrackedLineMemo::new();
    let mut budget = 16;
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "new.txt",
            &Default::default(),
            &mut first,
            &mut budget,
            &mut |path| std::fs::read(path),
        ),
        2
    );

    std::fs::write(&path, b"abc\n").unwrap();
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(2))
        .unwrap();
    let mut changed = UntrackedLineMemo::new();
    let mut budget = 16;
    let mut reads = 0;
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "new.txt",
            &first,
            &mut changed,
            &mut budget,
            &mut |path| {
                reads += 1;
                std::fs::read(path)
            },
        ),
        1
    );
    assert_eq!(reads, 1);
    assert_ne!(changed, first);
}

#[test]
fn untracked_line_memo_hits_preserve_the_ordered_budget_prefix() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("first.txt"), b"a\nb\n").unwrap();
    std::fs::write(dir.path().join("second.txt"), b"c\nd\n").unwrap();
    let mut prior = UntrackedLineMemo::new();
    let mut budget = 8;
    for path in ["first.txt", "second.txt"] {
        assert_eq!(
            memoized_untracked_added_lines_with(
                dir.path(),
                path,
                &Default::default(),
                &mut prior,
                &mut budget,
                &mut |path| std::fs::read(path),
            ),
            2
        );
    }

    let mut next = UntrackedLineMemo::new();
    let mut budget = 4;
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "first.txt",
            &prior,
            &mut next,
            &mut budget,
            &mut |_| panic!("memo hit must not read"),
        ),
        2
    );
    assert_eq!(
        memoized_untracked_added_lines_with(
            dir.path(),
            "second.txt",
            &prior,
            &mut next,
            &mut budget,
            &mut |_| panic!("over-budget memo entry must not read"),
        ),
        0
    );
    assert_eq!(
        next.keys().map(String::as_str).collect::<Vec<_>>(),
        ["first.txt"]
    );
}

#[test]
fn git_refresh_state_prunes_worktrees_and_retains_failed_status_memos() {
    let entry = UntrackedLineMemoEntry {
        modified: SystemTime::now(),
        len: 4,
        added: 1,
    };
    let mut state = GitRefreshState {
        untracked: HashMap::from([
            (
                "/keep".to_owned(),
                BTreeMap::from([("a".to_owned(), entry)]),
            ),
            (
                "/drop".to_owned(),
                BTreeMap::from([("b".to_owned(), entry)]),
            ),
        ]),
        ..Default::default()
    };
    let needed = ["/keep".to_owned()];
    state.retain_needed(&needed, BACKLOG_NOW_MS);
    assert_eq!(state.untracked.len(), 1);

    state.replace_if_successful("/keep".to_owned(), None);
    assert_eq!(state.untracked["/keep"]["a"], entry);

    state.replace_if_successful("/keep".to_owned(), Some(UntrackedLineMemo::new()));
    assert!(
        state.untracked["/keep"].is_empty(),
        "a successful empty status prunes paths that disappeared or became tracked"
    );
}

#[test]
fn head_facts_reads_live_branch_and_detached_head() {
    let repo = GitFixture::init(&["init", "-q"]);
    if !repo.initialized {
        // No git on PATH (or init failed); the helper degrades to None,
        // which is the documented fallback. Nothing to assert.
        assert_eq!(head_facts(repo.path()).branch, None);
        return;
    }
    let _ = repo.git(&["checkout", "-q", "-b", "feature-migration"]);
    repo.write("f", "x");
    let _ = repo.git(&["add", "f"]);
    let _ = repo.git(&["commit", "-q", "-m", "init"]);

    assert_eq!(
        head_facts(repo.path()).branch.as_deref(),
        Some("feature-migration"),
        "the live branch is read from the worktree, overriding any pinned label"
    );
    let _ = repo.git(&["checkout", "-q", "HEAD^0"]);
    assert_eq!(
        head_facts(repo.path()).branch,
        None,
        "a detached HEAD has no branch label"
    );
    // A non-repository path has no branch to track.
    let plain = tempfile::tempdir().unwrap();
    assert_eq!(head_facts(plain.path()).branch, None);
}

#[test]
fn head_facts_and_refresh_entry_read_branch_being_rebased() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        assert_eq!(head_facts(repo.path()).branch, None);
        return;
    }
    let _ = repo.git(&["config", "commit.gpgsign", "false"]);
    repo.write("conflict.txt", "base\n");
    assert!(repo.git(&["add", "conflict.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "base"]));

    assert!(repo.git(&["checkout", "-q", "-b", "feat/rebase-me"]));
    repo.write("conflict.txt", "feature\n");
    assert!(repo.git(&["commit", "-aqm", "feature"]));

    assert!(repo.git(&["checkout", "-q", "main"]));
    repo.write("conflict.txt", "main\n");
    assert!(repo.git(&["commit", "-aqm", "main"]));

    // Default merge-backend rebase paused on conflict leaves HEAD detached with
    // `rebase-merge/head-name`.
    assert!(repo.git(&["checkout", "-q", "feat/rebase-me"]));
    assert!(!repo.git(&["rebase", "main"]));
    let merge_facts = head_facts(repo.path());
    assert_eq!(merge_facts.branch.as_deref(), Some("feat/rebase-me"));
    assert_eq!(merge_facts.merge_in_progress, Some(true));
    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(entry.branch.as_deref(), Some("feat/rebase-me"));
    assert_eq!(entry.merge_in_progress, Some(true));
    assert!(repo.git(&["rebase", "--abort"]));

    // `--apply` rebase paused on conflict writes `rebase-apply/head-name`.
    assert!(!repo.git(&["rebase", "--apply", "main"]));
    let apply_facts = head_facts(repo.path());
    assert_eq!(apply_facts.branch.as_deref(), Some("feat/rebase-me"));
    assert_eq!(apply_facts.merge_in_progress, Some(true));
    assert!(repo.git(&["rebase", "--abort"]));

    // Rebase started from detached HEAD keeps no branch.
    assert!(repo.git(&["checkout", "-q", "--detach", "feat/rebase-me"]));
    assert!(!repo.git(&["rebase", "main"]));
    let detached_facts = head_facts(repo.path());
    assert_eq!(detached_facts.branch, None);
    assert_eq!(detached_facts.merge_in_progress, Some(true));
    assert!(repo.git(&["rebase", "--abort"]));

    // Linked worktree paused mid-rebase reads its own per-worktree gitdir.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt = wt_parent.path().join("wt");
    assert!(repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "wt/rebase",
        wt.to_str().unwrap(),
        "feat/rebase-me",
    ]));
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["rebase", "main"])
            .status()
            .unwrap()
            .success()
    );
    let wt_facts = head_facts(&wt);
    assert_eq!(wt_facts.branch.as_deref(), Some("wt/rebase"));
    assert_eq!(wt_facts.merge_in_progress, Some(true));
}

#[test]
fn worktree_diff_stats_total_committed_staged_and_unstaged_over_trunk() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    // `-b main` needs Git >= 2.28; an older git fails init and the helper
    // degrades to None, which is the documented fallback.
    if !repo.initialized {
        assert_eq!(
            refresh_entry(repo.path_str(), None, DueFacts::all()).stats(),
            None
        );
        return;
    }

    // Fork point on `main`: a three-line tracked file.
    repo.write("base.txt", "a\nb\nc\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    let _ = repo.git(&["branch", "feature-migration"]);

    // `main` advances *after* the fork — a merge-base diff must ignore this,
    // so it never shows up as the worktree's own churn.
    repo.write("base.txt", "a\nB\nc\n");
    let _ = repo.git(&["commit", "-aqm", "trunk moves on"]);

    let _ = repo.git(&["checkout", "-q", "feature-migration"]);
    // Committed on the branch: a new two-line file.
    repo.write("feat.txt", "x\ny\n");
    let _ = repo.git(&["add", "feat.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "feature work"]);
    // Staged but uncommitted: a new one-line file.
    repo.write("staged.txt", "s\n");
    let _ = repo.git(&["add", "staged.txt"]);
    // Unstaged: one more line appended to a tracked file.
    repo.write("base.txt", "a\nb\nc\nd\n");

    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(
        entry.stats(),
        Some(DiffStats {
            // +2 committed, +1 staged, +1 unstaged — all measured from the
            // fork point, none from main's post-fork commit.
            added: 4,
            removed: 0,
        }),
        "the header counts committed + staged + unstaged over the trunk merge-base"
    );
    // One commit on the branch since the fork point — staged/unstaged change
    // does not bump the commit count.
    assert_eq!(
        entry.commits,
        Some(1),
        "the commit count is the branch's commits ahead of the trunk merge-base"
    );
    // Main's one post-fork commit is the branch's behind count, and the
    // resolved trunk names the header's `≡` marker.
    assert_eq!(
        entry.behind,
        Some(1),
        "the behind count is the trunk's commits past the merge-base"
    );
    assert_eq!(entry.trunk.as_deref(), Some("main"));
    // Staged + unstaged change reads dirty — the landed markers stay off.
    assert_eq!(entry.clean, Some(false));

    // A non-repository path has nothing to diff, count, or status-read.
    let plain = tempfile::tempdir().unwrap();
    let plain_entry = refresh_entry(plain.path().to_str().unwrap(), None, DueFacts::all());
    assert_eq!(plain_entry.stats(), None);
    assert_eq!(plain_entry.commits, None);
    assert_eq!(plain_entry.behind, None);
    assert_eq!(plain_entry.trunk, None);
    assert_eq!(plain_entry.clean, None);
}

#[test]
fn orphan_branch_without_merge_base_omits_commit_counts() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return;
    }
    repo.write("main.txt", "main\n");
    let _ = repo.git(&["add", "main.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "main"]);
    let _ = repo.git(&["checkout", "-q", "--orphan", "orphan"]);
    let _ = std::fs::remove_file(repo.path().join("main.txt"));
    repo.write("orphan.txt", "orphan\n");
    let _ = repo.git(&["add", "orphan.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "orphan"]);

    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());

    assert_eq!(entry.stats(), None);
    assert_eq!(entry.commits, None);
    assert_eq!(entry.behind, None);
}

#[test]
fn focused_diff_stats_refreshes_local_facts_before_commit_facts() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    repo.write("base.txt", "base\nedit\n");

    let (_runtime_dir, runtime) = runtime_for(repo.path());
    let cache_path = runtime.diff_stats_path();
    let path = repo.path_str().to_owned();
    let mut cache = DiffStatsCache::default();
    cache.entries.insert(
        path.clone(),
        DiffStatsCacheEntry {
            refreshed_at_ms: 1_000,
            commit_refreshed_at_ms: Some(1_000),
            added: Some(0),
            removed: Some(0),
            commits: Some(9),
            behind: Some(8),
            trunk: Some("main".to_owned()),
            branch: Some("main".to_owned()),
            clean: Some(true),
            landed: Some(false),
            did_work: Some(false),
            merge_in_progress: Some(false),
            ..DiffStatsCacheEntry::default()
        },
    );
    atomic::write_temp_then_rename_cache(&cache_path, &cache).unwrap();

    let refreshed = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::from([path.clone()]),
        &BTreeMap::new(),
        &BTreeSet::new(),
        1_000 + DIFF_STATS_FOCUSED_LOCAL_TTL.as_millis() as u64 + 1,
        RefreshPass::OneShot,
        0,
        &mut GitRefreshState::default(),
    );
    let entry = refreshed.entries.get(&path).unwrap();

    assert_eq!(
        entry.stats(),
        Some(DiffStats {
            added: 1,
            removed: 0
        })
    );
    assert_eq!(entry.clean, Some(false));
    assert_eq!(
        entry.commits,
        Some(9),
        "commit facts stay cached on the 3s pass"
    );
    assert_eq!(entry.behind, Some(8));
    assert_eq!(entry.landed, Some(false));
    assert_eq!(entry.commit_refreshed_at_ms, Some(1_000));
}

#[test]
fn non_focused_diff_stats_refreshes_local_and_commit_facts_together() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    repo.write("base.txt", "base\nedit\n");

    let (_runtime_dir, runtime) = runtime_for(repo.path());
    let cache_path = runtime.diff_stats_path();
    let path = repo.path_str().to_owned();
    let now_ms = 1_000 + DIFF_STATS_TTL.as_millis() as u64 + 1;
    let mut cache = DiffStatsCache::default();
    cache.entries.insert(
        path.clone(),
        DiffStatsCacheEntry {
            refreshed_at_ms: 1_000,
            commit_refreshed_at_ms: Some(now_ms),
            added: Some(0),
            removed: Some(0),
            commits: Some(9),
            behind: Some(8),
            trunk: Some("main".to_owned()),
            branch: Some("main".to_owned()),
            clean: Some(true),
            landed: Some(false),
            did_work: Some(false),
            merge_in_progress: Some(false),
            ..DiffStatsCacheEntry::default()
        },
    );
    atomic::write_temp_then_rename_cache(&cache_path, &cache).unwrap();

    let refreshed = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &hot_paths([path.clone()]),
        &BTreeSet::new(),
        now_ms,
        RefreshPass::OneShot,
        0,
        &mut GitRefreshState::default(),
    );
    let entry = refreshed.entries.get(&path).unwrap();

    assert_eq!(
        entry.stats(),
        Some(DiffStats {
            added: 1,
            removed: 0
        })
    );
    assert_eq!(
        entry.commits,
        Some(0),
        "equal non-focused TTLs force commit refresh with local refresh"
    );
    assert_eq!(entry.behind, Some(0));
    assert_eq!(entry.landed, Some(true));
    assert_eq!(entry.refreshed_at_ms, now_ms);
    assert_eq!(entry.commit_refreshed_at_ms, Some(now_ms));
}

#[test]
fn warm_unchanged_refs_skip_trunk_base_and_head_forks() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    let cold = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert!(cold.head_sha.is_some());
    assert!(cold.trunk_sha.is_some());
    assert!(cold.merge_base.is_some());

    let before = crate::proc::testkit::spawn_count();
    let warm = refresh_entry(
        repo.path_str(),
        Some(&cold),
        DueFacts {
            local: true,
            commit: false,
        },
    );

    assert_eq!(
        crate::proc::testkit::spawn_count() - before,
        1,
        "warm unchanged refs on a clean tree pay only status"
    );
    assert_eq!(warm.branch.as_deref(), Some("main"));
    assert_eq!(warm.merge_base, cold.merge_base);
}

#[test]
fn warm_unchanged_head_skips_commit_forks() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    let base_ref = git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    write_rimz_worktree_marker(&repo, &base_ref);

    assert!(repo.git(&["checkout", "-q", "-b", "feature"]));
    repo.write("feature.txt", "feature\n");
    let _ = repo.git(&["add", "feature.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "feature"]);

    let cold = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(cold.clean, Some(true));
    assert_eq!(cold.commits, Some(1));
    assert_eq!(cold.behind, Some(0));
    assert_eq!(cold.landed, Some(false));
    assert_eq!(cold.did_work, Some(true));
    assert!(cold.head_sha.is_some());
    assert!(cold.trunk_sha.is_some());
    assert!(cold.merge_base.is_some());

    let before = crate::proc::testkit::spawn_count();
    let warm = refresh_entry(repo.path_str(), Some(&cold), DueFacts::all());
    assert_eq!(
        crate::proc::testkit::spawn_count() - before,
        1,
        "unchanged clean HEAD pays only status; diff and commit facts carry forward"
    );
    assert_eq!(warm.commits, cold.commits);
    assert_eq!(warm.behind, cold.behind);
    assert_eq!(warm.landed, cold.landed);
    assert_eq!(warm.did_work, cold.did_work);

    repo.write("dirty.txt", "dirty\n");
    let before = crate::proc::testkit::spawn_count();
    let dirty = refresh_entry(repo.path_str(), Some(&warm), DueFacts::all());
    assert!(
        crate::proc::testkit::spawn_count() - before > 1,
        "changed clean verdict re-probes commit facts even with stable HEAD"
    );
    assert_eq!(dirty.commits, Some(1));
    assert_eq!(dirty.landed, None);

    let before = crate::proc::testkit::spawn_count();
    let dirty_warm = refresh_entry(repo.path_str(), Some(&dirty), DueFacts::all());
    assert_eq!(
        crate::proc::testkit::spawn_count() - before,
        1,
        "unchanged dirty HEAD still carries forward commit facts"
    );
    assert_eq!(dirty_warm.commits, dirty.commits);
    assert_eq!(dirty_warm.landed, dirty.landed);

    repo.write("second.txt", "second\n");
    let _ = repo.git(&["add", "dirty.txt", "second.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "second"]);
    let before = crate::proc::testkit::spawn_count();
    let moved = refresh_entry(repo.path_str(), Some(&dirty_warm), DueFacts::all());
    assert!(
        crate::proc::testkit::spawn_count() - before > 2,
        "moved HEAD re-probes commit facts"
    );
    assert_eq!(moved.commits, Some(2));
}

fn feature_branch_fixture() -> GitFixture {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return repo;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    assert!(repo.git(&["checkout", "-q", "-b", "feature"]));
    repo.write("feature.txt", "one\n");
    let _ = repo.git(&["add", "feature.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "feature"]);
    repo
}

const LOCAL_ONLY: DueFacts = DueFacts {
    local: true,
    commit: false,
};

fn spawns_during<T>(run: impl FnOnce() -> T) -> (T, u64) {
    let before = crate::proc::testkit::spawn_count();
    let value = run();
    (value, crate::proc::testkit::spawn_count() - before)
}

fn set_mtime(path: &Path, at: SystemTime) {
    std::fs::File::open(path).unwrap().set_modified(at).unwrap();
}

#[test]
fn dirty_counts_reuse_persisted_records_and_recompute_only_untracked_lines() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let file = repo.path().join("feature.txt");
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    repo.write("feature.txt", "one\nedit\n");
    set_mtime(&file, modified);
    let first = refresh_entry(repo.path_str(), None, DueFacts::all());
    let persisted: DiffStatsCacheEntry =
        serde_json::from_slice(&serde_json::to_vec(&first).unwrap()).unwrap();
    let (stable, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&persisted), LOCAL_ONLY));
    assert_eq!(
        spawns, 1,
        "unchanged dirty records skip numstat across serialization"
    );
    assert_eq!(stable.stats(), first.stats());

    repo.write("scratch.txt", "scratch\nmore\n");
    let (untracked, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&stable), LOCAL_ONLY));
    assert_eq!(
        spawns, 1,
        "untracked records do not invalidate tracked counts"
    );
    assert_eq!(untracked.added, Some(4));
    assert_eq!(untracked.untracked_added, Some(2));
    assert_eq!(untracked.stats_dirty_key, stable.stats_dirty_key);

    repo.write("scratch.txt", "single\n");
    let (untracked, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&untracked), LOCAL_ONLY));
    assert_eq!(spawns, 1);
    assert_eq!(untracked.added, Some(3));
    assert_eq!(untracked.untracked_added, Some(1));

    repo.write("feature.txt", "one\nedit\nmore\n");
    set_mtime(&file, modified);
    let (resized, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&untracked), LOCAL_ONLY));
    assert_eq!(spawns, 2, "size changes invalidate even at the same mtime");
    assert_eq!(resized.added, Some(4));

    assert_eq!("one\nedit\nmore\n".len(), "one\nlong-more\n".len());
    repo.write("feature.txt", "one\nlong-more\n");
    set_mtime(&file, modified + Duration::from_secs(10));
    let (rewritten, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&resized), LOCAL_ONLY));
    assert_eq!(spawns, 2, "mtime changes invalidate a same-size rewrite");
    assert_eq!(rewritten.added, Some(3));

    repo.write("base.txt", "base\nextra\n");
    let (entered, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&rewritten), LOCAL_ONLY));
    assert_eq!(spawns, 2, "entering the dirty set invalidates");
    assert_eq!(entered.added, Some(4));
    repo.write("base.txt", "base\n");
    let (left, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&entered), LOCAL_ONLY));
    assert_eq!(spawns, 2, "leaving the dirty set invalidates");
    assert_eq!(left.added, Some(3));
}

#[test]
fn submodule_counts_reuse_inner_dirt_but_invalidate_on_head_moves() {
    let source = feature_branch_fixture();
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    assert!(source.initialized && repo.initialized);
    assert!(repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        source.path_str(),
        "sub",
    ]));
    assert!(repo.git(&["commit", "-qam", "submodule"]));
    let sub = repo.path().join("sub");
    let modified = std::fs::symlink_metadata(&sub).unwrap().modified().unwrap();
    repo.write("sub/feature.txt", "one\nedit\n");
    set_mtime(&sub, modified);
    let dirty = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(dirty.stats(), Some(DiffStats::default()));
    let (stable, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&dirty), LOCAL_ONLY));
    assert_eq!(spawns, 1, "stable submodule dirt skips numstat");
    assert_eq!(stable.stats(), dirty.stats());

    repo.write("sub/feature.txt", "one\nedit\nmore\n");
    set_mtime(&sub, modified);
    let (inner_edit, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&stable), LOCAL_ONLY));
    assert_eq!(
        spawns, 1,
        "inner file contents do not change the gitlink count"
    );
    assert_eq!(inner_edit.stats(), Some(DiffStats::default()));

    assert!(repo.git(&[
        "-C",
        "sub",
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-qam",
        "moved",
    ]));
    set_mtime(&sub, modified);
    let (moved, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&inner_edit), LOCAL_ONLY));
    assert_eq!(
        spawns, 2,
        "submodule HEAD invalidates with unchanged directory metadata"
    );
    assert_eq!(
        moved.stats(),
        Some(DiffStats {
            added: 1,
            removed: 1
        })
    );
    assert_ne!(moved.stats_dirty_key, inner_edit.stats_dirty_key);

    assert!(repo.git(&[
        "-C",
        "sub",
        "symbolic-ref",
        "refs/heads/alias",
        "refs/heads/feature"
    ]));
    assert!(repo.git(&["-C", "sub", "symbolic-ref", "HEAD", "refs/heads/alias"]));
    set_mtime(&sub, modified);
    let opaque = refresh_entry(repo.path_str(), Some(&moved), LOCAL_ONLY);
    assert_eq!(opaque.stats(), moved.stats());
    let original = git_line(source.path(), &["rev-parse", "HEAD"]).unwrap();
    assert!(repo.git(&["-C", "sub", "reset", "--hard", "-q", &original]));
    repo.write("sub/feature.txt", "one\nedit\n");
    set_mtime(&sub, modified);
    let (returned, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&opaque), LOCAL_ONLY));
    assert_eq!(
        returned.stats(),
        Some(DiffStats::default()),
        "an unresolved submodule HEAD must not authorize reuse"
    );
    assert_eq!(spawns, 2);
    assert!(returned.stats_dirty_key.is_none());
}

#[test]
fn moved_merge_base_remeasures_line_counts() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let prior = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(prior.added, Some(1));
    assert!(repo.git(&["branch", "-f", "main", "HEAD"]));
    let (moved, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&prior), LOCAL_ONLY));
    assert_eq!(
        spawns, 3,
        "merge-base, status and numstat run after trunk moves"
    );
    assert_ne!(moved.stats_merge_base, prior.stats_merge_base);
    assert_eq!(moved.stats(), Some(DiffStats::default()));
}

#[test]
fn dirty_key_covers_codes_order_raw_paths_metadata_and_rename_sources() {
    use sha2::Digest;

    let key = |output: &[u8], metadata| {
        parse_status_entries(output, |_| 0, |_, digest| digest.update([metadata]))
            .dirty_key
            .unwrap()
    };
    assert_eq!(
        key(b"", 0),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(key(b"", 0), key(b"?? untracked\0", 99));
    let original = key(b" M file\0 D gone\0", 1);
    for changed in [
        key(b"M  file\0 D gone\0", 1),
        key(b" M other\0 D gone\0", 1),
        key(b" D gone\0 M file\0", 1),
        key(b" M file\0 D gone\0", 2),
    ] {
        assert_ne!(original, changed);
    }
    assert_ne!(key(b" M raw-\xff\0", 0), key(b" M raw-\xfe\0", 0));
    assert_ne!(
        key(b" R target\0source\0", 0),
        key(b" R target\0other\0", 0)
    );
    let mut paths = Vec::new();
    parse_status_entries(
        b"R  target\0source\0 C copy\0original\0?? ignored\0",
        |_| 0,
        |path, _| {
            paths.push(path.to_vec());
        },
    );
    assert_eq!(
        paths,
        [
            b"target".to_vec(),
            b"source".to_vec(),
            b"copy".to_vec(),
            b"original".to_vec()
        ]
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_dirty_paths_reuse_then_invalidate_line_counts() {
    use std::os::unix::ffi::OsStrExt;

    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let path = repo
        .path()
        .join(std::ffi::OsStr::from_bytes(b"raw-\xff.txt"));
    std::fs::write(&path, "first\n").unwrap();
    assert!(repo.git(&["add", "-N", "."]));
    let first = refresh_entry(repo.path_str(), None, DueFacts::all());
    let (stable, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&first), LOCAL_ONLY));
    assert_eq!(spawns, 1);
    assert_eq!(stable.added, Some(2));

    std::fs::write(&path, "first\nsecond\nthird\n").unwrap();
    let (changed, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&stable), LOCAL_ONLY));
    assert_eq!(spawns, 2);
    assert_eq!(changed.added, Some(4));
    assert_ne!(changed.stats_dirty_key, stable.stats_dirty_key);
}

#[test]
fn dirty_then_clean_pays_one_diff_and_the_next_clean_pass_none() {
    let repo = feature_branch_fixture();
    if !repo.initialized {
        return;
    }
    let cold = refresh_entry(repo.path_str(), None, DueFacts::all());
    let committed = DiffStats {
        added: 1,
        removed: 0,
    };
    assert_eq!(cold.stats(), Some(committed));

    repo.write("feature.txt", "one\nscratch\n");
    let (dirty, spawns) = spawns_during(|| refresh_entry(repo.path_str(), Some(&cold), LOCAL_ONLY));
    assert_eq!(spawns, 2, "a changed tracked record diffs");
    assert_eq!(dirty.clean, Some(false));
    assert_eq!(dirty.added, Some(2), "tracked edits fold into the churn");

    repo.write("feature.txt", "one\n");
    let (clean, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&dirty), LOCAL_ONLY));
    assert_eq!(spawns, 2, "the first clean pass after a dirty one diffs");
    assert_eq!(clean.stats(), Some(committed));

    let (settled, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&clean), LOCAL_ONLY));
    assert_eq!(spawns, 1, "the next clean pass pays only status");
    assert_eq!(settled.stats(), Some(committed));
}

#[test]
fn reused_stats_match_a_fresh_diff_when_index_bits_hide_an_edit() {
    let repo = feature_branch_fixture();
    if !repo.initialized {
        return;
    }
    let cold = refresh_entry(repo.path_str(), None, DueFacts::all());
    let base = cold.merge_base.clone().expect("merge-base resolved");
    for bit in ["skip-worktree", "assume-unchanged"] {
        assert!(repo.git(&["update-index", &format!("--{bit}"), "feature.txt"]));
        repo.write("feature.txt", "one\ntwo\n");

        let (reused, spawns) =
            spawns_during(|| refresh_entry(repo.path_str(), Some(&cold), LOCAL_ONLY));
        assert_eq!(
            spawns, 1,
            "{bit}: status reads clean, so the diff is skipped"
        );
        assert_eq!(
            reused.stats(),
            worktree_diff_stats(repo.path(), &base),
            "{bit}: the reused numbers are what a fresh diff prints"
        );

        assert!(repo.git(&["update-index", &format!("--no-{bit}"), "feature.txt"]));
        repo.write("feature.txt", "one\n");
    }
}

#[test]
fn commit_only_refresh_does_not_launder_stale_numbers_into_a_reuse() {
    let repo = feature_branch_fixture();
    if !repo.initialized {
        return;
    }
    let cold = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(cold.added, Some(1));

    repo.write("more.txt", "a\nb\n");
    let _ = repo.git(&["add", "more.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "more"]);
    let commit_only = refresh_entry(
        repo.path_str(),
        Some(&cold),
        DueFacts {
            local: false,
            commit: true,
        },
    );
    assert_ne!(commit_only.head_sha, cold.head_sha, "HEAD moved");
    assert_eq!(
        commit_only.added,
        Some(1),
        "local numbers were not remeasured"
    );

    let (local, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&commit_only), LOCAL_ONLY));
    assert_eq!(
        spawns, 2,
        "numbers measured at an older HEAD are not reused"
    );
    assert_eq!(local.added, Some(3));
    assert_eq!(
        local.stats(),
        refresh_entry(repo.path_str(), None, DueFacts::all()).stats()
    );
}

#[test]
fn entry_without_stats_provenance_diffs_once_then_skips() {
    let repo = feature_branch_fixture();
    if !repo.initialized {
        return;
    }
    let prior = refresh_entry(repo.path_str(), None, DueFacts::all());
    let empty = serde_json::to_value(DiffStatsCacheEntry::default()).unwrap();
    assert!(empty.get("stats_dirty_key").is_none());
    assert!(empty.get("untracked_added").is_none());
    for field in [
        "stats_head_sha",
        "stats_merge_base",
        "stats_dirty_key",
        "untracked_added",
    ] {
        let mut wire = serde_json::to_value(&prior).unwrap();
        wire.as_object_mut().unwrap().remove(field);
        let legacy: DiffStatsCacheEntry = serde_json::from_value(wire).unwrap();
        let (first, spawns) =
            spawns_during(|| refresh_entry(repo.path_str(), Some(&legacy), LOCAL_ONLY));
        assert_eq!(spawns, 2, "missing {field} pays one diff");
        assert!(first.stats_head_sha.is_some() && first.stats_merge_base.is_some());
        assert!(first.stats_dirty_key.is_some() && first.untracked_added.is_some());

        let (second, spawns) =
            spawns_during(|| refresh_entry(repo.path_str(), Some(&first), LOCAL_ONLY));
        assert_eq!(spawns, 1);
        assert_eq!(second.stats(), first.stats());
    }
}

#[test]
fn diff_reuse_requires_status_and_the_measured_inputs() {
    let prior = DiffStatsCacheEntry {
        added: Some(3),
        removed: Some(1),
        clean: Some(false),
        stats_head_sha: Some("head".to_owned()),
        stats_merge_base: Some("base".to_owned()),
        stats_dirty_key: Some("dirty".to_owned()),
        untracked_added: Some(2),
        ..DiffStatsCacheEntry::default()
    };
    let mut status = parse_status_entries(" M tracked\0", |_| 0, |_, _| {});
    status.dirty_key = Some("dirty".into());
    status.untracked_added = 7;
    let at = Some(("head", "base"));
    let tracked = Some(DiffStats {
        added: 1,
        removed: 1,
    });
    for clean in [Some(false), Some(true), None] {
        let entry = DiffStatsCacheEntry {
            clean,
            ..prior.clone()
        };
        assert_eq!(
            reusable_diff_stats(Some(&entry), at, Some(&status)),
            tracked
        );
    }
    assert_eq!(
        reusable_diff_stats(Some(&prior), at, None),
        None,
        "status failed"
    );
    assert_eq!(reusable_diff_stats(None, at, Some(&status)), None);
    assert_eq!(reusable_diff_stats(Some(&prior), None, Some(&status)), None);
    assert_eq!(
        reusable_diff_stats(Some(&prior), Some(("moved", "base")), Some(&status)),
        None
    );
    assert_eq!(
        reusable_diff_stats(Some(&prior), Some(("head", "moved")), Some(&status)),
        None
    );
    status.dirty_key = Some("changed".into());
    assert_eq!(reusable_diff_stats(Some(&prior), at, Some(&status)), None);
    status.dirty_key = Some("dirty".into());
    for broken in [
        DiffStatsCacheEntry {
            added: None,
            ..prior.clone()
        },
        DiffStatsCacheEntry {
            removed: None,
            ..prior.clone()
        },
        DiffStatsCacheEntry {
            stats_head_sha: None,
            ..prior.clone()
        },
        DiffStatsCacheEntry {
            stats_merge_base: None,
            ..prior.clone()
        },
        DiffStatsCacheEntry {
            stats_dirty_key: None,
            ..prior.clone()
        },
        DiffStatsCacheEntry {
            untracked_added: None,
            ..prior.clone()
        },
    ] {
        assert_eq!(reusable_diff_stats(Some(&broken), at, Some(&status)), None);
    }
}

#[test]
fn worktree_status_folds_untracked_into_churn_and_reads_clean() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    // `-b main` needs Git >= 2.28; an older git fails init and the helper
    // degrades to None, which is the documented fallback.
    if !repo.initialized {
        assert_eq!(
            refresh_entry(repo.path_str(), None, DueFacts::all()).clean,
            None
        );
        return;
    }
    repo.write("base.txt", "a\nb\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);

    // A pristine checkout at the trunk tip: proven clean, zero churn — the
    // exact reading the `≡` marker requires.
    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(entry.clean, Some(true));
    assert_eq!(entry.stats(), Some(DiffStats::default()));

    // An untracked two-line file nested in an untracked directory: invisible
    // to `git diff`, so the status probe must flag the tree dirty and fold
    // the lines into `+` (`--untracked-files=all` reaches inside the dir).
    std::fs::create_dir_all(repo.path().join("sub")).unwrap();
    repo.write("sub/notes.txt", "n1\nn2\n");
    let (entry, spawns) =
        spawns_during(|| refresh_entry(repo.path_str(), Some(&entry), LOCAL_ONLY));
    assert_eq!(spawns, 1, "untracked-only dirt skips numstat");
    assert_eq!(entry.clean, Some(false));
    assert_eq!(
        entry.stats(),
        Some(DiffStats {
            added: 2,
            removed: 0,
        }),
        "untracked lines count as churn"
    );

    // An untracked binary contributes no lines but still dirties the tree.
    std::fs::write(repo.path().join("blob.bin"), b"\x00\x01\x02").unwrap();
    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(entry.clean, Some(false));
    assert_eq!(
        entry.stats(),
        Some(DiffStats {
            added: 2,
            removed: 0,
        }),
        "a binary blob dirties the tree without inventing a line count"
    );
}

#[test]
fn did_work_reads_head_against_rimz_worktree_marker_base_ref() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        assert_eq!(
            refresh_entry(repo.path_str(), None, DueFacts::all()).did_work,
            None
        );
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    let base_ref = git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    write_rimz_worktree_marker(&repo, &base_ref);

    assert_eq!(
        refresh_entry(repo.path_str(), None, DueFacts::all()).did_work,
        Some(false),
        "a fresh fork has not moved past its marker base_ref"
    );

    assert!(repo.git(&["checkout", "-q", "-b", "feature"]));
    repo.write("feature.txt", "feature\n");
    let _ = repo.git(&["add", "feature.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "feature"]);
    assert_eq!(
        refresh_entry(repo.path_str(), None, DueFacts::all()).did_work,
        Some(true),
        "a worktree commit is visible even when later ancestry collapses"
    );
}

#[test]
fn did_work_treats_rebased_empty_worktree_as_trunk_lineage() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        assert_eq!(
            refresh_entry(repo.path_str(), None, DueFacts::all()).did_work,
            None
        );
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    let base_ref = git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    write_rimz_worktree_marker(&repo, &base_ref);

    assert!(repo.git(&["checkout", "-q", "-b", "feature"]));
    assert!(repo.git(&["checkout", "-q", "main"]));
    repo.write("other.txt", "other\n");
    let _ = repo.git(&["add", "other.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "other"]);
    assert!(repo.git(&["checkout", "-q", "feature"]));
    assert!(repo.git(&["rebase", "main"]));

    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(
        entry.did_work,
        Some(false),
        "a rebase that only tracks trunk does not create own work"
    );
    assert_eq!(entry.commits, Some(0));
    assert_eq!(entry.behind, Some(0));

    assert!(repo.git(&["checkout", "-q", "main"]));
    repo.write("later.txt", "later\n");
    let _ = repo.git(&["add", "later.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "later"]);
    assert!(repo.git(&["checkout", "-q", "feature"]));

    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(
        entry.did_work,
        Some(false),
        "trunk advancing again must not turn tracked trunk history into work"
    );
    assert_eq!(entry.commits, Some(0));
    assert_eq!(entry.behind, Some(1));
}

#[test]
fn did_work_stays_true_for_no_ff_merged_branch_tip() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        assert_eq!(
            refresh_entry(repo.path_str(), None, DueFacts::all()).did_work,
            None
        );
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);
    let base_ref = git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    write_rimz_worktree_marker(&repo, &base_ref);

    assert!(repo.git(&["checkout", "-q", "-b", "feature"]));
    repo.write("feature.txt", "feature\n");
    let _ = repo.git(&["add", "feature.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "feature"]);
    assert!(repo.git(&["checkout", "-q", "main"]));
    assert!(repo.git(&["merge", "--no-ff", "feature", "-m", "merge feature"]));
    assert!(repo.git(&["checkout", "-q", "feature"]));

    let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(
        entry.did_work,
        Some(true),
        "side-lineage branch tips remain own work after a no-ff merge"
    );
    assert_eq!(entry.landed, Some(true));
    assert_eq!(entry.commits, Some(0));
}

#[test]
fn merge_in_progress_reads_git_state_paths() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        assert_eq!(head_facts(repo.path()).merge_in_progress, None);
        return;
    }
    repo.write("base.txt", "base\n");
    let _ = repo.git(&["add", "base.txt"]);
    let _ = repo.git(&["commit", "-q", "-m", "base"]);

    assert_eq!(head_facts(repo.path()).merge_in_progress, Some(false));

    let merge_head = git_line(repo.path(), &["rev-parse", "--git-path", "MERGE_HEAD"]).unwrap();
    let merge_head = Path::new(&merge_head);
    let merge_head = if merge_head.is_absolute() {
        merge_head.to_path_buf()
    } else {
        repo.path().join(merge_head)
    };
    std::fs::write(merge_head, "deadbeef\n").unwrap();

    assert_eq!(head_facts(repo.path()).merge_in_progress, Some(true));
}

#[test]
fn refresh_entry_follows_unified_trunk_and_recomputes_on_trunk_change() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    if !repo.initialized {
        return;
    }
    repo.write("f", "x\n");
    assert!(repo.git(&["add", "f"]));
    assert!(repo.git(&["commit", "-q", "-m", "init"]));
    assert!(repo.git(&["branch", "develop"]));

    let initial = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(initial.trunk.as_deref(), Some("main"));

    assert!(repo.git(&["update-ref", "refs/remotes/origin/develop", "develop"]));
    assert!(repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/develop",
    ]));

    let local_tick = refresh_entry(repo.path_str(), Some(&initial), LOCAL_ONLY);
    assert_eq!(local_tick.trunk.as_deref(), Some("develop"));
}

#[test]
fn refresh_entry_ignores_tag_named_like_trunk() {
    for reftable in [false, true] {
        let init_args: &[&str] = if reftable {
            &["init", "-q", "--ref-format=reftable", "-b", "develop"]
        } else {
            &["init", "-q", "-b", "develop"]
        };
        let repo = GitFixture::init(init_args);
        if !repo.initialized {
            continue;
        }
        repo.write("f", "base\n");
        assert!(repo.git(&["add", "f"]));
        assert!(repo.git(&["commit", "-q", "-m", "base"]));
        assert!(repo.git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]));
        assert!(repo.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/develop",
        ]));
        let develop_sha = super::git_line(repo.path(), &["rev-parse", "refs/heads/develop"])
            .expect("develop sha");
        assert!(repo.git(&["checkout", "-q", "-b", "topic"]));
        repo.write("f", "base\ntopic\n");
        assert!(repo.git(&["add", "f"]));
        assert!(repo.git(&["commit", "-q", "-m", "topic"]));
        assert!(repo.git(&["tag", "develop", "HEAD"]));

        let entry = refresh_entry(repo.path_str(), None, DueFacts::all());
        assert_eq!(
            entry.trunk.as_deref(),
            Some("develop"),
            "reftable={reftable}"
        );
        assert_eq!(entry.commits, Some(1), "reftable={reftable}");
        assert_eq!(entry.behind, Some(0), "reftable={reftable}");
        assert_eq!(entry.landed, Some(false), "reftable={reftable}");
        assert_eq!(
            entry.merge_base.as_deref(),
            Some(develop_sha.as_str()),
            "reftable={reftable}"
        );
        assert_eq!(entry.added, Some(1), "reftable={reftable}");
    }
}

/// Idle, dirty entries for `count` scratch directories that are
/// not git repositories: a refresh stamps them without needing a fixture. All
/// are due at `BACKLOG_NOW_MS`, entry `i` stamped `1_000 + i`.
const BACKLOG_NOW_MS: u64 = 1_000_000;
const HOST_COMMIT_PASS_SHARE: usize =
    (crate::sidebar::meter::TICK_SPAWN_BUDGET / HOST_COMMIT_DUE_SPAWN_ESTIMATE) as usize;

fn backlog_fixture(count: usize) -> (tempfile::TempDir, Vec<String>, DiffStatsCache) {
    let root = tempfile::tempdir().unwrap();
    let needed: Vec<String> = (0..count)
        .map(|index| {
            let dir = root.path().join(format!("wt{index:02}"));
            std::fs::create_dir(&dir).unwrap();
            dir.to_str().unwrap().to_owned()
        })
        .collect();
    let mut cache = DiffStatsCache::default();
    for (index, path) in needed.iter().enumerate() {
        cache.entries.insert(
            path.clone(),
            DiffStatsCacheEntry {
                refreshed_at_ms: 1_000 + index as u64,
                commit_refreshed_at_ms: Some(1_000 + index as u64),
                clean: Some(false),
                ..DiffStatsCacheEntry::default()
            },
        );
    }
    (root, needed, cache)
}

fn refreshed_paths(cache: &DiffStatsCache) -> Vec<&str> {
    cache
        .entries
        .iter()
        .filter(|(_, entry)| entry.refreshed_at_ms == BACKLOG_NOW_MS)
        .map(|(path, _)| path.as_str())
        .collect()
}

fn run_pass(
    runtime: &crate::RuntimePaths,
    needed: &[String],
    focused: &BTreeSet<String>,
    hot: &BTreeMap<String, HotWorktree>,
    pass: RefreshPass,
) -> DiffStatsCache {
    (*refresh_diff_stats(
        &runtime.diff_stats_path(),
        runtime,
        needed,
        focused,
        hot,
        &BTreeSet::new(),
        BACKLOG_NOW_MS,
        pass,
        0,
        &mut GitRefreshState::default(),
    ))
    .clone()
}

#[test]
fn diff_stats_publication_leaves_group_roots_byte_identical() {
    let total = MAX_HOST_PASS_ENTRIES + 2;
    let (root, needed, cache) = backlog_fixture(total);
    let (_dir, runtime) = runtime_for(root.path());
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();
    atomic::write_temp_then_rename_cache(
        &runtime.group_roots_path(),
        &serde_json::json!({
            "refreshed_at_ms": BACKLOG_NOW_MS,
            "roots": needed,
            "marker_names": { needed[0].clone(): "feature" }
        }),
    )
    .unwrap();
    let before = std::fs::read(runtime.group_roots_path()).unwrap();

    let result = run_pass(
        &runtime,
        &needed,
        &BTreeSet::new(),
        &BTreeMap::new(),
        RefreshPass::Host,
    );

    assert_eq!(std::fs::read(runtime.group_roots_path()).unwrap(), before);
    let published: DiffStatsCache = atomic::read_json_cache(&runtime.diff_stats_path());
    let selected: Vec<_> = needed[..HOST_COMMIT_PASS_SHARE]
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(refreshed_paths(&result), selected);
    assert_eq!(refreshed_paths(&published), selected);
    assert_eq!(published.entries.len(), total);
}

#[test]
fn pre_split_diff_stats_keeps_fresh_entries_without_forks() {
    let (root, needed, mut cache) = backlog_fixture(1);
    let (_dir, runtime) = runtime_for(root.path());
    let entry = cache.entries.get_mut(&needed[0]).unwrap();
    entry.refreshed_at_ms = BACKLOG_NOW_MS;
    entry.commit_refreshed_at_ms = Some(BACKLOG_NOW_MS);
    entry.added = Some(7);
    let mut legacy = serde_json::to_value(&cache).unwrap();
    legacy["worktrees"] = serde_json::json!({
        "refreshed_at_ms": BACKLOG_NOW_MS,
        "roots": needed,
        "marker_names": {}
    });
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &legacy).unwrap();
    let before = std::fs::read(runtime.diff_stats_path()).unwrap();
    let forks = crate::proc::testkit::spawn_count();

    let result = run_pass(
        &runtime,
        &needed,
        &BTreeSet::new(),
        &BTreeMap::new(),
        RefreshPass::OneShot,
    );

    assert_eq!(crate::proc::testkit::spawn_count() - forks, 0);
    assert_eq!(
        serde_json::to_value(&result.entries).unwrap(),
        serde_json::to_value(&cache.entries).unwrap()
    );
    assert_eq!(std::fs::read(runtime.diff_stats_path()).unwrap(), before);
}

#[test]
fn selection_puts_priority_first_then_oldest_and_caps_the_rest() {
    let paths: Vec<String> = (0..6).map(|index| format!("/wt{index}")).collect();
    let stamped = |at: Option<u64>, commit: Option<u64>| DiffStatsCacheEntry {
        refreshed_at_ms: at.unwrap_or(0),
        commit_refreshed_at_ms: commit,
        ..DiffStatsCacheEntry::default()
    };
    let mut cache = DiffStatsCache::default();
    // wt0 hot, wt1 newest, wt2 oldest by its commit stamp, wt3 ties wt4, wt5 absent.
    cache
        .entries
        .insert(paths[0].clone(), stamped(Some(1), Some(1)));
    cache
        .entries
        .insert(paths[1].clone(), stamped(Some(900), Some(900)));
    cache
        .entries
        .insert(paths[2].clone(), stamped(Some(500), Some(100)));
    cache
        .entries
        .insert(paths[3].clone(), stamped(Some(300), Some(300)));
    cache
        .entries
        .insert(paths[4].clone(), stamped(Some(300), Some(300)));
    let due = || -> Vec<(String, DueFacts)> {
        paths
            .iter()
            .map(|path| (path.clone(), DueFacts::all()))
            .collect()
    };
    let focused = BTreeSet::from([paths[1].clone()]);
    let order = |limit, spawn_budget| -> Vec<String> {
        select_for_pass(
            due(),
            &cache,
            &HashMap::new(),
            &focused,
            &BTreeMap::new(),
            limit,
            spawn_budget,
        )
        .into_iter()
        .map(|(path, _)| path)
        .collect()
    };
    let by = |indexes: &[usize]| -> Vec<String> {
        indexes.iter().map(|index| paths[*index].clone()).collect()
    };

    // Focused, then missing (stamp 0), oldest stamp, ties in `needed` order.
    assert_eq!(order(None, None), by(&[1, 5, 0, 2, 3, 4]));
    assert_eq!(order(Some(4), None), by(&[1, 5, 0, 2]));
    // Priority entries are never dropped, even past the limit.
    assert_eq!(order(Some(1), None), by(&[1]));
    assert_eq!(order(Some(0), None), by(&[1]));

    assert_eq!(
        order(
            Some(MAX_HOST_PASS_ENTRIES),
            Some(crate::sidebar::meter::TICK_SPAWN_BUDGET)
        ),
        by(&[1, 5, 0])
    );
    assert_eq!(order(Some(MAX_HOST_PASS_ENTRIES), Some(0)), by(&[1]));

    let local_due: Vec<(String, DueFacts)> = paths
        .iter()
        .map(|path| (path.clone(), LOCAL_ONLY))
        .collect();
    let local_order: Vec<String> = select_for_pass(
        local_due,
        &cache,
        &HashMap::new(),
        &focused,
        &BTreeMap::new(),
        Some(MAX_HOST_PASS_ENTRIES),
        Some(10),
    )
    .into_iter()
    .map(|(path, _)| path)
    .collect();
    assert_eq!(local_order, by(&[1, 5, 0]));

    let mixed_due: Vec<(String, DueFacts)> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let due = if index == 1 {
                LOCAL_ONLY
            } else {
                DueFacts::all()
            };
            (path.clone(), due)
        })
        .collect();
    let mixed_order: Vec<String> = select_for_pass(
        mixed_due,
        &cache,
        &HashMap::new(),
        &focused,
        &BTreeMap::new(),
        Some(MAX_HOST_PASS_ENTRIES),
        Some(crate::sidebar::meter::TICK_SPAWN_BUDGET),
    )
    .into_iter()
    .map(|(path, _)| path)
    .collect();
    assert_eq!(mixed_order, by(&[1, 5, 0]));
}

#[test]
fn host_pass_refreshes_a_capped_oldest_first_share_and_one_shot_all() {
    let total = MAX_HOST_PASS_ENTRIES + 4;
    let (root, needed, cache) = backlog_fixture(total);
    let (_runtime_dir, runtime) = runtime_for(root.path());
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();
    let none = BTreeSet::new();

    let host = run_pass(
        &runtime,
        &needed,
        &none,
        &BTreeMap::new(),
        RefreshPass::Host,
    );
    assert_eq!(
        refreshed_paths(&host),
        needed[..HOST_COMMIT_PASS_SHARE]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        "the oldest entries go first"
    );

    // The next passes drain the backlog without repeating an entry.
    let mut latest = host.clone();
    let mut passes = 1usize;
    while refreshed_paths(&latest).len() < total {
        assert!(passes < total);
        latest = run_pass(
            &runtime,
            &needed,
            &none,
            &BTreeMap::new(),
            RefreshPass::Host,
        );
        passes += 1;
    }
    assert_eq!(passes, total.div_ceil(HOST_COMMIT_PASS_SHARE));
    assert_eq!(refreshed_paths(&latest).len(), total);
    assert!(
        needed
            .iter()
            .all(|path| latest.entries[path].refreshed_at_ms == BACKLOG_NOW_MS)
    );
    let first_wave = host.entries[&needed[0]].refreshed_at_ms;
    assert_eq!(
        latest.entries[&needed[0]].refreshed_at_ms, first_wave,
        "an entry refreshed in the first pass is not refreshed again"
    );

    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();
    let one_shot = run_pass(
        &runtime,
        &needed,
        &none,
        &BTreeMap::new(),
        RefreshPass::OneShot,
    );
    assert_eq!(
        refreshed_paths(&one_shot).len(),
        total,
        "one-shot is uncapped"
    );
}

#[test]
fn thawed_paths_are_due_and_priority_beyond_the_host_cap() {
    let total = 2 * MAX_HOST_PASS_ENTRIES + 3;
    let (root, needed, mut cache) = backlog_fixture(total);
    let (_runtime_dir, runtime) = runtime_for(root.path());
    let thawed: BTreeSet<_> = needed[MAX_HOST_PASS_ENTRIES..].iter().cloned().collect();
    for path in &thawed {
        let entry = cache.entries.get_mut(path).unwrap();
        entry.refreshed_at_ms = BACKLOG_NOW_MS - 1;
        entry.commit_refreshed_at_ms = Some(BACKLOG_NOW_MS - 1);
    }
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();
    let none = BTreeSet::new();
    let mut state = GitRefreshState {
        hibernated: thawed.clone(),
        ..Default::default()
    };
    let result = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        &needed,
        &none,
        &BTreeMap::new(),
        &none,
        BACKLOG_NOW_MS,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(
        refreshed_paths(&result),
        thawed.iter().map(String::as_str).collect::<Vec<_>>(),
        "every thawed path refreshes before the older backlog, even beyond eight"
    );
    assert!(state.hibernated.is_empty());
}

#[test]
fn host_pass_always_takes_every_due_focused_and_thawed_entry() {
    let total = MAX_HOST_PASS_ENTRIES + 4;
    let (root, needed, cache) = backlog_fixture(total);
    let (_runtime_dir, runtime) = runtime_for(root.path());
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();
    // The two newest entries are the last the age order would reach.
    let focused = BTreeSet::from([needed[total - 1].clone()]);
    let thawed = BTreeSet::from([needed[total - 2].clone()]);
    let hot = hot_paths(needed.clone());
    let pass = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        &needed,
        &focused,
        &hot,
        &BTreeSet::new(),
        BACKLOG_NOW_MS,
        RefreshPass::Host,
        0,
        &mut GitRefreshState {
            hibernated: thawed,
            ..Default::default()
        },
    );

    let refreshed = refreshed_paths(&pass);
    assert_eq!(refreshed.len(), HOST_COMMIT_PASS_SHARE);
    assert!(refreshed.contains(&needed[total - 1].as_str()));
    assert!(refreshed.contains(&needed[total - 2].as_str()));
    assert!(!refreshed.contains(&needed[total - 3].as_str()));
}

fn hold_diff_stats_lock(runtime: &crate::RuntimePaths) -> single_flight::ProducerGuard {
    match single_flight::coalesce(
        &runtime.lock_path("diff-stats.lock"),
        Duration::from_millis(1),
        1,
        || None::<()>,
    ) {
        Coalesced::Produce(guard) => guard,
        _ => panic!("the test takes the lock first"),
    }
}

#[test]
fn loser_returns_a_peers_publication_of_its_selection_without_forking() {
    let total = MAX_HOST_PASS_ENTRIES + 4;
    let (root, needed, cache) = backlog_fixture(total);
    let (_runtime_dir, runtime) = runtime_for(root.path());
    let cache_path = runtime.diff_stats_path();
    atomic::write_temp_then_rename_cache(&cache_path, &cache).unwrap();
    let guard = hold_diff_stats_lock(&runtime);

    // The peer's capped pass lands later: the loser's selection is fresh, the
    // rest of the backlog stays due.
    let mut published = cache.clone();
    for path in &needed[..MAX_HOST_PASS_ENTRIES] {
        published.entries.get_mut(path).unwrap().refreshed_at_ms = BACKLOG_NOW_MS;
        published
            .entries
            .get_mut(path)
            .unwrap()
            .commit_refreshed_at_ms = Some(BACKLOG_NOW_MS);
    }
    let writer_path = cache_path.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        atomic::write_temp_then_rename_cache(&writer_path, &published).unwrap();
    });

    let none = BTreeSet::new();
    let before = crate::proc::testkit::spawn_count();
    let loser = run_pass(
        &runtime,
        &needed,
        &none,
        &BTreeMap::new(),
        RefreshPass::Host,
    );
    writer.join().unwrap();
    drop(guard);

    assert_eq!(crate::proc::testkit::spawn_count() - before, 0);
    assert!(
        loser.entries[&needed[total - 1]].refreshed_at_ms < BACKLOG_NOW_MS,
        "entries outside the selection stay due"
    );
    assert_eq!(
        loser.entries[&needed[0]].refreshed_at_ms, BACKLOG_NOW_MS,
        "the peer's publication is what the loser returns"
    );
}

#[test]
fn timed_out_loser_refreshes_at_most_its_own_selection_and_writes_nothing() {
    let total = MAX_HOST_PASS_ENTRIES + 4;
    let (root, needed, cache) = backlog_fixture(total);
    let (_runtime_dir, runtime) = runtime_for(root.path());
    let cache_path = runtime.diff_stats_path();
    atomic::write_temp_then_rename_cache(&cache_path, &cache).unwrap();
    let guard = hold_diff_stats_lock(&runtime);
    let none = BTreeSet::new();

    let mut published = cache.clone();
    let peer_start = BACKLOG_NOW_MS - DIFF_STATS_IDLE_TTL.as_millis() as u64 - 1;
    for path in &needed[..MAX_HOST_PASS_ENTRIES] {
        let entry = published.entries.get_mut(path).unwrap();
        entry.refreshed_at_ms = peer_start;
        entry.commit_refreshed_at_ms = Some(peer_start);
    }
    let writer_path = cache_path.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        atomic::write_temp_then_rename_cache(&writer_path, &published).unwrap();
    });
    let loser = run_pass(
        &runtime,
        &needed,
        &none,
        &BTreeMap::new(),
        RefreshPass::Host,
    );
    writer.join().unwrap();
    drop(guard);

    assert_eq!(refreshed_paths(&loser).len(), HOST_COMMIT_PASS_SHARE);
    let on_disk: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(on_disk.entries[&needed[0]].refreshed_at_ms, peer_start);
    assert!(
        refreshed_paths(&on_disk).is_empty(),
        "a local fallback never writes the shared cache"
    );
}

const RETIRED_NOW_MS: u64 = 10 * 3_600_000;

fn retirement_pass(
    runtime: &crate::RuntimePaths,
    needed: &[String],
    pass: RefreshPass,
) -> DiffStatsCache {
    (*refresh_diff_stats(
        &runtime.diff_stats_path(),
        runtime,
        needed,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        RETIRED_NOW_MS,
        pass,
        0,
        &mut GitRefreshState::default(),
    ))
    .clone()
}

/// Two entries no caller needs: one stamped past `DIFF_STATS_RETIRED_TTL`
/// (its commit stamp is the newer and still too old), one inside it.
fn retired_entries(cache: &mut DiffStatsCache) {
    let retired_ttl = DIFF_STATS_RETIRED_TTL.as_millis() as u64;
    cache.entries.insert(
        "/retired-old".into(),
        DiffStatsCacheEntry {
            refreshed_at_ms: 0,
            commit_refreshed_at_ms: Some(RETIRED_NOW_MS - retired_ttl - 1),
            ..DiffStatsCacheEntry::default()
        },
    );
    cache.entries.insert(
        "/retired-young".into(),
        DiffStatsCacheEntry {
            refreshed_at_ms: 0,
            commit_refreshed_at_ms: Some(RETIRED_NOW_MS - retired_ttl),
            ..DiffStatsCacheEntry::default()
        },
    );
}

#[test]
fn the_elected_writer_drops_only_long_retired_entries() {
    // Every needed entry is due and older than the bound; the host cap leaves
    // two of them unrefreshed, and those stay because a caller needs them.
    let total = MAX_HOST_PASS_ENTRIES + 2;
    let (root, needed, mut cache) = backlog_fixture(total);
    retired_entries(&mut cache);
    let (_dir, runtime) = runtime_for(root.path());
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();

    let result = retirement_pass(&runtime, &needed, RefreshPass::Host);

    let published: DiffStatsCache = atomic::read_json_cache(&runtime.diff_stats_path());
    let mut kept: Vec<&str> = needed.iter().map(String::as_str).collect();
    kept.push("/retired-young");
    kept.sort_unstable();
    for cache in [&result, &published] {
        assert_eq!(
            cache.entries.keys().map(String::as_str).collect::<Vec<_>>(),
            kept
        );
    }
}

#[test]
fn a_pass_with_nothing_due_keeps_retired_entries() {
    let (root, needed, mut cache) = backlog_fixture(1);
    let entry = cache.entries.get_mut(&needed[0]).unwrap();
    entry.refreshed_at_ms = RETIRED_NOW_MS;
    entry.commit_refreshed_at_ms = Some(RETIRED_NOW_MS);
    retired_entries(&mut cache);
    let (_dir, runtime) = runtime_for(root.path());
    atomic::write_temp_then_rename_cache(&runtime.diff_stats_path(), &cache).unwrap();
    let before = std::fs::read(runtime.diff_stats_path()).unwrap();

    let result = retirement_pass(&runtime, &needed, RefreshPass::Host);

    assert!(result.entries.contains_key("/retired-old"));
    assert_eq!(std::fs::read(runtime.diff_stats_path()).unwrap(), before);
}

#[test]
fn hot_worktree_paths_tool_hooked_pins_every_builtin_and_unknown_kind() {
    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::from_second(1_750_000_000).unwrap();
    let key = dir.path().display().to_string();

    let is_hooked = |kind: &str| {
        let mut row = activity_row(true, Some(AgentStatus::Running), now, dir.path());
        row.name = kind.to_owned();
        let mut snapshot =
            SidebarSnapshot::build(WorkspaceId::from_project_root(dir.path()), vec![], now);
        snapshot.worktree_groups = vec![worktree_group(dir.path(), vec![row])].into();
        hot_worktree_paths(&snapshot)[&key].tool_hooked
    };

    let mut unhooked: Vec<_> = builtins
        .into_iter()
        .map(|definition| definition.spec().kind)
        .filter(|kind| !is_hooked(kind))
        .collect();
    unhooked.sort_unstable();
    assert_eq!(unhooked, Vec::<&str>::new());
    assert!(!is_hooked("unregistered-plugin"));

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    assert!(is_hooked("testbot"));
    assert!(!is_hooked("minimalbot"));
}

#[test]
fn sidebar_diff_stats_reuses_landed_memo_across_fresh_state_and_cli() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();
    let head_oid = git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    let memo_path = repo.path().join(".git/rimz-landed-memo.json");
    let key = format!("{main_oid}:{head_oid}");
    let (_dir, runtime) = runtime_for(repo.path());
    let path = repo.path_str().to_owned();

    let (cold, cold_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &runtime.diff_stats_path(),
            &runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut GitRefreshState::default(),
        )
    });
    assert_eq!(cold.entries[&path].landed, Some(false));
    assert!(
        memo_path.exists(),
        "publishing diff-stats pass must persist landed proof to rimz-landed-memo.json"
    );
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&memo_path).unwrap()).unwrap();
    assert_eq!(saved["entries"][&key]["landed"], serde_json::json!(false));
    assert_eq!(saved["entries"][&key]["ahead"], serde_json::json!(1));

    let (_dir2, fresh_runtime) = runtime_for(repo.path());
    let (warm, warm_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &fresh_runtime.diff_stats_path(),
            &fresh_runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut GitRefreshState::default(),
        )
    });
    assert_eq!(warm.entries[&path].landed, Some(false));
    assert!(
        warm_spawns < cold_spawns,
        "memo hit on fresh diff-stats state must skip the landed ladder (warm={warm_spawns}, cold={cold_spawns})"
    );

    let seeded_at = unix_now_ms();
    std::fs::write(
        &memo_path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "entries": {
                key.clone(): { "landed": true, "ahead": 1, "seen_at_ms": seeded_at }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let (_dir3, seeded_runtime) = runtime_for(repo.path());
    let (from_cli_memo, seeded_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &seeded_runtime.diff_stats_path(),
            &seeded_runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut GitRefreshState::default(),
        )
    });
    assert_eq!(
        from_cli_memo.entries[&path].landed,
        Some(true),
        "sidebar diff-stats must serve a proof stored in rimz-landed-memo.json"
    );
    assert_eq!(
        seeded_spawns, warm_spawns,
        "serving a memo proof forks no landed ladder"
    );

    let wt_dir = tempfile::tempdir().unwrap();
    let wt = wt_dir.path().join("wt-same-head");
    assert!(repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feature-copy",
        wt.to_str().unwrap(),
        "HEAD",
    ]));
    let wt_path = wt.to_str().unwrap().to_owned();
    let (_dir4, pair_runtime) = runtime_for(repo.path());
    let (pair, pair_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &pair_runtime.diff_stats_path(),
            &pair_runtime,
            &[path.clone(), wt_path.clone()],
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut GitRefreshState::default(),
        )
    });
    assert_eq!(pair.entries[&path].landed, Some(true));
    assert_eq!(pair.entries[&wt_path].landed, Some(true));
    assert_eq!(
        pair_spawns, 11,
        "main checkout and linked worktree share one lazy memo load (3 probes) plus 4 base forks each"
    );
}

#[test]
fn timed_out_landed_probe_publishes_no_verdict_and_reprobes_next_due_pass() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let (_dir, runtime) = runtime_for(repo.path());
    let path = repo.path_str().to_owned();
    let memo_path = repo.path().join(".git/rimz-landed-memo.json");
    let mut state = GitRefreshState::default();

    let first = {
        let _timeout =
            crate::proc::replay::timeout_matching(|_, args| args.iter().any(|a| a == "merge-tree"));
        refresh_diff_stats(
            &runtime.diff_stats_path(),
            &runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut state,
        )
    };
    let entry = &first.entries[&path];
    assert_eq!(entry.commits, Some(1));
    assert_eq!(entry.behind, Some(0));
    assert_eq!(entry.clean, Some(true));
    assert_eq!(
        entry.landed, None,
        "a timed-out landed ladder call must publish no verdict"
    );
    assert_eq!(entry.commit_refreshed_at_ms, Some(BACKLOG_NOW_MS));
    assert!(
        !memo_path.exists(),
        "a timed-out landed check must not persist a memo entry"
    );

    let next_ms = BACKLOG_NOW_MS + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let second = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        next_ms,
        RefreshPass::OneShot,
        0,
        &mut state,
    );
    assert_eq!(
        second.entries[&path].landed,
        Some(false),
        "next commit-due pass must re-probe after a timed-out landed check"
    );
}

#[test]
fn timed_out_first_parent_probe_publishes_no_did_work_and_reprobes_next_due_pass() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();
    write_rimz_worktree_marker(&repo, &main_oid);
    let (_dir, runtime) = runtime_for(repo.path());
    let path = repo.path_str().to_owned();
    let mut state = GitRefreshState::default();

    let first = {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|a| a == "--first-parent")
        });
        refresh_diff_stats(
            &runtime.diff_stats_path(),
            &runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut state,
        )
    };
    let entry = &first.entries[&path];
    assert_eq!(entry.commits, Some(1));
    assert_eq!(entry.landed, Some(false));
    assert_eq!(
        entry.did_work, None,
        "a timed-out first-parent scan must not publish did_work = Some(true)"
    );
    assert_eq!(entry.commit_refreshed_at_ms, Some(BACKLOG_NOW_MS));

    let next_ms = BACKLOG_NOW_MS + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let second = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        next_ms,
        RefreshPass::OneShot,
        0,
        &mut state,
    );
    assert_eq!(
        second.entries[&path].did_work,
        Some(true),
        "next commit-due pass must re-probe after a timed-out first-parent scan"
    );
}

#[test]
fn timed_out_trunk_fallback_keeps_prior_facts_and_publishes_no_verdict() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let feature_oid = git_line(repo.path(), &["rev-parse", "feature"]).unwrap();
    assert!(repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]));
    assert!(repo.git(&["checkout", "-q", "alias"]));
    write_rimz_worktree_marker(&repo, &feature_oid);

    let prior = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(
        prior.trunk_sha, None,
        "a symbolic-ref branch resolves through the git fallback"
    );
    assert_eq!(prior.trunk.as_deref(), Some("main"));
    assert_eq!(prior.commits, Some(0));
    assert_eq!(prior.landed, Some(true));
    assert_eq!(prior.did_work, Some(false));
    assert_eq!(prior.clean, Some(true));

    for due in [DueFacts::all(), LOCAL_ONLY] {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|a| a == "symbolic-ref")
        });
        let entry = refresh_entry(repo.path_str(), Some(&prior), due);
        assert_eq!(entry.trunk, prior.trunk, "due={due:?}");
        assert_eq!(entry.commits, prior.commits, "due={due:?}");
        assert_eq!(entry.behind, prior.behind, "due={due:?}");
        assert_eq!(entry.landed, prior.landed, "due={due:?}");
        assert_eq!(entry.did_work, prior.did_work, "due={due:?}");
        assert_eq!(entry.clean, prior.clean, "due={due:?}");
        assert_eq!(entry.added, prior.added, "due={due:?}");
    }

    let first_sight = {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|a| a == "symbolic-ref")
        });
        refresh_entry(repo.path_str(), None, DueFacts::all())
    };
    assert_eq!(first_sight.did_work, None);
    assert_eq!(first_sight.landed, None);
    assert!(first_sight.commit_refreshed_at_ms.is_some());
}

#[test]
fn local_only_pass_after_head_or_trunk_move_does_not_launder_stale_commit_facts() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();
    write_rimz_worktree_marker(&repo, &main_oid);
    let (_dir, runtime) = runtime_for(repo.path());
    let path = repo.path_str().to_owned();
    let focused = BTreeSet::from([path.clone()]);
    let mut state = GitRefreshState::default();
    let local_step = DIFF_STATS_FOCUSED_LOCAL_TTL.as_millis() as u64 + 1;
    let commit_step = DIFF_STATS_FOCUSED_COMMIT_TTL.as_millis() as u64 + 1;

    let t1 = BACKLOG_NOW_MS;
    let pass1 = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t1,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(pass1.entries[&path].commits, Some(1));
    assert_eq!(pass1.entries[&path].behind, Some(0));
    assert_eq!(pass1.entries[&path].landed, Some(false));
    assert_eq!(pass1.entries[&path].did_work, Some(true));

    repo.write("second.txt", "two\n");
    assert!(repo.git(&["add", "second.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "second"]));

    let t2 = t1 + local_step;
    let pass2 = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t2,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_ne!(pass2.entries[&path].head_sha, pass1.entries[&path].head_sha);
    assert_eq!(pass2.entries[&path].commits, Some(1));

    let t3 = t1 + commit_step;
    let pass3 = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t3,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(
        pass3.entries[&path].commits,
        Some(2),
        "commit-due pass after a local-only pass on a moved HEAD must re-measure commits"
    );

    assert!(repo.git(&["branch", "-f", "main", "HEAD"]));
    let t4 = t3 + local_step;
    let pass4 = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t4,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_ne!(
        pass4.entries[&path].trunk_sha,
        pass3.entries[&path].trunk_sha
    );
    assert_eq!(pass4.entries[&path].commits, Some(2));
    assert_eq!(pass4.entries[&path].landed, Some(false));

    let t5 = t3 + commit_step;
    let pass5 = refresh_diff_stats(
        &runtime.diff_stats_path(),
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t5,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(
        pass5.entries[&path].commits,
        Some(0),
        "commit-due pass after a local-only pass on a moved trunk must re-measure commits"
    );
    assert_eq!(pass5.entries[&path].behind, Some(0));
    assert_eq!(pass5.entries[&path].landed, Some(true));
}

#[test]
fn marker_base_ref_change_and_legacy_keyless_entry_miss_commit_reuse() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();
    let head_oid = git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    write_rimz_worktree_marker(&repo, &head_oid);

    let first = refresh_entry(repo.path_str(), None, DueFacts::all());
    assert_eq!(first.did_work, Some(false));

    write_rimz_worktree_marker(&repo, &main_oid);
    let marker_path = repo.path().join(".git/rimz-worktree.json");
    set_mtime(&marker_path, SystemTime::now() + Duration::from_secs(2));
    let updated = refresh_entry(repo.path_str(), Some(&first), DueFacts::all());
    assert_eq!(
        updated.did_work,
        Some(true),
        "marker base_ref change must invalidate commit reuse"
    );

    let empty = serde_json::to_value(DiffStatsCacheEntry::default()).unwrap();
    assert!(
        empty.get("commit_key").is_none(),
        "absent commit_key must be omitted from serialized cache entries"
    );

    let legacy: DiffStatsCacheEntry = serde_json::from_value(serde_json::json!({
        "refreshed_at_ms": 1_000,
        "commit_refreshed_at_ms": 1_000,
        "commits": 99,
        "behind": 88,
        "trunk": "main",
        "clean": true,
        "landed": true,
        "did_work": false,
        "head_sha": head_oid,
        "trunk_sha": main_oid,
        "merge_base": main_oid,
    }))
    .unwrap();
    let reprobed = refresh_entry(repo.path_str(), Some(&legacy), DueFacts::all());
    assert_eq!(
        reprobed.commits,
        Some(1),
        "a legacy entry without a commit key must miss when commit-due"
    );
    assert_eq!(reprobed.behind, Some(0));
    assert_eq!(reprobed.landed, Some(false));
    assert_eq!(reprobed.did_work, Some(true));
}

#[test]
fn first_parent_scan_is_reused_across_paths_and_passes_for_one_trunk_oid() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    assert!(repo.initialized);
    repo.write("base.txt", "base\n");
    assert!(repo.git(&["add", "base.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "base"]));
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();

    let wt_parent = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for index in 0..3 {
        let name = format!("wt-{index}");
        let branch = format!("feat-{index}");
        let wt = wt_parent.path().join(&name);
        assert!(repo.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            wt.to_str().unwrap(),
            "main",
        ]));
        std::fs::write(wt.join(format!("f{index}.txt")), "one\n").unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["add", "."])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["commit", "-q", "-m", "work"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(wt.join("base.txt"), format!("base\ndirty-{index}\n")).unwrap();
        write_marker_at(&wt, repo.path(), &name, &branch, &main_oid, None);
        paths.push(wt.to_str().unwrap().to_owned());
    }

    let (_dir, runtime) = runtime_for(repo.path());
    let mut state = GitRefreshState::default();
    let (pass1, spawns1) = spawns_during(|| {
        refresh_diff_stats(
            &runtime.diff_stats_path(),
            &runtime,
            &paths,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::OneShot,
            0,
            &mut state,
        )
    });
    for path in &paths {
        assert_eq!(pass1.entries[path].did_work, Some(true));
        assert_eq!(pass1.entries[path].commits, Some(1));
        assert_eq!(pass1.entries[path].clean, Some(false));
    }
    assert_eq!(
        spawns1, 13,
        "three dirty marked worktrees on one trunk OID must fork only one first-parent scan"
    );

    for (index, path) in paths.iter().enumerate() {
        let wt = Path::new(path);
        std::fs::write(wt.join(format!("extra{index}.txt")), "two\n").unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["add", &format!("extra{index}.txt")])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["commit", "-q", "-m", "more"])
                .status()
                .unwrap()
                .success()
        );
    }

    let t2 = BACKLOG_NOW_MS + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let (pass2, spawns2) = spawns_during(|| {
        refresh_diff_stats(
            &runtime.diff_stats_path(),
            &runtime,
            &paths,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t2,
            RefreshPass::OneShot,
            0,
            &mut state,
        )
    });
    for path in &paths {
        assert_eq!(pass2.entries[path].did_work, Some(true));
        assert_eq!(pass2.entries[path].commits, Some(2));
    }
    assert_eq!(
        spawns2, 12,
        "unchanged trunk OID must reuse cached first-parent set across passes with zero scans"
    );

    repo.write("trunk.txt", "advance\n");
    assert!(repo.git(&["add", "trunk.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "advance"]));
    let t3 = t2 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let (pass3, spawns3) = spawns_during(|| {
        refresh_diff_stats(
            &runtime.diff_stats_path(),
            &runtime,
            &paths,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t3,
            RefreshPass::OneShot,
            0,
            &mut state,
        )
    });
    for path in &paths {
        assert_eq!(pass3.entries[path].behind, Some(1));
        assert_eq!(pass3.entries[path].did_work, Some(true));
    }
    assert_eq!(
        spawns3, 10,
        "moved trunk OID reuses numstat on unchanged merge-base and forks one shared first-parent scan across all three paths"
    );
}

#[test]
fn refresh_diff_stats_leaves_prior_cached_arc_unmutated() {
    let repo = GitFixture::init(&["init", "-q"]);
    assert!(repo.initialized);
    let (_dir, runtime) = runtime_for(repo.path());
    let path = runtime.diff_stats_path();
    let mut initial = DiffStatsCache::default();
    initial.entries.insert(
        "/preserved".to_owned(),
        DiffStatsCacheEntry {
            refreshed_at_ms: 1_000_000,
            commit_refreshed_at_ms: Some(1_000_000),
            ..DiffStatsCacheEntry::default()
        },
    );
    atomic::write_temp_then_rename_cache(&path, &initial).unwrap();

    let held = read_diff_stats_cache(&path);
    assert_eq!(held.entries.len(), 1);
    assert!(held.entries.contains_key("/preserved"));

    let before_lanes = crate::disk::parse_cache::testkit::lane_read_counts();
    let updated = refresh_diff_stats(
        &path,
        &runtime,
        &[repo.path_str().to_owned()],
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        1_000_000,
        RefreshPass::OneShot,
        0,
        &mut GitRefreshState::default(),
    );
    let after_lanes = crate::disk::parse_cache::testkit::lane_read_counts();
    assert_eq!(
        after_lanes.0 - before_lanes.0,
        2,
        "locked produce path must read diff-stats uncached rather than through the parse cache"
    );
    assert!(!Arc::ptr_eq(&held, &updated));
    assert_eq!(held.entries.len(), 1);
    assert!(!held.entries.contains_key(repo.path_str()));
    assert!(updated.entries.contains_key(repo.path_str()));

    let reloaded = read_diff_stats_cache(&path);
    assert!(reloaded.entries.contains_key(repo.path_str()));
}

fn cache_file_identity(path: &Path) -> (u64, Vec<u8>) {
    let bytes = std::fs::read(path).unwrap();
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).unwrap().ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    (ino, bytes)
}

#[test]
fn unchanged_due_pass_skips_file_rewrite_advances_memory_stamps_and_flushes_after_bound() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let (_dir, runtime) = runtime_for(repo.path());
    let cache_path = runtime.diff_stats_path();
    let path = repo.path_str().to_owned();
    let focused = BTreeSet::from([path.clone()]);
    let local_step = DIFF_STATS_FOCUSED_LOCAL_TTL.as_millis() as u64 + 1;
    let flush_ms = DIFF_STATS_STAMP_FLUSH_TTL.as_millis() as u64;
    let mut state = GitRefreshState::default();

    let t1 = BACKLOG_NOW_MS;
    let pass1 = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t1,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(pass1.entries[&path].clean, Some(true));
    let id1 = cache_file_identity(&cache_path);

    let mut rewrites_inside_bound = 0u32;
    let mut prev_id = id1.clone();
    let t2 = t1 + local_step;
    let (pass2, spawns2) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            std::slice::from_ref(&path),
            &focused,
            &BTreeMap::new(),
            &BTreeSet::new(),
            t2,
            RefreshPass::Host,
            0,
            &mut state,
        )
    });
    assert!(spawns2 > 0, "due focused root must probe git status");
    assert_eq!(pass2.entries[&path].refreshed_at_ms, t2);
    let id2 = cache_file_identity(&cache_path);
    if id2 != prev_id {
        rewrites_inside_bound += 1;
        prev_id = id2;
    }

    let t3 = t2 + 1_000;
    let (_, spawns3) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            std::slice::from_ref(&path),
            &focused,
            &BTreeMap::new(),
            &BTreeSet::new(),
            t3,
            RefreshPass::Host,
            0,
            &mut state,
        )
    });
    assert_eq!(
        spawns3, 0,
        "memory stamp must keep unchanged root fresh on the next pass without a disk rewrite"
    );

    let t4 = t1 + flush_ms;
    let _ = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t4,
        RefreshPass::Host,
        0,
        &mut state,
    );
    let id4 = cache_file_identity(&cache_path);
    if id4 != prev_id {
        rewrites_inside_bound += 1;
        prev_id = id4;
    }
    assert_eq!(
        rewrites_inside_bound, 0,
        "unchanged due refreshes within the stamp flush bound must perform zero disk rewrites"
    );
    assert_eq!(prev_id, id1);

    let t5 = t4 + local_step;
    let _ = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t5,
        RefreshPass::Host,
        0,
        &mut state,
    );
    let id5 = cache_file_identity(&cache_path);
    assert_ne!(
        id5, id1,
        "stamp flush must rewrite diff-stats.json once memory stamps pass the flush bound"
    );
    let flushed_disk: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(flushed_disk.entries[&path].refreshed_at_ms, t5);

    repo.write("dirty.txt", "changed\n");
    let t6 = t5 + local_step;
    let pass6 = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t6,
        RefreshPass::Host,
        0,
        &mut state,
    );
    let id6 = cache_file_identity(&cache_path);
    assert_ne!(
        id6, id5,
        "a fact change must rewrite diff-stats.json immediately even inside the stamp flush bound"
    );
    let changed_disk: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(pass6.entries[&path].clean, Some(false));
    assert_eq!(changed_disk.entries[&path].clean, Some(false));

    let repo_b = feature_branch_fixture();
    assert!(repo_b.initialized);
    let path_b = repo_b.path_str().to_owned();
    let both = vec![path.clone(), path_b.clone()];
    let mut multi_state = GitRefreshState::default();
    let (_multi_dir, multi_runtime) = runtime_for(repo.path());
    let multi_cache_path = multi_runtime.diff_stats_path();

    let m1 = BACKLOG_NOW_MS;
    let _ = refresh_diff_stats(
        &multi_cache_path,
        &multi_runtime,
        &both,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        m1,
        RefreshPass::OneShot,
        0,
        &mut multi_state,
    );

    repo.write("churn.txt", "frequent\n");
    let m2 = m1 + DIFF_STATS_IDLE_TTL.as_millis() as u64 / 2;
    let _ = refresh_diff_stats(
        &multi_cache_path,
        &multi_runtime,
        &both,
        &BTreeSet::from([path.clone()]),
        &BTreeMap::new(),
        &BTreeSet::new(),
        m2,
        RefreshPass::Host,
        0,
        &mut multi_state,
    );
    let mid_disk: DiffStatsCache = atomic::read_json_cache(&multi_cache_path);
    assert_eq!(mid_disk.entries[&path].refreshed_at_ms, m2);
    assert_eq!(mid_disk.entries[&path_b].refreshed_at_ms, m1);
    let id_mid = cache_file_identity(&multi_cache_path);

    let m3 = m1 + flush_ms;
    let _ = refresh_diff_stats(
        &multi_cache_path,
        &multi_runtime,
        &both,
        &BTreeSet::new(),
        &hot_paths([path_b.clone()]),
        &BTreeSet::new(),
        m3,
        RefreshPass::Host,
        0,
        &mut multi_state,
    );
    assert_eq!(
        cache_file_identity(&multi_cache_path),
        id_mid,
        "quiet root at exact flush bound must not rewrite yet"
    );

    let m4 = m1 + flush_ms + DIFF_STATS_TTL.as_millis() as u64 + 1;
    let _ = refresh_diff_stats(
        &multi_cache_path,
        &multi_runtime,
        &both,
        &BTreeSet::new(),
        &hot_paths([path_b.clone()]),
        &BTreeSet::new(),
        m4,
        RefreshPass::Host,
        0,
        &mut multi_state,
    );
    assert_ne!(
        cache_file_identity(&multi_cache_path),
        id_mid,
        "a busy root's recent disk stamp must not keep another root's disk stamp stale past the flush bound"
    );
    let flushed_multi: DiffStatsCache = atomic::read_json_cache(&multi_cache_path);
    assert_eq!(flushed_multi.entries[&path_b].refreshed_at_ms, m4);
    assert_eq!(
        flushed_multi.entries[&path_b].commit_refreshed_at_ms,
        Some(m4)
    );
}

#[test]
fn host_pass_on_trunk_advance_stays_within_tick_spawn_budget_with_focused_first() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    assert!(repo.initialized);
    repo.write("base.txt", "base\n");
    assert!(repo.git(&["add", "base.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "base"]));
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();

    let wt_parent = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for index in 0..8 {
        let name = format!("wt-{index}");
        let branch = format!("feat-{index}");
        let wt = wt_parent.path().join(&name);
        assert!(repo.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            wt.to_str().unwrap(),
            "main",
        ]));
        std::fs::write(wt.join(format!("f{index}.txt")), "one\n").unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["add", "."])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["commit", "-q", "-m", "work"])
                .status()
                .unwrap()
                .success()
        );
        write_marker_at(&wt, repo.path(), &name, &branch, &main_oid, None);
        paths.push(wt.to_str().unwrap().to_owned());
    }

    let (_dir, runtime) = runtime_for(repo.path());
    let cache_path = runtime.diff_stats_path();
    let mut state = GitRefreshState::default();
    let t1 = BACKLOG_NOW_MS;
    let _ = refresh_diff_stats(
        &cache_path,
        &runtime,
        &paths,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t1,
        RefreshPass::OneShot,
        0,
        &mut state,
    );

    repo.write("trunk.txt", "advance\n");
    assert!(repo.git(&["add", "trunk.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "advance"]));

    let focused_path = paths[paths.len() - 1].clone();
    let focused = BTreeSet::from([focused_path.clone()]);
    let t2 = t1 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;

    let (pass1, spawns1) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            &paths,
            &focused,
            &BTreeMap::new(),
            &BTreeSet::new(),
            t2,
            RefreshPass::Host,
            0,
            &mut state,
        )
    });
    assert!(
        spawns1 <= crate::sidebar::meter::TICK_SPAWN_BUDGET,
        "host diff_stats pass on trunk advance exceeded tick spawn budget: {spawns1} > {}",
        crate::sidebar::meter::TICK_SPAWN_BUDGET,
    );
    assert_eq!(
        pass1.entries[&focused_path].behind,
        Some(1),
        "focused root must refresh in the first host pass on a trunk advance"
    );

    let mut latest = pass1;
    let mut pass_spawns = vec![spawns1];
    while paths
        .iter()
        .any(|path| latest.entries[path].behind != Some(1))
    {
        assert!(
            pass_spawns.len() < 16,
            "host passes must drain all deferred roots"
        );
        let (next, spawns) = spawns_during(|| {
            refresh_diff_stats(
                &cache_path,
                &runtime,
                &paths,
                &focused,
                &BTreeMap::new(),
                &BTreeSet::new(),
                t2,
                RefreshPass::Host,
                0,
                &mut state,
            )
        });
        assert!(
            spawns <= crate::sidebar::meter::TICK_SPAWN_BUDGET,
            "drain pass {} exceeded tick spawn budget: {spawns} > {}",
            pass_spawns.len(),
            crate::sidebar::meter::TICK_SPAWN_BUDGET,
        );
        latest = next;
        pass_spawns.push(spawns);
    }
    assert_eq!(
        pass_spawns,
        vec![31, 30, 21],
        "8 clean ahead worktrees on a trunk advance drain within the 32-spawn host pass budget"
    );

    repo.write("trunk2.txt", "advance 2\n");
    assert!(repo.git(&["add", "trunk2.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "advance 2"]));
    let t3 = t2 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let (one_shot, one_shot_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            &paths,
            &focused,
            &BTreeMap::new(),
            &BTreeSet::new(),
            t3,
            RefreshPass::OneShot,
            0,
            &mut state,
        )
    });
    assert!(
        paths
            .iter()
            .all(|path| one_shot.entries[path].behind == Some(2)),
        "one-shot pass stays uncapped and refreshes all 8 roots in one pass"
    );
    assert_eq!(
        one_shot_spawns, 76,
        "one-shot pass on 8-root trunk advance confirms uncapped baseline"
    );
}

#[test]
fn timed_out_git_status_publishes_no_verdict_and_reprobes_next_due_pass() {
    let repo = feature_branch_fixture();
    assert!(repo.initialized);
    let (_dir, runtime) = runtime_for(repo.path());
    let cache_path = runtime.diff_stats_path();
    let path = repo.path_str().to_owned();
    let mut state = GitRefreshState::default();

    let first = {
        let _timeout =
            crate::proc::replay::timeout_matching(|_, args| args.iter().any(|a| a == "status"));
        refresh_diff_stats(
            &cache_path,
            &runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            BACKLOG_NOW_MS,
            RefreshPass::Host,
            0,
            &mut state,
        )
    };
    let entry = &first.entries[&path];
    assert_eq!(entry.clean, None);
    assert_eq!(entry.stats_dirty_key, None);
    assert_eq!(entry.landed, None);
    assert_eq!(entry.refreshed_at_ms, BACKLOG_NOW_MS);
    let on_disk: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(on_disk.entries[&path].clean, None);

    let t2 = BACKLOG_NOW_MS + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let second = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t2,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(second.entries[&path].clean, Some(true));
    assert_eq!(second.entries[&path].landed, Some(false));
    let on_disk: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(on_disk.entries[&path].clean, Some(true));

    let t3 = t2 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let third = {
        let _timeout =
            crate::proc::replay::timeout_matching(|_, args| args.iter().any(|a| a == "status"));
        refresh_diff_stats(
            &cache_path,
            &runtime,
            std::slice::from_ref(&path),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t3,
            RefreshPass::Host,
            0,
            &mut state,
        )
    };
    assert_eq!(third.entries[&path].clean, None);
    let on_disk: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(on_disk.entries[&path].clean, None);

    let t4 = t3 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let fourth = refresh_diff_stats(
        &cache_path,
        &runtime,
        std::slice::from_ref(&path),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t4,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert_eq!(fourth.entries[&path].clean, Some(true));
}

#[test]
fn memory_stamps_preserve_oldest_due_ordering_thaw_baseline_and_retirement() {
    let a = "/wt-a".to_owned();
    let b = "/wt-b".to_owned();
    let retired = "/wt-retired".to_owned();
    let mut cache = DiffStatsCache {
        entries: BTreeMap::from([
            (
                a.clone(),
                DiffStatsCacheEntry {
                    refreshed_at_ms: 100,
                    commit_refreshed_at_ms: Some(100),
                    ..Default::default()
                },
            ),
            (
                b.clone(),
                DiffStatsCacheEntry {
                    refreshed_at_ms: 200,
                    commit_refreshed_at_ms: Some(200),
                    ..Default::default()
                },
            ),
            (
                retired.clone(),
                DiffStatsCacheEntry {
                    refreshed_at_ms: 100,
                    commit_refreshed_at_ms: Some(100),
                    ..Default::default()
                },
            ),
        ]),
    };
    let retired_ttl = DIFF_STATS_RETIRED_TTL.as_millis() as u64;
    let stamps = HashMap::from([
        (
            a.clone(),
            RefreshStamps {
                local: 500,
                commit: Some(500),
            },
        ),
        (
            retired.clone(),
            RefreshStamps {
                local: 1_000,
                commit: Some(1_000),
            },
        ),
    ]);

    let due = vec![(a.clone(), DueFacts::all()), (b.clone(), DueFacts::all())];
    let ordered: Vec<String> = select_for_pass(
        due,
        &cache,
        &stamps,
        &BTreeSet::new(),
        &BTreeMap::new(),
        Some(1),
        None,
    )
    .into_iter()
    .map(|(path, _)| path)
    .collect();
    assert_eq!(ordered, vec![b.clone()]);

    let thawed = BTreeMap::from([(a.clone(), (500, 500))]);
    assert!(
        !stale_paths(
            &cache,
            &stamps,
            std::slice::from_ref(&a),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            &thawed,
            501,
        )
        .is_empty(),
        "thawed root with memory stamp equal to baseline stays due"
    );

    let pruned = prune_retired(
        &mut cache,
        &[a.clone(), b.clone()],
        &stamps,
        1_000 + retired_ttl,
    );
    assert!(!pruned);
    assert!(cache.entries.contains_key(&retired));

    let pruned = prune_retired(
        &mut cache,
        &[a.clone(), b.clone()],
        &stamps,
        1_000 + retired_ttl + 1,
    );
    assert!(pruned);
    assert!(!cache.entries.contains_key(&retired));

    let flush_ms = DIFF_STATS_STAMP_FLUSH_TTL.as_millis() as u64;
    let disk = DiffStatsCache {
        entries: BTreeMap::from([
            (
                a.clone(),
                DiffStatsCacheEntry {
                    refreshed_at_ms: 1_000,
                    commit_refreshed_at_ms: Some(1_000),
                    ..Default::default()
                },
            ),
            (
                b.clone(),
                DiffStatsCacheEntry {
                    refreshed_at_ms: 1_000 + flush_ms / 2,
                    commit_refreshed_at_ms: Some(1_000 + flush_ms / 2),
                    ..Default::default()
                },
            ),
        ]),
    };
    let at_bound = HashMap::from([(
        a.clone(),
        RefreshStamps {
            local: 1_000 + flush_ms,
            commit: Some(1_000),
        },
    )]);
    let empty = HashMap::new();
    assert!(!stamp_flush_due(&disk, &at_bound, &empty));
    let past_bound = HashMap::from([(
        a,
        RefreshStamps {
            local: 1_000 + flush_ms + 1,
            commit: Some(1_000),
        },
    )]);
    assert!(stamp_flush_due(&disk, &past_bound, &empty));
    assert!(stamp_flush_due(&disk, &at_bound, &past_bound));
}

#[test]
fn host_pass_spawn_budget_accounts_for_prior_step_spawns_and_keeps_priority_roots() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    assert!(repo.initialized);
    repo.write("base.txt", "base\n");
    assert!(repo.git(&["add", "base.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "base"]));
    let main_oid = git_line(repo.path(), &["rev-parse", "main"]).unwrap();

    let wt_parent = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for index in 0..4 {
        let name = format!("thaw-{index}");
        let branch = format!("thaw-{index}");
        let wt = wt_parent.path().join(&name);
        assert!(repo.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            wt.to_str().unwrap(),
            "main",
        ]));
        std::fs::write(wt.join(format!("f{index}.txt")), "one\n").unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["add", "."])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["commit", "-q", "-m", "work"])
                .status()
                .unwrap()
                .success()
        );
        write_marker_at(&wt, repo.path(), &name, &branch, &main_oid, None);
        paths.push(wt.to_str().unwrap().to_owned());
    }

    let (_dir, runtime) = runtime_for(repo.path());
    let cache_path = runtime.diff_stats_path();
    let mut state = GitRefreshState::default();
    let t1 = BACKLOG_NOW_MS;
    let _ = refresh_diff_stats(
        &cache_path,
        &runtime,
        &paths,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t1,
        RefreshPass::OneShot,
        0,
        &mut state,
    );

    repo.write("trunk.txt", "advance\n");
    assert!(repo.git(&["add", "trunk.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "advance"]));

    let t2 = t1 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let (exhausted, spawns0) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            &paths,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t2,
            RefreshPass::Host,
            crate::sidebar::meter::TICK_SPAWN_BUDGET,
            &mut state,
        )
    });
    assert_eq!(
        spawns0, 0,
        "exhausted prior spawn budget with no priority roots must fork nothing"
    );
    assert!(
        paths
            .iter()
            .all(|path| exhausted.entries[path].behind == Some(0))
    );

    let prior_spawns = crate::sidebar::meter::TICK_SPAWN_BUDGET - HOST_COMMIT_DUE_SPAWN_ESTIMATE;
    let pass1 = refresh_diff_stats(
        &cache_path,
        &runtime,
        &paths,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t2,
        RefreshPass::Host,
        prior_spawns,
        &mut state,
    );
    assert_eq!(pass1.entries[&paths[0]].behind, Some(1));
    assert!(
        paths[1..]
            .iter()
            .all(|path| pass1.entries[path].behind == Some(0)),
        "only one non-priority commit-due root fits the remaining spawn estimate"
    );

    state.hibernated = BTreeSet::from([paths[2].clone()]);
    let focused = BTreeSet::from([paths[3].clone()]);
    let pass2 = refresh_diff_stats(
        &cache_path,
        &runtime,
        &paths,
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t2,
        RefreshPass::Host,
        crate::sidebar::meter::TICK_SPAWN_BUDGET,
        &mut state,
    );
    assert!(state.hibernated.is_empty());
    assert_eq!(pass2.entries[&paths[3]].behind, Some(1));
    assert_eq!(pass2.entries[&paths[2]].behind, Some(1));
    assert_eq!(
        pass2.entries[&paths[1]].behind,
        Some(0),
        "priority roots always run even with zero remaining budget while non-priority roots defer"
    );

    let pass3 = refresh_diff_stats(
        &cache_path,
        &runtime,
        &paths,
        &focused,
        &BTreeMap::new(),
        &BTreeSet::new(),
        t2,
        RefreshPass::Host,
        0,
        &mut state,
    );
    assert!(
        paths
            .iter()
            .all(|path| pass3.entries[path].behind == Some(1))
    );
}

#[test]
fn unchanged_idle_and_hibernated_waves_skip_rewrites_until_flush_bound() {
    let repo = GitFixture::init(&["init", "-q", "-b", "main"]);
    assert!(repo.initialized);
    repo.write("base.txt", "base\n");
    assert!(repo.git(&["add", "base.txt"]));
    assert!(repo.git(&["commit", "-q", "-m", "base"]));

    let wt_parent = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for index in 0..6 {
        let name = format!("wave-{index}");
        let branch = format!("wave-{index}");
        let wt = wt_parent.path().join(&name);
        assert!(repo.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            wt.to_str().unwrap(),
            "main",
        ]));
        paths.push(wt.to_str().unwrap().to_owned());
    }

    let drain_wave = |cache_path: &Path,
                      runtime: &crate::RuntimePaths,
                      hibernated: &BTreeSet<String>,
                      now_ms: u64,
                      state: &mut GitRefreshState|
     -> (u32, u32) {
        let mut prev_id = cache_file_identity(cache_path);
        let mut passes = 0u32;
        let mut rewrites = 0u32;
        loop {
            passes += 1;
            assert!(passes <= 16, "host wave must drain all 6 roots");
            let latest = refresh_diff_stats(
                cache_path,
                runtime,
                &paths,
                &BTreeSet::new(),
                &BTreeMap::new(),
                hibernated,
                now_ms,
                RefreshPass::Host,
                0,
                state,
            );
            let next_id = cache_file_identity(cache_path);
            if next_id != prev_id {
                rewrites += 1;
                prev_id = next_id;
            }
            if paths
                .iter()
                .all(|path| latest.entries[path].refreshed_at_ms == now_ms)
            {
                return (passes, rewrites);
            }
        }
    };

    let (_idle_dir, idle_runtime) = runtime_for(repo.path());
    let idle_cache_path = idle_runtime.diff_stats_path();
    let mut idle_state = GitRefreshState::default();
    let t0 = BACKLOG_NOW_MS;
    let _ = refresh_diff_stats(
        &idle_cache_path,
        &idle_runtime,
        &paths,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t0,
        RefreshPass::OneShot,
        0,
        &mut idle_state,
    );
    let idle_seed_id = cache_file_identity(&idle_cache_path);
    let idle_step = DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    let mut idle_rewrites_inside_bound = 0u32;
    let mut idle_passes_inside_bound = 0u32;
    for wave in 1..=5 {
        let wave_ms = t0 + wave * idle_step;
        let (passes, rewrites) = drain_wave(
            &idle_cache_path,
            &idle_runtime,
            &BTreeSet::new(),
            wave_ms,
            &mut idle_state,
        );
        assert_eq!(passes, 2, "6 idle roots drain in 2 host passes");
        idle_passes_inside_bound += passes;
        idle_rewrites_inside_bound += rewrites;
        let (_, quiet_spawns) = spawns_during(|| {
            refresh_diff_stats(
                &idle_cache_path,
                &idle_runtime,
                &paths,
                &BTreeSet::new(),
                &BTreeMap::new(),
                &BTreeSet::new(),
                wave_ms + 1_000,
                RefreshPass::Host,
                0,
                &mut idle_state,
            )
        });
        assert_eq!(
            quiet_spawns, 0,
            "memory stamps keep unchanged idle wave {wave} fresh without rewriting disk"
        );
    }
    assert_eq!(idle_passes_inside_bound, 10);
    assert_eq!(
        idle_rewrites_inside_bound, 0,
        "five unchanged idle waves inside the flush bound must perform zero disk rewrites"
    );
    assert_eq!(cache_file_identity(&idle_cache_path), idle_seed_id);

    let wave6_ms = t0 + 6 * idle_step;
    let (wave6_passes, wave6_rewrites) = drain_wave(
        &idle_cache_path,
        &idle_runtime,
        &BTreeSet::new(),
        wave6_ms,
        &mut idle_state,
    );
    assert_eq!(wave6_passes, 2);
    assert_eq!(
        wave6_rewrites, 1,
        "idle wave past the flush bound flushes once across the full 6-root wave"
    );
    let idle_flushed: DiffStatsCache = atomic::read_json_cache(&idle_cache_path);
    let wave5_ms = t0 + 5 * idle_step;
    assert!(paths.iter().all(|path| {
        let stamp = idle_flushed.entries[path].refreshed_at_ms;
        stamp == wave5_ms || stamp == wave6_ms
    }));
    assert!(paths.iter().all(|path| {
        wave6_ms.saturating_sub(idle_flushed.entries[path].refreshed_at_ms)
            < DIFF_STATS_RETIRED_TTL.as_millis() as u64
    }));

    let (_hib_dir, hib_runtime) = runtime_for(repo.path());
    let hib_cache_path = hib_runtime.diff_stats_path();
    let hib_set: BTreeSet<String> = paths.iter().cloned().collect();
    let mut hib_state = GitRefreshState::default();
    let _ = refresh_diff_stats(
        &hib_cache_path,
        &hib_runtime,
        &paths,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &hib_set,
        t0,
        RefreshPass::OneShot,
        0,
        &mut hib_state,
    );
    let hib_seed_id = cache_file_identity(&hib_cache_path);
    let hib_step = DIFF_STATS_HIBERNATED_TTL.as_millis() as u64 + 1;
    let mut hib_rewrites_inside_bound = 0u32;
    let mut hib_passes_inside_bound = 0u32;
    for wave in 1..=2 {
        let wave_ms = t0 + wave * hib_step;
        let (passes, rewrites) = drain_wave(
            &hib_cache_path,
            &hib_runtime,
            &hib_set,
            wave_ms,
            &mut hib_state,
        );
        assert_eq!(passes, 2, "6 hibernated roots drain in 2 host passes");
        hib_passes_inside_bound += passes;
        hib_rewrites_inside_bound += rewrites;
    }
    assert_eq!(hib_passes_inside_bound, 4);
    assert_eq!(
        hib_rewrites_inside_bound, 0,
        "two unchanged hibernated waves inside the flush bound must perform zero disk rewrites"
    );
    assert_eq!(cache_file_identity(&hib_cache_path), hib_seed_id);

    let hib_wave3_ms = t0 + 3 * hib_step;
    let (hib_wave3_passes, hib_wave3_rewrites) = drain_wave(
        &hib_cache_path,
        &hib_runtime,
        &hib_set,
        hib_wave3_ms,
        &mut hib_state,
    );
    assert_eq!(hib_wave3_passes, 2);
    assert_eq!(
        hib_wave3_rewrites, 1,
        "hibernated wave past the flush bound flushes once across the full 6-root wave"
    );
    let hib_flushed: DiffStatsCache = atomic::read_json_cache(&hib_cache_path);
    let hib_wave2_ms = t0 + 2 * hib_step;
    assert!(paths.iter().all(|path| {
        let stamp = hib_flushed.entries[path].refreshed_at_ms;
        stamp == hib_wave2_ms || stamp == hib_wave3_ms
    }));
}

#[cfg(unix)]
#[test]
fn failed_cache_write_does_not_commit_memory_stamps_and_reprobes_next_pass() {
    use std::os::unix::fs::PermissionsExt;

    struct ModeRestore(PathBuf, u32);
    impl Drop for ModeRestore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1));
        }
    }

    let repo_a = feature_branch_fixture();
    let repo_b = feature_branch_fixture();
    assert!(repo_a.initialized && repo_b.initialized);
    let (_dir, runtime) = runtime_for(repo_a.path());
    let cache_path = runtime.diff_stats_path();
    let lanes_dir = cache_path.parent().unwrap().to_path_buf();
    let path_a = repo_a.path_str().to_owned();
    let path_b = repo_b.path_str().to_owned();
    let both = vec![path_a.clone(), path_b.clone()];
    let mut state = GitRefreshState::default();

    let t1 = BACKLOG_NOW_MS;
    let seed = refresh_diff_stats(
        &cache_path,
        &runtime,
        &both,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t1,
        RefreshPass::OneShot,
        0,
        &mut state,
    );
    assert_eq!(seed.entries[&path_a].clean, Some(true));
    assert_eq!(seed.entries[&path_b].clean, Some(true));

    repo_a.write("dirty.txt", "changed\n");
    let t2 = t1 + DIFF_STATS_IDLE_TTL.as_millis() as u64 + 1;
    {
        let _restore = ModeRestore(lanes_dir.clone(), 0o755);
        std::fs::set_permissions(&lanes_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe = lanes_dir.join(".unwritable-probe");
        if std::fs::File::create(&probe).is_ok() {
            let _ = std::fs::remove_file(&probe);
            return;
        }
        let _ = refresh_diff_stats(
            &cache_path,
            &runtime,
            &both,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t2,
            RefreshPass::Host,
            0,
            &mut state,
        );
    }

    let after_fail: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(after_fail.entries[&path_a].clean, Some(true));
    assert_eq!(after_fail.entries[&path_a].refreshed_at_ms, t1);

    repo_b.write("other.txt", "sibling change\n");
    let t3 = t2 + 1_000;
    let _ = refresh_diff_stats(
        &cache_path,
        &runtime,
        &both,
        &BTreeSet::from([path_b.clone()]),
        &BTreeMap::new(),
        &BTreeSet::new(),
        t3,
        RefreshPass::Host,
        crate::sidebar::meter::TICK_SPAWN_BUDGET,
        &mut state,
    );
    let after_sibling: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(after_sibling.entries[&path_b].clean, Some(false));
    assert_eq!(
        after_sibling.entries[&path_a].refreshed_at_ms, t1,
        "a sibling write must not persist an uncommitted stamp from a failed write"
    );

    let t4 = t3 + 1_000;
    let (retry, retry_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            &both,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t4,
            RefreshPass::Host,
            0,
            &mut state,
        )
    });
    assert!(
        retry_spawns > 0,
        "after a failed write, the next pass must re-probe without waiting for the tier TTL"
    );
    assert_eq!(retry.entries[&path_a].clean, Some(false));
    let recovered: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(recovered.entries[&path_a].clean, Some(false));
    assert_eq!(recovered.entries[&path_a].refreshed_at_ms, t4);

    let t5 = t4
        + DIFF_STATS_STAMP_FLUSH_TTL.as_millis() as u64
        + DIFF_STATS_IDLE_TTL.as_millis() as u64
        + 1;
    {
        let _restore = ModeRestore(lanes_dir.clone(), 0o755);
        std::fs::set_permissions(&lanes_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let _ = refresh_diff_stats(
            &cache_path,
            &runtime,
            &both,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t5,
            RefreshPass::Host,
            0,
            &mut state,
        );
    }
    let after_flush_fail: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(after_flush_fail.entries[&path_a].refreshed_at_ms, t4);

    let t6 = t5 + 1_000;
    let (_, flush_retry_spawns) = spawns_during(|| {
        refresh_diff_stats(
            &cache_path,
            &runtime,
            &both,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
            t6,
            RefreshPass::Host,
            0,
            &mut state,
        )
    });
    assert!(
        flush_retry_spawns > 0,
        "after a failed stamp flush write, the next pass must re-probe and flush"
    );
    let flushed: DiffStatsCache = atomic::read_json_cache(&cache_path);
    assert_eq!(flushed.entries[&path_a].refreshed_at_ms, t6);
}
