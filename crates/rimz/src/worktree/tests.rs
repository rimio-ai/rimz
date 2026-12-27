use jiff::Timestamp;

use crate::agents::attribution::slot_groups;

use super::*;

#[test]
fn checkout_discovery_requires_head_and_skips_stray_metadata() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    let nested = repo.join("nested");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(nested.join(".git")).unwrap();
    assert_eq!(
        git_admin_dir_from_checkout_metadata(&nested).unwrap(),
        Some(nested.join(".git"))
    );
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    assert_eq!(discover_checkout(&nested).unwrap(), Some(repo.clone()));
    std::fs::remove_file(repo.join(".git/HEAD")).unwrap();
    assert_eq!(discover_checkout(&nested).unwrap(), None);
    std::fs::remove_dir(nested.join(".git")).unwrap();
    for contents in ["", "not a gitdir", "gitdir: missing", "gitdir: ../.git"] {
        std::fs::write(nested.join(".git"), contents).unwrap();
        assert_eq!(discover_checkout(&nested).unwrap(), None, "{contents}");
    }
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    assert_eq!(discover_checkout(&nested).unwrap(), Some(nested.clone()));
    let cwd = nested.join("deep");
    std::fs::create_dir(&cwd).unwrap();
    assert_eq!(discover_checkout(&cwd).unwrap(), Some(nested));
}

#[test]
fn checkout_discovery_refuses_unreadable_git_file() {
    let root = tempfile::tempdir().unwrap();
    let dot_git = root.path().join(".git");
    std::os::unix::fs::symlink(".git", &dot_git).unwrap();
    let error = discover_checkout(root.path()).unwrap_err();
    assert_eq!(error.path, dot_git);
    assert_eq!(error.source.raw_os_error(), Some(nix::libc::ELOOP));
}

#[test]
fn rebase_branch_reads_merge_and_apply_state_and_rejects_non_branch_or_unreadable_files() {
    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    let merge = tempfile::tempdir().unwrap();
    write(
        &merge.path().join("rebase-merge/head-name"),
        "refs/heads/feat/rebase-pr\n",
    );
    assert_eq!(
        rebase_branch(merge.path()).unwrap().as_deref(),
        Some("feat/rebase-pr")
    );

    let apply = tempfile::tempdir().unwrap();
    write(
        &apply.path().join("rebase-apply/head-name"),
        "refs/heads/apply-branch\n",
    );
    assert_eq!(
        rebase_branch(apply.path()).unwrap().as_deref(),
        Some("apply-branch")
    );

    let wt_root = tempfile::tempdir().unwrap();
    let repo = wt_root.path().join("repo/.git");
    let worktree = wt_root.path().join("repo/wt");
    let linked = repo.join("worktrees/wt");
    std::fs::create_dir_all(&worktree).unwrap();
    write(&worktree.join(".git"), "gitdir: ../.git/worktrees/wt\n");
    write(
        &linked.join("rebase-merge/head-name"),
        "refs/heads/wt-rebase\n",
    );
    let git_dir = git_admin_dir_from_checkout_metadata(&worktree)
        .unwrap()
        .unwrap();
    assert_eq!(
        rebase_branch(&git_dir).unwrap().as_deref(),
        Some("wt-rebase")
    );

    let detached = tempfile::tempdir().unwrap();
    write(
        &detached.path().join("rebase-merge/head-name"),
        "detached HEAD\n",
    );
    write(
        &detached.path().join("rebase-apply/head-name"),
        "refs/heads/stale\n",
    );
    assert_eq!(rebase_branch(detached.path()).unwrap(), None);

    for (rel, content) in [
        ("rebase-merge/head-name", "refs/heads/\n"),
        ("rebase-merge/head-name", "refs/heads/bad\x07name\n"),
        ("rebase-merge/head-name", "refs/tags/v1\n"),
        ("rebase-apply/applying", ""),
    ] {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(rel), content);
        assert_eq!(
            rebase_branch(dir.path()).unwrap(),
            None,
            "{rel}:{content:?}"
        );
    }

    let unreadable = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(unreadable.path().join("rebase-merge/head-name")).unwrap();
    assert!(rebase_branch(unreadable.path()).is_err());

    let custom = tempfile::tempdir().unwrap();
    let first = custom.path().join("first");
    let second = custom.path().join("second");
    write(&second.join("head-name"), "refs/heads/from-second\n");
    assert_eq!(
        rebase_branch_from_dirs(&[first.as_path(), second.as_path()])
            .unwrap()
            .as_deref(),
        Some("from-second")
    );
}

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).expect("test timestamp")
}

fn lifetime_agent(path: &Path, id: &str, registered: i64) -> AgentState {
    std::fs::create_dir_all(path).expect("create lane");
    let mut record = agent(
        id,
        Some(path.to_str().expect("UTF-8 lane path")),
        None,
        at(registered),
    );
    record.registered_at = Some(at(registered));
    record
}

fn mark_lane(path: &Path, created_at: Timestamp) {
    let git_dir = path.join(".git");
    std::fs::create_dir_all(&git_dir).expect("create git metadata");
    let marker = WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 1,
        name: "lane".to_owned(),
        branch: "feature".to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr: None,
        base_ref: "main".to_owned(),
        repo_root: path.to_owned(),
        worktree_path: path.to_owned(),
        created_at,
        pr_head: None,
    };
    std::fs::write(
        git_dir.join("rimz-worktree.json"),
        serde_json::to_vec(&marker).expect("serialize marker"),
    )
    .expect("write marker");
}

#[test]
fn lane_lifetimes_resolve_managed_checkouts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let checkout = dir.path().join("checkout");
    mark_lane(&checkout, at(20));
    let linked = dir.path().join("linked");
    std::fs::create_dir(&linked).expect("create linked checkout");
    std::fs::write(linked.join(".git"), "gitdir: ../checkout/.git\n").expect("write gitfile");

    for path in [&checkout, &linked] {
        let agents = [
            lifetime_agent(path, "old", 19),
            lifetime_agent(path, "boundary", 20),
            lifetime_agent(path, "new", 21),
        ];
        let refs = agents.iter().collect::<Vec<_>>();
        let lifetimes = lane_lifetimes(agents.iter());
        let groups = slot_groups(&refs, &lifetimes);
        let admitted = groups
            .iter()
            .flatten()
            .map(|record| &record.agent_id)
            .collect::<Vec<_>>();

        assert_eq!(admitted.len(), 2);
        assert!(!admitted.contains(&&agents[0].agent_id));
        assert!(admitted.contains(&&agents[1].agent_id));
        assert!(admitted.contains(&&agents[2].agent_id));
        assert_eq!(lifetimes.common_since(&refs), Some(at(20)));
    }
}

#[test]
fn lane_lifetimes_keep_unmarked_paths_unbounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let checkout = dir.path().join("checkout");
    mark_lane(&checkout, at(20));
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(plain.join(".git")).expect("create plain git directory");
    let linked = dir.path().join("linked");
    std::fs::create_dir(&linked).expect("create linked checkout");
    std::fs::create_dir(dir.path().join("admin")).expect("create linked metadata");
    std::fs::write(linked.join(".git"), "gitdir: ../admin\n").expect("write gitfile");
    let mut agents = [
        lifetime_agent(&plain, "plain", 1),
        lifetime_agent(&linked, "linked", 1),
        lifetime_agent(&checkout.join("src"), "subdirectory", 1),
        lifetime_agent(&checkout, "unstamped", 1),
    ];
    agents[3].worktree_path = None;
    let lifetimes = lane_lifetimes(agents.iter());
    for registered_at in [Some(at(1)), None] {
        for record in &mut agents {
            record.registered_at = registered_at;
        }
        let refs = agents.iter().collect::<Vec<_>>();
        let groups = slot_groups(&refs, &lifetimes);
        assert_eq!(groups.len(), 4);
        for group in groups {
            assert_eq!(group.len(), 1);
            assert_eq!(lifetimes.common_since(&group), None);
        }
    }
}

#[test]
fn lane_lifetimes_exclude_removed_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("lane");
    mark_lane(&path, at(20));
    let record = lifetime_agent(&path, "current", 21);
    let lifetimes = lane_lifetimes([&record]);
    assert_eq!(slot_groups(&[&record], &lifetimes).len(), 1);
    assert_eq!(lifetimes.common_since(&[&record]), Some(at(20)));
    std::fs::remove_dir_all(&path).expect("remove checkout");
    let lifetimes = lane_lifetimes([&record]);

    assert!(slot_groups(&[&record], &lifetimes).is_empty());
    assert_eq!(lifetimes.common_since(&[&record]), None);
}

#[test]
fn lane_lifetimes_record_unreadable_markers_without_failing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = dir.path().join("a-unreadable");
    let second = dir.path().join("z-unreadable");
    let good = dir.path().join("good");
    for path in [&first, &second] {
        mark_lane(path, at(20));
        std::fs::write(path.join(".git/rimz-worktree.json"), "{").expect("write malformed marker");
    }
    mark_lane(&good, at(20));
    let agents = [
        lifetime_agent(&second, "second", 21),
        lifetime_agent(&first, "first", 21),
        lifetime_agent(&second, "second-resumed", 22),
        lifetime_agent(&good, "current", 21),
        lifetime_agent(&good, "old", 19),
    ];

    let lifetimes = lane_lifetimes(agents.iter());
    let refs = agents.iter().collect::<Vec<_>>();
    let groups = slot_groups(&refs, &lifetimes);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].len(), 1);
    assert_eq!(groups[0][0].agent_id, agents[3].agent_id);
    assert_eq!(lifetimes.common_since(&[&agents[3]]), Some(at(20)));
    let reason = read_marker_from_checkout_metadata(&first)
        .expect_err("malformed marker")
        .to_string();
    assert_eq!(
        lifetimes.unreadable().collect::<Vec<_>>(),
        [
            (first.as_path(), reason.as_str()),
            (second.as_path(), reason.as_str())
        ]
    );
}

fn workspace(root_class: RootClass) -> ResolvedWorkspace {
    let project_root = PathBuf::from("/code/query-engine");
    ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(&project_root),
        project_root: project_root.clone(),
        cwd_project_root: (root_class == RootClass::Repo).then(|| project_root.clone()),
        root_class,
        worktree_root: project_root,
        worktree_branch: None,
        session_name: "rimz-query-engine".to_owned(),
        mux_hint: None,
    }
}

#[test]
fn launch_checkout_without_flags_keeps_current_worktree() {
    let workspace = workspace(RootClass::Directory);

    let checkout = resolve_launch_checkout(
        &workspace,
        &WorktreeConfig::default(),
        None,
        None,
        LaunchBase::Configured,
    )
    .expect("current checkout");

    assert_eq!(checkout.cwd, workspace.worktree_root);
    assert_eq!(checkout.branch, None);
    assert_eq!(checkout.repo_root, None);
    assert_eq!(checkout.worktree_name, None);
    assert_eq!(checkout.generated_name(), None);
    assert!(!checkout.owns_checkout_lifecycle());
}

#[test]
fn launch_checkout_cwd_override_is_user_owned() {
    let workspace = workspace(RootClass::Directory);
    let directory = tempfile::tempdir().unwrap();
    let checkout = resolve_launch_checkout(
        &workspace,
        &WorktreeConfig::default(),
        None,
        Some(directory.path()),
        LaunchBase::Configured,
    )
    .unwrap();
    assert_eq!(checkout.cwd, directory.path());
    assert!(!checkout.owns_checkout_lifecycle());
    assert_eq!(checkout.worktree_name, None);
}

#[test]
fn removal_retirement_returns_both_independent_results() {
    let state = tempfile::tempdir().expect("state");
    let runtime = tempfile::tempdir().expect("runtime");
    let workspace_id = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let paths = crate::StatePaths::under(workspace_id.clone(), state.path()).expect("paths");
    let runtime = crate::RuntimePaths::under(workspace_id, runtime.path()).expect("runtime");
    let store = crate::Store::open(paths, runtime).expect("store");
    let removed = RemovalOutcome {
        repo_root: PathBuf::from("/repo"),
        from_pr: None,
        worktree_name: "demo".to_owned(),
        branch: "demo".to_owned(),
        removed_path: PathBuf::from("/repo-worktrees/demo"),
        branch_deletion: BranchDeletion::Deleted,
        branch_tip: None,
        target: None,
    };

    let retirement = retire_removal(&store, &removed, "rimz-test");

    assert_eq!(retirement.session_retirement.expect("sessions"), 0);
    assert_eq!(retirement.message_archival.expect("messages"), 0);
}

#[test]
fn launch_checkout_reports_non_repository_flags_exactly() {
    let workspace = workspace(RootClass::Directory);
    let config = WorktreeConfig::default();

    let worktree = resolve_launch_checkout(
        &workspace,
        &config,
        Some("demo"),
        None,
        LaunchBase::Configured,
    )
    .expect_err("worktree needs repo");
    assert_eq!(
        worktree.to_string(),
        "--worktree requires a git repository-backed room"
    );
}

#[test]
fn launch_checkout_creates_from_the_current_repo_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let room_repo = init_test_repo(&dir.path().join("room"));
    let cwd_repo = init_test_repo(&dir.path().join("current"));
    let mut workspace = workspace(RootClass::Repo);
    workspace.project_root = room_repo;
    workspace.cwd_project_root = Some(cwd_repo.clone());

    let checkout = resolve_launch_checkout(
        &workspace,
        &WorktreeConfig::default(),
        Some("cross-root"),
        None,
        LaunchBase::Configured,
    )
    .expect("create from current repo");

    assert_eq!(
        checkout.cwd,
        worktree_path(&cwd_repo, &WorktreeConfig::default(), "cross-root").expect("path")
    );
    assert!(checkout.cwd.exists());
    assert_eq!(checkout.branch.as_deref(), Some("cross-root"));
    assert_eq!(checkout.repo_root.as_ref(), Some(&cwd_repo));
    assert!(
        !worktree_path(
            &workspace.project_root,
            &WorktreeConfig::default(),
            "cross-root"
        )
        .expect("room path")
        .exists()
    );
}

#[test]
fn launch_checkout_reports_actual_branch_not_directory_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let mut workspace = workspace(RootClass::Repo);
    workspace.project_root = repo.clone();
    workspace.cwd_project_root = Some(repo.clone());
    workspace.worktree_root = repo.clone();
    workspace.worktree_branch = Some("stale-branch".to_owned());
    let checkout = resolve_launch_checkout(
        &workspace,
        &config,
        Some("directory-name"),
        None,
        LaunchBase::Configured,
    )
    .expect("managed checkout");
    git_run(&checkout.cwd, ["checkout", "-b", "actual-branch"]).expect("change branch");

    let selected = resolve_launch_checkout(
        &workspace,
        &config,
        Some("directory-name"),
        None,
        LaunchBase::Configured,
    )
    .expect("existing managed checkout");
    assert_eq!(selected.branch.as_deref(), Some("actual-branch"));
    assert_eq!(selected.worktree_name.as_deref(), Some("directory-name"));

    workspace.worktree_root = checkout.cwd.clone();
    let current = resolve_launch_checkout(&workspace, &config, None, None, LaunchBase::Configured)
        .expect("current checkout");
    assert_eq!(current.branch.as_deref(), Some("actual-branch"));

    let unmanaged_path = worktree_path(&repo, &config, "user-checkout").expect("path");
    git_run(
        &repo,
        [
            "worktree",
            "add",
            "-b",
            "user-branch",
            unmanaged_path.to_str().unwrap(),
        ],
    )
    .expect("user checkout");
    let unmanaged = resolve_unmanaged_launch_checkout(&workspace, &config, "user-checkout")
        .expect("select user checkout");
    assert_eq!(unmanaged.branch.as_deref(), Some("user-branch"));

    git_run(&checkout.cwd, ["checkout", "--detach"]).expect("detach managed checkout");
    let detached = resolve_launch_checkout(
        &workspace,
        &config,
        Some("directory-name"),
        None,
        LaunchBase::Configured,
    )
    .expect("detached managed checkout");
    assert_eq!(detached.branch, None);
    let current = resolve_launch_checkout(&workspace, &config, None, None, LaunchBase::Configured)
        .expect("detached current");
    assert_eq!(current.branch, None);

    git_run(&unmanaged_path, ["checkout", "--detach"]).expect("detach user checkout");
    let unmanaged = resolve_unmanaged_launch_checkout(&workspace, &config, "user-checkout")
        .expect("detached user checkout");
    assert_eq!(unmanaged.branch, None);
}

#[test]
fn launch_checkout_falls_back_to_the_room_repo_without_a_current_repo() {
    let dir = tempfile::tempdir().expect("tempdir");
    let room_repo = init_test_repo(dir.path());
    let mut workspace = workspace(RootClass::Repo);
    workspace.project_root = room_repo.clone();
    workspace.cwd_project_root = None;

    let checkout = resolve_launch_checkout(
        &workspace,
        &WorktreeConfig::default(),
        Some("room-root"),
        None,
        LaunchBase::Configured,
    )
    .expect("create from room repo");

    assert_eq!(
        checkout.cwd,
        worktree_path(&room_repo, &WorktreeConfig::default(), "room-root").expect("path")
    );
    assert_eq!(checkout.repo_root, Some(room_repo));
}

#[test]
fn generated_launch_name_is_exposed_only_for_bare_checkout() {
    let generated = LaunchCheckout {
        stale_base: None,
        trunk_fetch: None,
        created: None,
        cwd: PathBuf::from("/code/query-engine-worktrees/swift-orbit"),
        branch: Some("swift-orbit".to_owned()),
        repo_root: Some(PathBuf::from("/code/query-engine")),
        worktree_name: Some("swift-orbit".to_owned()),
        generated_name: true,
        owns_checkout_lifecycle: true,
    };
    let named = LaunchCheckout {
        generated_name: false,
        ..generated.clone()
    };

    assert_eq!(generated.generated_name(), Some("swift-orbit"));
    assert_eq!(named.generated_name(), None);
    assert!(generated.owns_checkout_lifecycle());
    assert!(named.owns_checkout_lifecycle());
}

#[test]
fn template_expands_relative_to_repo_root() {
    let config = WorktreeConfig::default();
    assert_eq!(
        worktree_parent(Path::new("/code/query-engine"), &config).expect("parent"),
        PathBuf::from("/code/query-engine/../query-engine-worktrees")
    );
}

#[test]
fn auto_name_is_deterministic_and_retries_with_suffix() {
    let seed = Uuid::parse_str("01890f3c-0000-7000-8000-000000000001").expect("uuid");
    assert_eq!(auto_name_from_uuid(seed, 0), auto_name_from_uuid(seed, 0));
    assert!(auto_name_from_uuid(seed, 1).ends_with("-1"));
}

#[test]
fn requested_name_maps_branch_style_spelling_to_dashed_worktree_name() {
    assert_eq!(
        parse_requested_name("feat/great").unwrap(),
        RequestedName {
            name: "feat-great".to_owned(),
            branch: Some("feat/great".to_owned()),
        }
    );
    assert_eq!(
        parse_requested_name("feat-great").unwrap(),
        RequestedName {
            name: "feat-great".to_owned(),
            branch: None,
        }
    );
}

#[test]
fn requested_name_rejects_empty_segments_and_bad_chars() {
    for raw in ["", "feat/", "/feat", "feat//great", "feat/great.work"] {
        assert!(
            matches!(
                parse_requested_name(raw),
                Err(WorktreeErr::InvalidName(name)) if name == raw
            ),
            "{raw} should be invalid"
        );
    }
}

#[test]
fn a_new_worktree_named_root_is_refused_and_main_is_accepted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    git_run(&repo, ["branch", "-m", "develop"]).expect("rename trunk branch");
    let config = test_worktree_config(dir.path());

    let err = create(
        &repo,
        &config,
        Some("root"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect_err("root is trunk's lane");
    assert_eq!(
        err.to_string(),
        "`root` is the project checkout's lane; pick another worktree name"
    );
    assert!(matches!(
        resolve_fresh_worktree(&repo, &config, None, Some("root")),
        Err(WorktreeErr::TrunkName)
    ));
    assert!(!worktree_path(&repo, &config, "root").unwrap().exists());

    assert!(admit_fresh_name("main").is_ok());
    assert!(resolve_fresh_worktree(&repo, &config, None, Some("main")).is_ok());
    let created = create(
        &repo,
        &config,
        Some("main"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("main is an ordinary worktree name");
    assert_eq!(created.marker.name, "main");
    assert!(worktree_path(&repo, &config, "main").unwrap().exists());
}

#[test]
fn merge_branch_mismatch_error_quotes_both_branch_names() {
    let error = WorktreeErr::MergeBranchMismatch {
        name: "demo".to_owned(),
        expected: "demo".to_owned(),
        actual: "detached HEAD".to_owned(),
    };

    assert_eq!(
        error.to_string(),
        "cannot merge worktree `demo`: expected branch `demo`, found `detached HEAD`"
    );
}

#[test]
fn explicit_branch_wins_over_branch_style_spelling() {
    assert_eq!(
        resolve_branch(Some("other"), Some("feat/great"), "feat-great").unwrap(),
        "other"
    );
    assert_eq!(
        resolve_branch(None, Some("feat/great"), "feat-great").unwrap(),
        "feat/great"
    );
    assert_eq!(
        resolve_branch(None, None, "feat-great").unwrap(),
        "feat-great"
    );
}

#[test]
fn landed_verdict_and_status_constructors() {
    assert_eq!(
        WorktreeStatus::default(),
        WorktreeStatus {
            changed_files: 0,
            landed: LandedVerdict::Landed,
            ..WorktreeStatus::default()
        }
    );
    assert_eq!(
        WorktreeStatus::unknown(),
        WorktreeStatus {
            changed_files: 0,
            landed: LandedVerdict::Unknown,
            ..WorktreeStatus::default()
        }
    );
}

#[test]
fn loop_pins_hold_containing_tree_and_deduplicate_names() {
    let mut protections = ProtectionSet::default();
    protections.insert_loop_task("nightly", Path::new("/trees/demo/subdir/../src"));
    protections.insert_loop_task("nightly", Path::new("/trees/demo"));
    protections.insert_loop_task("outside", Path::new("/trees/other"));
    let holders = protections.holders(Path::new("/trees/demo"));
    assert_eq!(holders.loop_tasks, ["nightly"]);
    assert!(!holders.is_empty());
    assert_eq!(
        WorktreeState {
            status: WorktreeStatus::default(),
            holders
        }
        .keep_reasons(),
        [KeepReason::InUse]
    );
    assert!(protections.holders(Path::new("/trees/dem")).is_empty());
}

#[test]
fn team_pins_hold_containing_tree_and_deduplicate_names() {
    let mut protections = ProtectionSet::default();
    protections.insert_team("forge", Path::new("/trees/demo/subdir/../src"));
    protections.insert_team("forge", Path::new("/trees/demo"));
    protections.insert_team("outside", Path::new("/trees/other"));
    let holders = protections.holders(Path::new("/trees/demo"));
    assert_eq!(holders.teams, ["forge"]);
    assert!(!holders.is_empty());
    assert_eq!(
        WorktreeState {
            status: WorktreeStatus::default(),
            holders
        }
        .keep_reasons(),
        [KeepReason::InUse]
    );
    assert!(protections.holders(Path::new("/trees/dem")).is_empty());
}

#[test]
fn holders_render_loop_tasks_after_agents_and_panes() {
    let holders = Holders {
        agents: vec!["@coder".into()],
        panes: 1,
        loop_tasks: vec!["nightly".into()],
        teams: vec!["forge".into()],
        workflow_runs: vec![WorkflowRunHolder {
            id: WorkflowRunId::new(),
        }],
        ..Holders::default()
    };
    assert_eq!(
        holders.to_string(),
        format!(
            "@coder, an open pane, loop task nightly, team forge, workflow run {}",
            holders.workflow_runs[0].id
        )
    );
    assert_eq!(
        serde_json::to_value(Holders::default()).unwrap()["loop_tasks"],
        serde_json::json!([])
    );
    assert_eq!(
        serde_json::to_value(&holders).unwrap()["teams"],
        serde_json::json!(["forge"])
    );
    assert_eq!(
        serde_json::to_value(Holders::default()).unwrap()["teams"],
        serde_json::json!([])
    );
}

#[test]
fn workflow_run_pins_hold_containing_trees_and_deduplicate_ids() {
    let mut protections = ProtectionSet::default();
    let id = WorkflowRunId::new();
    protections.insert_workflow_run(&id, Path::new("/trees/demo/src/../src"));
    protections.insert_workflow_run(&id, Path::new("/trees/demo"));
    protections.insert_workflow_run(&WorkflowRunId::new(), Path::new("/trees/other"));
    let holders = protections.holders(Path::new("/trees/demo"));
    assert_eq!(
        holders.workflow_runs,
        [WorkflowRunHolder { id: id.clone() }]
    );
    assert!(!holders.is_empty());
    assert_eq!(holders.to_string(), format!("workflow run {id}"));
    assert!(protections.holders(Path::new("/trees/dem")).is_empty());
    let json = serde_json::to_string(&holders).unwrap();
    assert!(json.find("\"teams\"").unwrap() < json.find("\"workflow_runs\"").unwrap());
    assert_eq!(
        serde_json::to_value(&holders).unwrap()["workflow_runs"],
        serde_json::json!([{"id":id}])
    );
    assert_eq!(
        serde_json::to_value(Holders::default()).unwrap()["workflow_runs"],
        serde_json::json!([])
    );
}

#[test]
fn every_pin_matches_a_candidate_through_its_symlinked_parent() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    let alias = dir.path().join("alias");
    let tree = real.join("tree");
    std::fs::create_dir_all(tree.join("src")).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let mut protections = ProtectionSet::default();
    protections.insert(Some(&tree.join("src")), Holder::Agent("@coder".into()));
    protections.insert(Some(&tree), Holder::Pane("tmux:%1".parse().unwrap()));
    protections.insert_loop_task("nightly", &tree);
    protections.insert_team("forge", &tree);
    protections.insert_workflow_run(&WorkflowRunId::new(), &tree);
    let holders = protections.holders(&alias.join("tree"));
    assert_eq!(
        (
            holders.agents.len(),
            holders.panes,
            holders.loop_tasks.len(),
            holders.teams.len(),
            holders.workflow_runs.len()
        ),
        (1, 1, 1, 1, 1)
    );
    protections.insert_loop_task("future", &alias.join("missing/src"));
    assert_eq!(
        protections.holders(&alias.join("missing")).loop_tasks,
        ["future"]
    );
}

#[test]
fn keep_reasons_are_complete_and_ordered() {
    let mut state = WorktreeState {
        status: WorktreeStatus {
            changed_files: 1,
            landed: LandedVerdict::Unlanded,
            ..WorktreeStatus::default()
        },
        holders: Holders {
            agents: vec!["@coder".to_owned()],
            panes: 1,
            ..Holders::default()
        },
    };
    assert_eq!(
        state.keep_reasons(),
        [KeepReason::InUse, KeepReason::Dirty, KeepReason::Unlanded]
    );
    assert!(!state.removable());
    state.status = WorktreeStatus::unknown();
    assert_eq!(
        state.keep_reasons(),
        [KeepReason::InUse, KeepReason::Unknown]
    );
    state.status = WorktreeStatus::default();
    state.holders = Holders::default();
    assert!(state.removable());
}

#[test]
fn dirty_is_derived_from_changed_files() {
    let mut status = WorktreeStatus::default();
    assert!(!status.dirty());
    status.changed_files = 3;
    assert!(status.dirty());
}

#[test]
fn holders_share_occupancy_and_do_not_double_count_bound_panes() {
    let candidate = Path::new("/repo-worktrees/demo");
    let pane = PaneProtectionFact {
        pane_id: PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
        cwd: Some(candidate.join("src")),
        sidebar: false,
    };
    let mut agent = AgentProtectionFact {
        handle: "@coder#demo".to_owned(),
        pane_id: Some(pane.pane_id.clone()),
        liveness: AgentLiveness::Unknown,
        stored_path: Some(candidate.to_path_buf()),
        process_cwd: Some(candidate.join("src")),
    };
    for occupancy in [Occupancy::Unproven, Occupancy::ProvenLive] {
        let holders = ProtectionSet::from_facts(
            std::slice::from_ref(&pane),
            std::slice::from_ref(&agent),
            None,
            occupancy,
        )
        .holders(candidate);
        assert_eq!(
            holders,
            if occupancy == Occupancy::Unproven {
                Holders {
                    agents: vec!["@coder#demo".to_owned()],
                    panes: 0,
                    ..Holders::default()
                }
            } else {
                Holders {
                    agents: vec![],
                    panes: 1,
                    ..Holders::default()
                }
            }
        );
    }
    agent.liveness = AgentLiveness::Live { pid: 7 };
    assert_eq!(
        ProtectionSet::from_facts(
            std::slice::from_ref(&pane),
            std::slice::from_ref(&agent),
            None,
            Occupancy::ProvenLive
        )
        .holders(candidate),
        Holders {
            agents: vec!["@coder#demo".to_owned()],
            panes: 0,
            ..Holders::default()
        }
    );
    assert!(
        ProtectionSet::from_facts(
            std::slice::from_ref(&pane),
            std::slice::from_ref(&agent),
            Some(&pane.pane_id),
            Occupancy::Unproven
        )
        .holders(candidate)
        .is_empty()
    );
    agent.liveness = AgentLiveness::Dead;
    assert!(
        ProtectionSet::from_facts(&[], &[agent], None, Occupancy::Unproven)
            .holders(candidate)
            .is_empty()
    );
}

#[test]
fn a_live_agent_protects_the_checkout_it_registered_from_not_its_lanes_home() {
    let mut moved = agent("moved", Some("/repo-worktrees/demo"), None, at(1));
    moved.lane = Some(crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo"));
    moved.runtime_owner = Some(crate::store::runtime::current_process_owner(
        crate::RuntimeOwnerKind::Agent,
        "moved",
    ));
    let protection = protection_set_from_runtime(&[], &[moved], None, Occupancy::Unproven);
    assert!(protection.protects(Path::new("/repo-worktrees/demo")));
    assert!(!protection.protects(Path::new("/repo")));
}

#[test]
fn holders_keep_channel_scoped_agents_distinct() {
    let mut agents = [
        agent("one", Some("/repo-worktrees/demo/one"), None, at(1)),
        agent("two", Some("/repo-worktrees/demo/two"), None, at(1)),
    ];
    for agent in &mut agents {
        agent.name = Some("coder".to_owned());
        agent.name_explicit = true;
        crate::testkit::set_own_lane(agent);
    }
    let holders = protection_set_from_runtime(&[], &agents, None, Occupancy::Unproven)
        .holders(Path::new("/repo-worktrees/demo"));
    assert_eq!(holders.agents, ["@coder#one", "@coder#two"]);
    assert_eq!(holders.to_string(), "@coder#one, @coder#two");
}

#[test]
fn holder_prose_names_an_agent_beside_its_handle_and_json_stays_bare() {
    let mut coder = agent("one", Some("/repo-worktrees/demo"), None, at(1));
    coder.role = Some("coder".to_owned());
    coder.name = Some("round-binder".to_owned());
    let holders = protection_set_from_runtime(&[], &[coder], None, Occupancy::Unproven)
        .holders(Path::new("/repo-worktrees/demo"));
    let handle = holders.agents[0].clone();
    assert!(handle.starts_with("@coder"), "{handle}");
    assert_eq!(holders.to_string(), format!("{handle} (@round-binder)"));
    assert_eq!(
        serde_json::to_value(&holders).unwrap()["agents"],
        serde_json::json!([handle])
    );
}

#[test]
fn holders_count_own_panes_only_when_not_exempt() {
    let pane = PaneProtectionFact {
        pane_id: PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
        cwd: Some(PathBuf::from("/repo-worktrees/demo/src")),
        sidebar: false,
    };
    let candidate = Path::new("/repo-worktrees/demo");
    assert_eq!(
        ProtectionSet::from_facts(std::slice::from_ref(&pane), &[], None, Occupancy::Unproven)
            .holders(candidate)
            .panes,
        1
    );
    assert!(
        ProtectionSet::from_facts(
            std::slice::from_ref(&pane),
            &[],
            Some(&pane.pane_id),
            Occupancy::Unproven
        )
        .holders(candidate)
        .is_empty()
    );
}

pub(super) fn object_files(cwd: &Path) -> HashSet<PathBuf> {
    let objects = git_stdout(
        cwd,
        [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )
    .unwrap();
    std::fs::read_dir(objects)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().len() == 2 || entry.file_name() == "pack")
        .flat_map(|entry| std::fs::read_dir(entry.path()).unwrap())
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| entry.path())
        .collect()
}

fn commit_merge_file(repo: &Path, name: &str, contents: &str) {
    std::fs::write(repo.join(name), contents).unwrap();
    git_run(repo, ["add", name]).unwrap();
    git_run(repo, ["commit", "-m", name]).unwrap();
}

fn merge_test_worktree(parent: &Path, contents: &str) -> (PathBuf, PathBuf) {
    let repo = init_test_repo(&parent.join("with:colon"));
    commit_merge_file(&repo, "f.txt", contents);
    let worktree = parent.join("linked");
    git_run(
        &repo,
        [
            "worktree",
            "add",
            "-b",
            "feature",
            worktree.to_str().unwrap(),
        ],
    )
    .unwrap();
    (repo, worktree)
}

#[test]
fn merge_tree_preserves_objects_and_cleans_scratch_after_success() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (repo, worktree) = merge_test_worktree(dir.path(), "base\n");
    commit_merge_file(&repo, "trunk.txt", "trunk\n");
    commit_merge_file(&worktree, "feature.txt", "feature\n");

    let before = object_files(&worktree);
    let merged = merge_tree_in(&worktree, "main", "HEAD", scratch.path()).unwrap();
    let after = object_files(&worktree);
    assert!(std::fs::read_dir(scratch.path()).unwrap().next().is_none());
    let plain = git_stdout(&worktree, ["merge-tree", "--write-tree", "main", "HEAD"]).unwrap();
    assert_eq!(merged, plain);
    assert_ne!(Some(&merged), tree_id(&worktree, "main").as_ref());
    assert_ne!(Some(&merged), tree_id(&worktree, "HEAD").as_ref());
    assert_eq!(before, after, "merge-tree must not add repository objects");
}

#[test]
fn merge_tree_preserves_objects_and_cleans_scratch_after_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (repo, worktree) = merge_test_worktree(dir.path(), "base\n");
    commit_merge_file(&repo, "f.txt", "trunk\n");
    commit_merge_file(&worktree, "f.txt", "feature\n");

    let before = object_files(&worktree);
    assert!(merge_tree_in(&worktree, "main", "HEAD", scratch.path()).is_err());
    assert!(std::fs::read_dir(scratch.path()).unwrap().next().is_none());
    assert_eq!(
        before,
        object_files(&worktree),
        "conflicting merge-tree must not add repository objects"
    );
}

#[test]
fn content_landed_preserves_objects_with_shifted_context() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, worktree) = merge_test_worktree(dir.path(), "l1\nl2\nl3\nl4\nl5\nl6\nl7\n");
    commit_merge_file(&worktree, "f.txt", "l1\nl2\nl3\nl4-feature\nl5\nl6\nl7\n");
    commit_merge_file(&repo, "f.txt", "l1\nl2\nl3\nl4\nl5\nl6-trunk\nl7\n");
    commit_merge_file(&repo, "f.txt", "l1\nl2\nl3\nl4-feature\nl5\nl6-trunk\nl7\n");
    assert_ne!(tree_id(&worktree, "main"), tree_id(&worktree, "HEAD"));
    assert_ne!(rev_list_count(&worktree, "main..HEAD"), Some(0));
    assert!(
        !git_stdout(
            &worktree,
            [
                "log",
                "--right-only",
                "--cherry-pick",
                "--no-merges",
                "--format=%H",
                "main...HEAD",
            ],
        )
        .unwrap()
        .is_empty()
    );

    let before = object_files(&worktree);
    assert_eq!(
        content_landed(
            &worktree,
            "main",
            "HEAD",
            rev_list_count(&worktree, "main..HEAD").unwrap(),
            None
        ),
        LandedVerdict::Landed
    );
    assert_eq!(
        before,
        object_files(&worktree),
        "merge absorption must not add repository objects"
    );
}

#[test]
fn content_landed_preserves_objects_when_the_merge_builds_a_new_tree() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, worktree) = merge_test_worktree(dir.path(), "base\n");
    commit_merge_file(&repo, "trunk.txt", "trunk\n");
    commit_merge_file(&worktree, "feature.txt", "feature\n");

    let before = object_files(&worktree);
    assert_eq!(
        content_landed(
            &worktree,
            "main",
            "HEAD",
            rev_list_count(&worktree, "main..HEAD").unwrap(),
            None
        ),
        LandedVerdict::Unlanded
    );
    assert_eq!(
        before,
        object_files(&worktree),
        "an unabsorbed merge must not add repository objects"
    );
}

#[test]
fn landed_memo_serves_oid_pairs_and_never_caches_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let oid = git_stdout(&repo, ["rev-parse", "HEAD"]).unwrap();
    let path = repo.join(".git/rimz-landed-memo.json");
    let key = format!("{oid}:{oid}");
    let seen_at_ms = crate::utils::time::unix_now_ms() - 24 * 60 * 60 * 1000;
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "entries": {key.clone(): {"landed": false, "ahead": 42, "seen_at_ms": seen_at_ms}}
        }))
        .unwrap(),
    )
    .unwrap();
    let memo = LandedMemo::load(&repo);
    assert_eq!(
        memo.proof(&repo, "main", "HEAD"),
        (LandedVerdict::Unlanded, Some(42)),
        "a hit bypasses the Git proof even when the seeded verdict is opposite"
    );
    memo.save();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["entries"][&key]["seen_at_ms"], seen_at_ms);
    assert_eq!(
        memo.proof(&repo, "missing-ref", "HEAD"),
        (LandedVerdict::Unknown, None)
    );
    git_run(&repo, ["commit", "--allow-empty", "-m", "new oid"]).unwrap();
    assert_eq!(
        memo.proof(&repo, "main", "HEAD"),
        (LandedVerdict::Landed, Some(0)),
        "a moved ref uses a new pair"
    );
    std::fs::write(&path, serde_json::to_vec(&serde_json::json!({
        "version": 1, "entries": {
            "other:pair": {"landed": true, "ahead": 0, "seen_at_ms": crate::utils::time::unix_now_ms()},
            "old:pair": {"landed": false, "ahead": 1, "seen_at_ms": 0}
        }
    })).unwrap()).unwrap();
    memo.save();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        saved["entries"].as_object().unwrap().len(),
        3,
        "Unknown adds no entry; save merges new entries and prunes old ones"
    );
    assert!(saved["entries"]["other:pair"]["landed"].as_bool().unwrap());
    assert!(saved["entries"]["old:pair"].is_null());
}

#[test]
fn landed_memo_recomputes_expired_proofs() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let oid = git_stdout(&repo, ["rev-parse", "HEAD"]).unwrap();
    let key = format!("{oid}:{oid}");
    let path = repo.join(".git/rimz-landed-memo.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "entries": {key: {"landed": false, "ahead": 42, "seen_at_ms": 0}}
        }))
        .unwrap(),
    )
    .unwrap();
    let memo = LandedMemo::load(&repo);
    assert_eq!(
        memo.proof(&repo, "main", "HEAD"),
        (LandedVerdict::Landed, Some(0)),
        "expired entries must be proven again, not renewed by a hit"
    );
}

#[test]
fn landed_memo_is_disabled_in_shallow_repositories() {
    let dir = tempfile::tempdir().unwrap();
    let source = init_test_repo(dir.path());
    git_run(&source, ["commit", "--allow-empty", "-m", "second"]).unwrap();
    let repo = dir.path().join("shallow");
    git_run(
        &source,
        [
            "clone",
            "--depth=1",
            &format!("file://{}", source.display()),
            repo.to_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(
        git_stdout(&repo, ["rev-parse", "--is-shallow-repository"]).unwrap(),
        "true"
    );
    assert_landed_memo_disabled(&repo);
}

#[test]
fn landed_memo_is_disabled_with_replace_refs() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    git_run(&repo, ["commit", "--allow-empty", "-m", "second"]).unwrap();
    git_run(&repo, ["replace", "HEAD", "HEAD~1"]).unwrap();
    assert_landed_memo_disabled(&repo);
}

fn assert_landed_memo_disabled(repo: &Path) {
    let oid = git_stdout(repo, ["rev-parse", "HEAD"]).unwrap();
    let key = format!("{oid}:{oid}");
    let path = repo.join(".git/rimz-landed-memo.json");
    let contents = serde_json::to_vec(&serde_json::json!({
        "version": 1, "entries": {key: {"landed": false, "ahead": 42, "seen_at_ms": crate::utils::time::unix_now_ms()}}
    })).unwrap();
    std::fs::write(&path, &contents).unwrap();
    let memo = LandedMemo::load(repo);
    assert_eq!(
        memo.proof(repo, "HEAD", "HEAD"),
        (LandedVerdict::Landed, Some(0))
    );
    memo.save();
    assert_eq!(std::fs::read(&path).unwrap(), contents);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        memo.proof(repo, "HEAD", "HEAD"),
        (LandedVerdict::Landed, Some(0))
    );
    memo.save();
    assert!(!path.exists(), "disabled memos must not write new files");
}

#[test]
fn landed_memo_rebuilds_missing_unreadable_and_old_version_files() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let path = repo.join(".git/rimz-landed-memo.json");
    for contents in [None, Some("{"), Some("{\"version\": 2, \"entries\": {}}")] {
        if let Some(contents) = contents {
            std::fs::write(&path, contents).unwrap();
        }
        let memo = LandedMemo::load(&repo);
        assert_eq!(
            memo.proof(&repo, "main", "HEAD"),
            (LandedVerdict::Landed, Some(0))
        );
        memo.save();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["entries"].as_object().unwrap().len(), 1);
    }
}

#[test]
fn landed_memo_proof_oids_reuses_cli_proof_without_forks_and_serves_cli_back() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, worktree) = merge_test_worktree(dir.path(), "base\n");
    commit_merge_file(&worktree, "feature.txt", "feature\n");
    let main_oid = git_stdout(&worktree, ["rev-parse", "main"]).unwrap();
    let head_oid = git_stdout(&worktree, ["rev-parse", "HEAD"]).unwrap();
    let memo_path = repo.join(".git/rimz-landed-memo.json");

    let cli = LandedMemo::load(&worktree);
    assert_eq!(
        cli.proof(&worktree, "main", "HEAD"),
        (LandedVerdict::Unlanded, Some(1))
    );
    cli.save();

    let sidebar = LandedMemo::load_bounded(&worktree, Duration::from_secs(10));
    let before = crate::proc::testkit::spawn_count();
    assert_eq!(
        sidebar.proof_oids(
            &worktree,
            &main_oid,
            &head_oid,
            1,
            Some(Duration::from_secs(10))
        ),
        LandedVerdict::Unlanded
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - before,
        0,
        "proof_oids hit must fork nothing"
    );
    std::fs::remove_file(&memo_path).unwrap();
    sidebar.save_if_dirty();
    assert!(
        !memo_path.exists(),
        "save_if_dirty must not write when no proof was added"
    );

    commit_merge_file(&worktree, "second.txt", "second\n");
    let head2_oid = git_stdout(&worktree, ["rev-parse", "HEAD"]).unwrap();
    let sidebar2 = LandedMemo::load_bounded(&worktree, Duration::from_secs(10));
    assert_eq!(
        sidebar2.proof_oids(
            &worktree,
            &main_oid,
            &head2_oid,
            2,
            Some(Duration::from_secs(10))
        ),
        LandedVerdict::Unlanded
    );
    sidebar2.save_if_dirty();
    assert!(
        memo_path.exists(),
        "save_if_dirty must persist newly proven OID pairs"
    );

    let cli2 = LandedMemo::load(&worktree);
    let before = crate::proc::testkit::spawn_count();
    assert_eq!(
        cli2.proof(&worktree, "main", "HEAD"),
        (LandedVerdict::Unlanded, Some(2))
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - before,
        1,
        "CLI proof must serve the sidebar-stored proof with only OID resolution"
    );
}

#[test]
fn bounded_content_landed_timeout_is_unknown_and_not_memoized() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, worktree) = merge_test_worktree(dir.path(), "base\n");
    commit_merge_file(&repo, "trunk.txt", "trunk\n");
    commit_merge_file(&worktree, "feature.txt", "feature\n");
    let main_oid = git_stdout(&worktree, ["rev-parse", "main"]).unwrap();
    let head_oid = git_stdout(&worktree, ["rev-parse", "HEAD"]).unwrap();
    let memo_path = repo.join(".git/rimz-landed-memo.json");

    assert_eq!(
        content_landed(&worktree, &main_oid, &head_oid, 1, Some(Duration::ZERO)),
        LandedVerdict::Unknown,
        "a zero-duration bounded ladder must return Unknown"
    );

    let memo = LandedMemo::load_bounded(&worktree, Duration::from_secs(10));
    {
        let _timeout =
            crate::proc::replay::timeout_matching(|_, args| args.iter().any(|a| a == "merge-tree"));
        assert_eq!(
            memo.proof_oids(
                &worktree,
                &main_oid,
                &head_oid,
                1,
                Some(Duration::from_secs(10))
            ),
            LandedVerdict::Unknown,
            "a timed-out merge-tree must return Unknown, never fall through to Unlanded"
        );
    }
    memo.save_if_dirty();
    assert!(
        !memo_path.exists(),
        "a timed-out proof must not be stored in the landed memo"
    );

    {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|a| a.ends_with("^{tree}"))
        });
        assert_eq!(
            content_landed(
                &worktree,
                &main_oid,
                &head_oid,
                1,
                Some(Duration::from_secs(10))
            ),
            LandedVerdict::Unknown,
            "a timed-out tree lookup must return Unknown"
        );
    }

    let disabled = {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|a| a == "--is-shallow-repository")
        });
        LandedMemo::load_bounded(&worktree, Duration::from_secs(10))
    };
    assert_eq!(
        disabled.proof_oids(
            &worktree,
            &main_oid,
            &head_oid,
            1,
            Some(Duration::from_secs(10))
        ),
        LandedVerdict::Unlanded,
        "a timed-out memo load disables persistence while still running the bounded ladder"
    );
    disabled.save_if_dirty();
    assert!(!memo_path.exists());

    assert_eq!(
        trunk_first_parent_commits(&worktree, "main", Duration::ZERO),
        None,
        "a timed-out first-parent scan must return None"
    );

    {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|a| a == "symbolic-ref")
        });
        assert!(
            resolve_trunk_bounded(&worktree, Duration::from_secs(10)).is_err(),
            "a timed-out trunk fallback probe is an error, never \"no trunk\""
        );
    }
}

#[test]
fn protection_set_normalizes_containment_and_excludes_own_and_sidebar_panes() {
    let own = PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_own");
    let panes = vec![
        PaneProtectionFact {
            pane_id: own.clone(),
            cwd: Some(PathBuf::from("/repo-worktrees/demo")),
            sidebar: false,
        },
        PaneProtectionFact {
            pane_id: PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_sidebar"),
            cwd: Some(PathBuf::from("/repo-worktrees/demo")),
            sidebar: true,
        },
        PaneProtectionFact {
            pane_id: PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_user"),
            cwd: Some(PathBuf::from("/repo/../repo-worktrees/demo/src")),
            sidebar: false,
        },
    ];
    let protections = ProtectionSet::from_facts(&panes, &[], Some(&own), Occupancy::Unproven);

    assert!(protections.protects(Path::new("/repo-worktrees/demo")));
    assert!(!protections.protects(Path::new("/repo-worktrees/other")));
    assert!(
        !ProtectionSet::from_facts(&panes[..2], &[], Some(&own), Occupancy::Unproven)
            .protects(Path::new("/repo-worktrees/demo"))
    );
}

#[test]
fn protection_set_applies_agent_liveness_rules() {
    let stored = Some(PathBuf::from("/repo-worktrees/demo"));
    let process = Some(PathBuf::from("/repo-worktrees/demo/src"));
    for (liveness, stored_path, process_cwd, expected) in [
        (AgentLiveness::Dead, stored.clone(), process.clone(), false),
        (AgentLiveness::Unknown, stored.clone(), None, true),
        (
            AgentLiveness::Live { pid: 7 },
            Some(PathBuf::from("/repo-worktrees/other")),
            process,
            true,
        ),
    ] {
        let protections = ProtectionSet::from_facts(
            &[],
            &[AgentProtectionFact {
                handle: "@coder".to_owned(),
                pane_id: None,
                liveness,
                stored_path,
                process_cwd,
            }],
            None,
            Occupancy::Unproven,
        );
        assert_eq!(
            protections.protects(Path::new("/repo-worktrees/demo")),
            expected
        );
    }
}

#[test]
fn removal_assessment_uses_in_use_dirty_landing_precedence() {
    let protections = ProtectionSet::from_facts(
        &[PaneProtectionFact {
            pane_id: PaneId::from_parts(crate::ids::MuxName::Tmux, "%1"),
            cwd: Some(PathBuf::from("/repo-worktrees/in-use/src")),
            sidebar: false,
        }],
        &[],
        None,
        Occupancy::Unproven,
    );
    let cases = [
        (
            "/repo-worktrees/in-use",
            WorktreeStatus {
                changed_files: 1,
                landed: LandedVerdict::Unlanded,
                ..WorktreeStatus::default()
            },
            vec![KeepReason::InUse, KeepReason::Dirty, KeepReason::Unlanded],
        ),
        (
            "/repo-worktrees/dirty",
            WorktreeStatus {
                changed_files: 1,
                landed: LandedVerdict::Unlanded,
                ..WorktreeStatus::default()
            },
            vec![KeepReason::Dirty, KeepReason::Unlanded],
        ),
        (
            "/repo-worktrees/unlanded",
            WorktreeStatus {
                changed_files: 0,
                landed: LandedVerdict::Unlanded,
                ..WorktreeStatus::default()
            },
            vec![KeepReason::Unlanded],
        ),
        (
            "/repo-worktrees/unknown",
            WorktreeStatus::unknown(),
            vec![KeepReason::Unknown],
        ),
        ("/repo-worktrees/clean", WorktreeStatus::default(), vec![]),
    ];
    for (path, status, expected) in cases {
        let state = WorktreeState {
            status,
            holders: protections.holders(Path::new(path)),
        };
        assert_eq!(state.keep_reasons(), expected);
    }
}

#[test]
fn sweep_partition_keeps_protected_dirty_and_unmerged_entries() {
    let entries = vec![
        sweep_entry("protected", true, LandedVerdict::Unlanded),
        sweep_entry("dirty", true, LandedVerdict::Landed),
        sweep_entry("unknown", false, LandedVerdict::Unknown),
        sweep_entry("unlanded", false, LandedVerdict::Unlanded),
        sweep_entry("clean", false, LandedVerdict::Landed),
    ];
    let protected = ProtectionSet::from_facts(
        &[PaneProtectionFact {
            pane_id: PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_protected"),
            cwd: Some(PathBuf::from("/repo-worktrees/protected/src")),
            sidebar: false,
        }],
        &[],
        None,
        Occupancy::Unproven,
    );

    let entries = entries
        .into_iter()
        .map(|(managed, status)| {
            let holders = protected.holders(&managed.path);
            InspectedWorktree {
                managed,
                state: WorktreeState { status, holders },
            }
        })
        .collect();
    let (candidates, kept) = partition_sweep_candidates(entries);

    assert_eq!(
        candidates
            .iter()
            .map(|entry| entry.managed.marker.name.as_str())
            .collect::<Vec<_>>(),
        ["clean"]
    );
    assert_eq!(
        kept.iter()
            .map(|worktree| (worktree.name.as_str(), worktree.reasons.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "protected",
                vec![KeepReason::InUse, KeepReason::Dirty, KeepReason::Unlanded]
            ),
            ("dirty", vec![KeepReason::Dirty]),
            ("unknown", vec![KeepReason::Unknown]),
            ("unlanded", vec![KeepReason::Unlanded]),
        ]
    );
}

fn sweep_entry(
    name: &str,
    dirty: bool,
    landed: LandedVerdict,
) -> (ManagedWorktree, WorktreeStatus) {
    let path = PathBuf::from(format!("/repo-worktrees/{name}"));
    (
        ManagedWorktree {
            marker: WorktreeMarker {
                loop_fire: None,
                external: None,
                version: 4,
                name: name.to_owned(),
                branch: name.to_owned(),
                base_branch: Some("main".to_owned()),
                from_pr: None,
                base_ref: "main".to_owned(),
                repo_root: PathBuf::from("/repo"),
                worktree_path: path.clone(),
                created_at: jiff::Timestamp::now(),
                pr_head: None,
            },
            path,
            branch: Some(name.to_owned()),
        },
        WorktreeStatus {
            changed_files: u32::from(dirty),
            landed,
            ..WorktreeStatus::default()
        },
    )
}

#[test]
fn parses_git_worktree_porcelain() {
    let raw = b"\
worktree /code/query-engine
HEAD abc
branch refs/heads/main

worktree /code/query-engine-worktrees/swift-otter
HEAD def
branch refs/heads/swift-otter

";
    let rows = vec![
        WorktreeRow {
            path: PathBuf::from("/code/query-engine"),
            branch: Some("main".to_owned()),
        },
        WorktreeRow {
            path: PathBuf::from("/code/query-engine-worktrees/swift-otter"),
            branch: Some("swift-otter".to_owned()),
        },
    ];
    assert_eq!(parse_worktree_list(raw, b'\n'), rows);
    let nul: Vec<u8> = raw
        .iter()
        .map(|byte| if *byte == b'\n' { 0 } else { *byte })
        .collect();
    assert_eq!(parse_worktree_list(&nul, 0), rows);
}

#[test]
fn worktree_porcelain_keeps_path_bytes_in_both_separator_modes() {
    use std::os::unix::ffi::OsStrExt;
    let odd: &[u8] = b" lead \"quoted\"\rcarriage\xfftrail ";
    let mut fields: Vec<Vec<u8>> = Vec::new();
    for path in [b"/main".as_slice(), odd] {
        fields.push([b"worktree ".as_slice(), path].concat());
        fields.push(b"HEAD abc".to_vec());
        fields.push(b"branch refs/heads/b".to_vec());
        fields.push(Vec::new());
    }
    let expected = |paths: &[&[u8]]| -> Vec<WorktreeRow> {
        paths
            .iter()
            .map(|path| WorktreeRow {
                path: PathBuf::from(OsStr::from_bytes(path)),
                branch: Some("b".to_owned()),
            })
            .collect()
    };
    for separator in [b'\n', 0] {
        let raw: Vec<u8> = fields
            .iter()
            .flat_map(|field| [&field[..], &[separator]].concat())
            .collect();
        assert_eq!(
            parse_worktree_list(&raw, separator),
            expected(&[b"/main", odd]),
            "separator {separator}"
        );
    }
    let raw = b"worktree /wt\nwith newline\0branch refs/heads/b\0\0";
    assert_eq!(
        parse_worktree_list(raw, 0),
        expected(&[b"/wt\nwith newline"])
    );
}

#[test]
fn worktree_listing_drops_z_only_on_a_usage_error() {
    use std::os::unix::process::ExitStatusExt;
    let exit = |code: i32, stdout: &[u8]| std::process::Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
    };
    let mut calls: Vec<Vec<String>> = Vec::new();
    let rows = list_worktrees_with(Path::new("/repo"), |args| {
        calls.push(args.iter().map(|arg| (*arg).to_owned()).collect());
        Ok(if args.contains(&"-z") {
            exit(129, b"")
        } else {
            exit(0, b"worktree /repo \n\n")
        })
    })
    .unwrap();
    assert_eq!(rows[0].path, PathBuf::from("/repo "));
    assert_eq!(
        calls,
        [
            vec!["worktree", "list", "--porcelain", "-z"],
            vec!["worktree", "list", "--porcelain"]
        ]
    );

    let mut calls = 0;
    let err = list_worktrees_with(Path::new("/repo"), |_| {
        calls += 1;
        Ok(exit(128, b""))
    })
    .unwrap_err();
    assert!(matches!(err, WorktreeErr::Git { args, .. } if args == "worktree list --porcelain -z"));
    assert_eq!(calls, 1);
}

#[test]
fn marker_v2_json_parses_without_base_branch() {
    let raw = r#"{
        "version": 2,
        "name": "demo",
        "branch": "demo",
        "base_ref": "0123456789abcdef0123456789abcdef01234567",
        "repo_root": "/repo",
        "worktree_path": "/repo-worktrees/demo",
        "created_at": "2026-06-10T00:00:00Z"
    }"#;

    let marker: WorktreeMarker = serde_json::from_str(raw).expect("marker");

    assert_eq!(marker.version, 2);
    assert_eq!(marker.base_branch, None);
    assert_eq!(marker.from_pr, None);
}

#[test]
fn linked_worktree_resolves_created_base_and_primary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = init_test_repo(&root);
    std::fs::create_dir(repo.join("nested")).unwrap();
    assert_eq!(linked_worktree(&repo), None);
    assert_eq!(linked_worktree(&repo.join("nested")), None);
    assert_eq!(linked_worktree(&root), None);
    let created = create(
        &repo,
        &test_worktree_config(&root),
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let mut marker = created.marker;
    marker.repo_root = root.join("not-the-primary");
    write_marker(&marker.worktree_path, &marker).unwrap();
    let nested = marker.worktree_path.join("nested/deeper");
    std::fs::create_dir_all(&nested).unwrap();
    for cwd in [&marker.worktree_path, &nested] {
        assert_eq!(
            linked_worktree(cwd),
            Some(LinkedWorktree {
                base_branch: Some("main".to_owned()),
                primary: repo.clone(),
            })
        );
    }
}

#[test]
fn linked_worktree_handles_legacy_and_missing_markers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = init_test_repo(&root);
    let worktree = root.join("demo");
    git_run(
        &repo,
        ["worktree", "add", "-b", "demo", worktree.to_str().unwrap()],
    )
    .unwrap();
    let expected = Some(LinkedWorktree {
        base_branch: None,
        primary: repo,
    });
    assert_eq!(linked_worktree(&worktree), expected);
    let marker = marker_path_from_checkout_metadata(&worktree)
        .unwrap()
        .unwrap();
    std::fs::write(
        &marker,
        r#"{
        "version": 2,
        "name": "demo",
        "branch": "demo",
        "base_ref": "0123456789abcdef0123456789abcdef01234567",
        "repo_root": "/repo",
        "worktree_path": "/repo-worktrees/demo",
        "created_at": "2026-06-10T00:00:00Z"
    }"#,
    )
    .unwrap();
    assert_eq!(linked_worktree(&worktree), expected);
    std::fs::write(marker, "invalid marker").unwrap();
    assert_eq!(linked_worktree(&worktree), expected);
}

#[test]
fn linked_worktree_resolves_relative_gitdir_and_absolute_commondir() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("demo");
    let admin = dir.path().join("admin/demo");
    let primary = dir.path().join("primary");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::create_dir_all(primary.join(".git")).unwrap();
    std::fs::write(worktree.join(".git"), "gitdir: ../admin/demo\n").unwrap();
    for common in [
        "../../primary/./.git\n".to_owned(),
        primary.join(".git").display().to_string(),
    ] {
        std::fs::write(admin.join("commondir"), common).unwrap();
        assert_eq!(
            linked_worktree(&worktree),
            Some(LinkedWorktree {
                base_branch: None,
                primary: primary.clone(),
            })
        );
    }
}

#[test]
fn linked_worktree_omits_unreadable_and_unsupported_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = init_test_repo(&root);
    let created = create(
        &repo,
        &test_worktree_config(&root),
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let worktree = &created.marker.worktree_path;
    assert_eq!(
        linked_worktree(worktree),
        Some(LinkedWorktree {
            base_branch: Some("main".to_owned()),
            primary: repo,
        })
    );
    let admin = git_admin_dir_from_checkout_metadata(worktree)
        .unwrap()
        .unwrap();
    let common = admin.join("commondir");
    for invalid in [b"../bare-repo".as_slice(), b"", b"\xff"] {
        std::fs::write(&common, invalid).unwrap();
        assert_eq!(linked_worktree(worktree), None);
    }
    std::fs::remove_file(&common).unwrap();
    assert_eq!(linked_worktree(worktree), None);
    std::fs::create_dir(&common).unwrap();
    assert_eq!(linked_worktree(worktree), None);
    std::fs::write(worktree.join(".git"), b"\xff").unwrap();
    assert_eq!(linked_worktree(worktree), None);
    std::fs::write(worktree.join(".git"), "not a gitdir").unwrap();
    assert_eq!(linked_worktree(worktree), None);
}

#[test]
fn linked_worktree_omits_submodule_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let submodule = dir.path().join("super/sub");
    let admin = dir.path().join("super/.git/modules/sub");
    std::fs::create_dir_all(&submodule).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(submodule.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
    assert_eq!(
        git_admin_dir_from_checkout_metadata(&submodule).unwrap(),
        Some(submodule.join("../.git/modules/sub"))
    );
    assert_eq!(linked_worktree(&submodule), None);
}

#[cfg(unix)]
#[test]
fn common_git_dir_resolves_every_checkout_shape_and_skips_invalid_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let init_common_git = |git_dir: &Path| {
        std::fs::create_dir_all(git_dir.join("objects")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs")).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    };

    let primary = root.join("primary");
    let primary_git = primary.join(".git");
    let primary_sub = primary.join("a/b");
    init_common_git(&primary_git);
    std::fs::create_dir_all(&primary_sub).unwrap();

    let wt_abs = root.join("wt-abs");
    let wt_abs_sub = wt_abs.join("nested/dir");
    let wt_abs_admin = primary_git.join("worktrees/abs");
    std::fs::create_dir_all(&wt_abs_sub).unwrap();
    std::fs::create_dir_all(&wt_abs_admin).unwrap();
    std::fs::write(wt_abs_admin.join("HEAD"), "ref: refs/heads/feat\n").unwrap();
    std::fs::write(wt_abs_admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        wt_abs.join(".git"),
        format!("gitdir: {}\n", wt_abs_admin.display()),
    )
    .unwrap();
    let wt_abs_link = root.join("link-wt-abs");
    std::os::unix::fs::symlink(&wt_abs, &wt_abs_link).unwrap();

    let wt_stray_empty = wt_abs.join("with-stray-empty");
    std::fs::create_dir_all(wt_stray_empty.join(".git")).unwrap();

    let wt_rel = root.join("wt-rel");
    let wt_rel_admin = primary_git.join("worktrees/rel");
    let git_symlink = root.join("primary-git-link");
    std::fs::create_dir_all(&wt_rel).unwrap();
    std::fs::create_dir_all(&wt_rel_admin).unwrap();
    std::fs::write(wt_rel_admin.join("HEAD"), "ref: refs/heads/rel\n").unwrap();
    std::os::unix::fs::symlink(&primary_git, &git_symlink).unwrap();
    std::fs::write(
        wt_rel_admin.join("commondir"),
        format!("{}\n", git_symlink.display()),
    )
    .unwrap();
    std::fs::write(
        wt_rel.join(".git"),
        "gitdir: ../primary/.git/worktrees/rel\n",
    )
    .unwrap();

    let submodule = primary.join("vendor/sub");
    let submodule_sub = submodule.join("src");
    let submodule_git = primary_git.join("modules/vendor/sub");
    std::fs::create_dir_all(&submodule_sub).unwrap();
    init_common_git(&submodule_git);
    std::fs::write(
        submodule.join(".git"),
        "gitdir: ../../.git/modules/vendor/sub\n",
    )
    .unwrap();

    let sep_checkout = root.join("sep-checkout");
    let sep_git = root.join("external/sep.git");
    std::fs::create_dir_all(&sep_checkout).unwrap();
    init_common_git(&sep_git);
    std::fs::write(
        sep_checkout.join(".git"),
        format!("gitdir: {}\n", sep_git.display()),
    )
    .unwrap();

    let bare = root.join("bare.git");
    let bare_admin = bare.join("worktrees/bwt");
    let bare_wt = root.join("bare-wt");
    init_common_git(&bare);
    std::fs::create_dir_all(&bare_admin).unwrap();
    std::fs::create_dir_all(&bare_wt).unwrap();
    std::fs::write(bare_admin.join("HEAD"), "ref: refs/heads/bwt\n").unwrap();
    std::fs::write(bare_admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        bare_wt.join(".git"),
        format!("gitdir: {}\n", bare_admin.display()),
    )
    .unwrap();

    let plain = root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();

    let empty_dot_git = root.join("empty-dot-git");
    std::fs::create_dir_all(empty_dot_git.join(".git")).unwrap();

    let not_a_git_dir = root.join("not-a-git-dir");
    std::fs::create_dir_all(&not_a_git_dir).unwrap();

    let missing_gitdir = root.join("missing-gitdir");
    std::fs::create_dir_all(&missing_gitdir).unwrap();
    std::fs::write(missing_gitdir.join(".git"), "gitdir: ../does-not-exist\n").unwrap();

    let non_git_gitdir = root.join("non-git-gitdir");
    std::fs::create_dir_all(&non_git_gitdir).unwrap();
    std::fs::write(
        non_git_gitdir.join(".git"),
        format!("gitdir: {}\n", not_a_git_dir.display()),
    )
    .unwrap();

    let admin_no_head = root.join("admin-no-head");
    let admin_no_head_dir = primary_git.join("worktrees/no-head");
    std::fs::create_dir_all(&admin_no_head).unwrap();
    std::fs::create_dir_all(&admin_no_head_dir).unwrap();
    std::fs::write(admin_no_head_dir.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        admin_no_head.join(".git"),
        format!("gitdir: {}\n", admin_no_head_dir.display()),
    )
    .unwrap();

    let common_no_objects = root.join("common-no-objects");
    std::fs::create_dir_all(common_no_objects.join(".git/refs")).unwrap();
    std::fs::write(
        common_no_objects.join(".git/HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();

    let common_no_refs = root.join("common-no-refs");
    std::fs::create_dir_all(common_no_refs.join(".git/objects")).unwrap();
    std::fs::write(common_no_refs.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    let head_only_common = root.join("head-only-common");
    std::fs::create_dir_all(&head_only_common).unwrap();
    std::fs::write(head_only_common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let wt_common_head_only = root.join("wt-common-head-only");
    let wt_common_head_only_admin = root.join("wt-common-head-only-admin");
    std::fs::create_dir_all(&wt_common_head_only).unwrap();
    std::fs::create_dir_all(&wt_common_head_only_admin).unwrap();
    std::fs::write(
        wt_common_head_only_admin.join("HEAD"),
        "ref: refs/heads/x\n",
    )
    .unwrap();
    std::fs::write(
        wt_common_head_only_admin.join("commondir"),
        format!("{}\n", head_only_common.display()),
    )
    .unwrap();
    std::fs::write(
        wt_common_head_only.join(".git"),
        format!("gitdir: {}\n", wt_common_head_only_admin.display()),
    )
    .unwrap();

    let missing_commondir = root.join("missing-commondir");
    let missing_commondir_admin = root.join("missing-commondir-admin");
    std::fs::create_dir_all(&missing_commondir).unwrap();
    std::fs::create_dir_all(&missing_commondir_admin).unwrap();
    std::fs::write(missing_commondir_admin.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(
        missing_commondir_admin.join("commondir"),
        "../no-such-dir\n",
    )
    .unwrap();
    std::fs::write(
        missing_commondir.join(".git"),
        format!("gitdir: {}\n", missing_commondir_admin.display()),
    )
    .unwrap();

    let non_git_commondir = root.join("non-git-commondir");
    let non_git_commondir_admin = root.join("non-git-commondir-admin");
    std::fs::create_dir_all(&non_git_commondir).unwrap();
    std::fs::create_dir_all(&non_git_commondir_admin).unwrap();
    std::fs::write(non_git_commondir_admin.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(
        non_git_commondir_admin.join("commondir"),
        format!("{}\n", not_a_git_dir.display()),
    )
    .unwrap();
    std::fs::write(
        non_git_commondir.join(".git"),
        format!("gitdir: {}\n", non_git_commondir_admin.display()),
    )
    .unwrap();

    let empty_commondir = root.join("empty-commondir");
    let empty_commondir_admin = root.join("empty-commondir-admin");
    std::fs::create_dir_all(&empty_commondir).unwrap();
    std::fs::create_dir_all(&empty_commondir_admin).unwrap();
    std::fs::write(empty_commondir_admin.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(empty_commondir_admin.join("commondir"), "   \n").unwrap();
    std::fs::write(
        empty_commondir.join(".git"),
        format!("gitdir: {}\n", empty_commondir_admin.display()),
    )
    .unwrap();

    let dangling_dot_git = root.join("dangling-dot-git");
    std::fs::create_dir_all(&dangling_dot_git).unwrap();
    std::os::unix::fs::symlink("missing-target", dangling_dot_git.join(".git")).unwrap();

    let cases: [(&str, &Path, Option<&Path>); 23] = [
        ("primary", &primary, Some(&primary_git)),
        ("primary-sub", &primary_sub, None),
        ("wt-abs", &wt_abs, Some(&primary_git)),
        ("wt-abs-sub", &wt_abs_sub, None),
        ("wt-abs-link", &wt_abs_link, Some(&primary_git)),
        ("wt-stray-empty", &wt_stray_empty, None),
        ("wt-rel-symlink-common", &wt_rel, Some(&primary_git)),
        ("submodule", &submodule, Some(&submodule_git)),
        ("submodule-sub", &submodule_sub, None),
        ("separate-git-dir", &sep_checkout, Some(&sep_git)),
        ("bare-wt", &bare_wt, Some(&bare)),
        ("plain", &plain, None),
        ("empty-dot-git", &empty_dot_git, None),
        ("missing-gitdir", &missing_gitdir, None),
        ("non-git-gitdir", &non_git_gitdir, None),
        ("admin-no-head", &admin_no_head, None),
        ("common-no-objects", &common_no_objects, None),
        ("common-no-refs", &common_no_refs, None),
        ("wt-common-head-only", &wt_common_head_only, None),
        ("missing-commondir", &missing_commondir, None),
        ("non-git-commondir", &non_git_commondir, None),
        ("empty-commondir", &empty_commondir, None),
        ("dangling-dot-git", &dangling_dot_git, None),
    ];
    let actual: Vec<(&str, Option<PathBuf>)> = cases
        .iter()
        .map(|(label, path, _)| (*label, common_git_dir(path)))
        .collect();
    let expected: Vec<(&str, Option<PathBuf>)> = cases
        .iter()
        .map(|(label, _, expected)| (*label, expected.map(Path::to_path_buf)))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn marker_v3_json_parses_without_pr_provenance() {
    let raw = r#"{
        "version": 3,
        "name": "demo",
        "branch": "demo",
        "base_branch": "main",
        "base_ref": "0123456789abcdef0123456789abcdef01234567",
        "repo_root": "/repo",
        "worktree_path": "/repo-worktrees/demo",
        "created_at": "2026-06-10T00:00:00Z"
    }"#;

    let marker: WorktreeMarker = serde_json::from_str(raw).expect("marker");

    assert_eq!(marker.version, 3);
    assert_eq!(marker.from_pr, None);
    assert_eq!(marker.external, None);
    assert_eq!(marker.pr_head, None);
}

#[test]
fn a_per_fire_tree_marker_still_decodes_and_keeps_its_fire() {
    let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
    let raw = serde_json::json!({
        "version": MARKER_VERSION,
        "name": "night-20260102-030405",
        "branch": "night-20260102-030405",
        "base_branch": "main",
        "base_ref": "0123456789abcdef0123456789abcdef01234567",
        "repo_root": "/repo",
        "worktree_path": "/repo-worktrees/night-20260102-030405",
        "created_at": "2026-01-02T03:04:05Z",
        "loop_task": "nightly",
        "loop_fire": fire.as_str(),
    });

    let marker: WorktreeMarker = serde_json::from_value(raw).expect("marker");

    assert_eq!(marker.name, "night-20260102-030405");
    assert_eq!(marker.loop_fire, Some(fire));
    let rewritten = serde_json::to_value(&marker).expect("json");
    assert!(rewritten.get("loop_task").is_none(), "{rewritten}");
}

#[test]
fn checkout_metadata_marker_reader_follows_relative_gitdir_file() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    let admin = dir.path().join("admin/wt");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(worktree.join(".git"), "gitdir: ../admin/wt\n").unwrap();
    let marker = WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 1,
        name: "feature".to_owned(),
        branch: "feature".to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr: None,
        base_ref: "HEAD".to_owned(),
        repo_root: dir.path().to_path_buf(),
        worktree_path: worktree.clone(),
        created_at: jiff::Timestamp::now(),
        pr_head: None,
    };
    crate::disk::atomic::write_temp_then_rename(&admin.join(MARKER_FILE), &marker).unwrap();

    assert_eq!(
        read_marker_from_checkout_metadata(&worktree)
            .unwrap()
            .map(|marker| marker.name),
        Some("feature".to_owned())
    );
}

#[test]
fn checkout_metadata_marker_memo_revalidates_files_and_preserves_errors() {
    use std::sync::atomic::Ordering::Relaxed;

    use crate::testkit::WORK_COUNTERS;

    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    let admin = dir.path().join("admin/wt");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    let before = WORK_COUNTERS.marker_reads.load(Relaxed);
    assert_eq!(read_marker_from_checkout_metadata(&worktree).unwrap(), None);
    for text in ["not a gitdir", "gitdir: ", "gitdir: ../admin/wt\n"] {
        std::fs::write(worktree.join(".git"), text).unwrap();
        assert_eq!(read_marker_from_checkout_metadata(&worktree).unwrap(), None);
    }
    let mut counts = vec![WORK_COUNTERS.marker_reads.load(Relaxed) - before];
    let marker_file = admin.join(MARKER_FILE);
    let mut marker = WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 1,
        name: "feature".to_owned(),
        branch: "feature".to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr: None,
        base_ref: "HEAD".to_owned(),
        repo_root: dir.path().to_path_buf(),
        worktree_path: worktree.clone(),
        created_at: at(20),
        pr_head: None,
    };
    crate::disk::atomic::write_temp_then_rename(&marker_file, &marker).unwrap();
    std::thread::scope(|scope| {
        let readers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| read_marker_from_checkout_metadata(&worktree).unwrap()))
            .collect();
        for reader in readers {
            assert_eq!(reader.join().unwrap(), Some(marker.clone()));
        }
    });
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);
    for _ in 0..2 {
        assert_eq!(
            read_marker_from_checkout_metadata(&worktree).unwrap(),
            Some(marker.clone())
        );
    }
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);

    let old_file = std::fs::File::open(&marker_file).unwrap();
    let old_metadata = old_file.metadata().unwrap();
    marker.from_pr = Some(1234);
    crate::disk::atomic::write_temp_then_rename(&marker_file, &marker).unwrap();
    let replacement = std::fs::File::open(&marker_file).unwrap();
    replacement
        .set_times(std::fs::FileTimes::new().set_modified(old_metadata.modified().unwrap()))
        .unwrap();
    assert_eq!(replacement.metadata().unwrap().len(), old_metadata.len());
    assert_eq!(
        read_marker_from_checkout_metadata(&worktree).unwrap(),
        Some(marker.clone())
    );
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);
    assert_eq!(
        read_marker_file(&marker_file).unwrap(),
        Some(marker.clone())
    );
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);

    std::fs::remove_file(&marker_file).unwrap();
    assert_eq!(read_marker_from_checkout_metadata(&worktree).unwrap(), None);
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);
    marker.from_pr = Some(5678);
    crate::disk::atomic::write_temp_then_rename(&marker_file, &marker).unwrap();
    assert_eq!(
        read_marker_from_checkout_metadata(&worktree).unwrap(),
        Some(marker.clone())
    );
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);

    std::fs::write(worktree.join(".git"), "gitdir: ../other\n").unwrap();
    assert_eq!(read_marker_from_checkout_metadata(&worktree).unwrap(), None);
    std::fs::write(worktree.join(".git"), "gitdir: ../admin/wt\n").unwrap();
    assert_eq!(
        read_marker_from_checkout_metadata(&worktree).unwrap(),
        Some(marker)
    );
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);

    crate::disk::atomic::write_temp_then_rename(&marker_file, &"malformed").unwrap();
    let expected =
        WorktreeErr::Json(serde_json::from_str::<WorktreeMarker>("\"malformed\"").unwrap_err());
    for _ in 0..2 {
        let error = read_marker_from_checkout_metadata(&worktree).unwrap_err();
        assert!(matches!(error, WorktreeErr::Json(_)), "{error}");
        assert_eq!(error.to_string(), expected.to_string());
        counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);
    }
    std::fs::remove_file(&marker_file).unwrap();
    std::os::unix::fs::symlink(MARKER_FILE, &marker_file).unwrap();
    let expected = WorktreeErr::Io(std::fs::read_to_string(&marker_file).unwrap_err());
    for _ in 0..2 {
        let error = read_marker_from_checkout_metadata(&worktree).unwrap_err();
        assert!(matches!(error, WorktreeErr::Io(_)), "{error}");
        assert_eq!(error.to_string(), expected.to_string());
    }
    counts.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);
    assert_eq!(
        counts,
        [0, 1, 1, 2, 3, 3, 4, 4, 5, 6, 6],
        "missing, cold threads, warm, replaced, uncached, removed, recreated, gitdir, malformed twice, I/O"
    );
}

#[test]
fn checkout_metadata_marker_memo_evicts_the_oldest_parse_at_its_limit() {
    use std::sync::atomic::Ordering::Relaxed;

    use crate::testkit::WORK_COUNTERS;

    let dir = tempfile::tempdir().unwrap();
    let checkouts: Vec<PathBuf> = (0..=MARKER_PARSE_LIMIT)
        .map(|index| {
            let checkout = dir.path().join(index.to_string());
            std::fs::create_dir_all(checkout.join(".git")).unwrap();
            let marker = WorktreeMarker {
                loop_fire: None,
                external: None,
                version: 1,
                name: format!("lane-{index}"),
                branch: format!("lane-{index}"),
                base_branch: None,
                from_pr: None,
                base_ref: "HEAD".to_owned(),
                repo_root: dir.path().to_path_buf(),
                worktree_path: checkout.clone(),
                created_at: at(20),
                pr_head: None,
            };
            let marker = serde_json::to_vec(&marker).unwrap();
            std::fs::write(checkout.join(".git").join(MARKER_FILE), marker).unwrap();
            checkout
        })
        .collect();
    let before = WORK_COUNTERS.marker_reads.load(Relaxed);
    for checkout in &checkouts {
        assert!(
            read_marker_from_checkout_metadata(checkout)
                .unwrap()
                .is_some()
        );
    }
    let held = |cache: &MarkerParses| (cache.entries.len(), cache.order.len());
    assert_eq!(
        held(&MARKER_PARSES.lock().unwrap()),
        (MARKER_PARSE_LIMIT, MARKER_PARSE_LIMIT)
    );
    let mut reads = vec![WORK_COUNTERS.marker_reads.load(Relaxed) - before];
    for checkout in [&checkouts[MARKER_PARSE_LIMIT], &checkouts[0]] {
        assert!(
            read_marker_from_checkout_metadata(checkout)
                .unwrap()
                .is_some()
        );
        reads.push(WORK_COUNTERS.marker_reads.load(Relaxed) - before);
    }
    let limit = MARKER_PARSE_LIMIT as u64;
    assert_eq!(
        reads,
        [limit + 1, limit + 1, limit + 2],
        "cold, newest, evicted"
    );
    assert_eq!(
        held(&MARKER_PARSES.lock().unwrap()),
        (MARKER_PARSE_LIMIT, MARKER_PARSE_LIMIT)
    );
}

#[test]
fn host_discovery_reuses_rows_and_reads_markers_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let now = std::time::Instant::now();
    let mut counts = Vec::new();
    let mut discover = |at| {
        let before = crate::proc::testkit::spawn_count();
        let entries = owned_worktrees(&worktree_rows_cached_at(&repo, at).unwrap()).unwrap();
        counts.push(crate::proc::testkit::spawn_count() - before);
        entries
    };
    assert!(discover(now).is_empty());
    assert!(discover(now).is_empty());
    let created = create(
        &repo,
        &test_worktree_config(dir.path()),
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let admin = git_admin_dir_from_checkout_metadata(&created.marker.worktree_path)
        .unwrap()
        .unwrap();
    std::fs::remove_file(admin.join(MARKER_FILE)).unwrap();
    assert!(
        discover(now).is_empty(),
        "worktree add invalidates cached rows before its marker arrives"
    );
    crate::disk::atomic::write_temp_then_rename(&admin.join(MARKER_FILE), &created.marker).unwrap();
    assert_eq!(discover(now).len(), 1, "a late marker is read without git");
    let moved = dir.path().join("moved");
    git_run(
        &repo,
        [
            "worktree",
            "move",
            created.marker.worktree_path.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(discover(now + Duration::from_secs(60))[0].path, moved);
    assert_eq!(
        counts,
        [2, 0, 2, 0, 2],
        "cold, warm, added worktree, late marker, expired enumeration"
    );
}

#[test]
fn discovery_returns_owned_identity_before_explicit_inspection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create");
    std::fs::write(
        created.marker.worktree_path.join("feature.txt"),
        "feature\n",
    )
    .expect("feature file");
    git_run(&created.marker.worktree_path, ["add", "feature.txt"]).expect("add feature");
    git_run(&created.marker.worktree_path, ["commit", "-m", "feature"]).expect("feature commit");
    std::fs::write(created.marker.worktree_path.join("dirty.txt"), "dirty\n").expect("dirty file");

    let discovered = discover_owned(&repo).expect("discover");

    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].marker, created.marker);
    assert_eq!(discovered[0].branch.as_deref(), Some("demo"));
    let inspected = status(&discovered[0].path, &discovered[0].marker).expect("inspect");
    assert!(inspected.dirty());
    assert_eq!(inspected.landed, LandedVerdict::Unlanded);
}

#[test]
fn discovery_finds_a_managed_checkout_whose_path_ends_in_a_space() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create");
    let moved = std::fs::canonicalize(dir.path()).unwrap().join("moved ");
    git_run(
        &repo,
        [
            "worktree",
            "move",
            created.marker.worktree_path.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    )
    .unwrap();

    let discovered = discover_owned(&repo).expect("discover");

    assert_eq!(
        discovered
            .iter()
            .map(|owned| &owned.path)
            .collect::<Vec<_>>(),
        [&moved]
    );
}

#[test]
fn occupancy_policy_decides_whether_an_unproven_agent_holds_a_checkout() {
    let worktree = Path::new("/repo-worktrees/demo");
    let facts = [AgentProtectionFact {
        handle: "@coder".to_owned(),
        pane_id: None,
        liveness: AgentLiveness::Unknown,
        stored_path: Some(worktree.to_path_buf()),
        process_cwd: None,
    }];

    assert!(
        ProtectionSet::from_facts(&[], &facts, None, Occupancy::Unproven).protects(worktree),
        "automatic reclamation keeps a checkout it cannot prove free"
    );
    assert!(
        !ProtectionSet::from_facts(&[], &facts, None, Occupancy::ProvenLive).protects(worktree),
        "a stale session record never blocks an explicit removal"
    );
}

#[test]
fn remove_refuses_an_occupied_worktree_until_forced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create");
    let occupied = ProtectionSet::from_facts(
        &[PaneProtectionFact {
            pane_id: PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_1"),
            cwd: Some(created.marker.worktree_path.join("src")),
            sidebar: false,
        }],
        &[],
        None,
        Occupancy::ProvenLive,
    );

    let refused = remove(
        &repo,
        &config,
        "demo",
        &created.marker.worktree_path,
        false,
        &occupied,
    )
    .expect_err("in-use refusal");

    assert!(
        matches!(&refused, WorktreeErr::InUse { name } if name == "demo"),
        "an occupied checkout refuses as in use, not as dirty: {refused:?}"
    );
    assert!(
        created.marker.worktree_path.exists(),
        "refusal keeps the tree"
    );

    remove(
        &repo,
        &config,
        "demo",
        &created.marker.worktree_path,
        true,
        &occupied,
    )
    .expect("forced removal");
    assert!(!created.marker.worktree_path.exists());
}

#[test]
fn remove_accepts_a_clean_worktree_no_one_occupies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create");

    remove(
        &repo,
        &config,
        "demo",
        &created.marker.worktree_path,
        false,
        &ProtectionSet::default(),
    )
    .expect("remove");

    assert!(!created.marker.worktree_path.exists());
}

#[test]
fn reused_worktree_keeps_seeded_and_linked_destinations_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    std::fs::write(repo.join(".env.local"), "first\n").expect("seed source");
    std::fs::write(repo.join(".worktreeinclude"), ".env.local\n").expect("include config");
    std::fs::create_dir_all(repo.join("node_modules/pkg")).expect("link source");
    std::fs::write(
        repo.join("node_modules/pkg/index.js"),
        "module.exports = 1\n",
    )
    .expect("link file");
    std::fs::write(repo.join(".worktreelink"), "node_modules\n").expect("link config");

    let first = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("fresh create");
    assert_eq!((first.included, first.linked), (1, 1));
    let seeded = first.marker.worktree_path.join(".env.local");
    let linked = first.marker.worktree_path.join("node_modules");
    std::fs::write(&seeded, "keep\n").expect("change seeded destination");

    let reused = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        true,
        LaunchBase::Configured,
    )
    .expect("reuse");

    assert_eq!((reused.included, reused.linked), (0, 0));
    assert_eq!(std::fs::read_to_string(seeded).unwrap(), "keep\n");
    assert!(
        std::fs::symlink_metadata(linked)
            .expect("linked destination")
            .is_symlink()
    );
}

#[test]
fn stale_base_is_reported_only_for_fresh_local_tracking_bases() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let fresh = |name, base| {
        create(
            &repo,
            &config,
            Some(name),
            base,
            None,
            false,
            LaunchBase::Configured,
        )
        .unwrap()
    };
    assert_eq!(fresh("no-upstream", None).stale_base, None);
    let origin = dir.path().join("origin.git");
    git_run(&repo, ["clone", "--bare", ".", origin.to_str().unwrap()]).unwrap();
    git_run(&repo, ["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
    for _ in 0..2 {
        git_run(&repo, ["commit", "--allow-empty", "-m", "upstream"]).unwrap();
    }
    git_run(&repo, ["push", "-u", "origin", "main"]).unwrap();
    assert_eq!(fresh("up-to-date", None).stale_base, None);
    git_run(&repo, ["reset", "--hard", "HEAD~2"]).unwrap();
    let expected = Some(StaleBase {
        branch: "main".to_owned(),
        upstream: "origin/main".to_owned(),
        behind: 2,
    });
    assert_eq!(fresh("behind", None).stale_base, expected);
    assert_eq!(
        fresh("explicit", Some(WorktreeBase::Explicit("main".to_owned()))).stale_base,
        expected
    );
    let remote = fresh(
        "remote",
        Some(WorktreeBase::Explicit("origin/main".to_owned())),
    );
    assert_eq!(remote.stale_base, None);
    assert_eq!(remote.marker.base_branch.as_deref(), Some("origin/main"));
    let mut workspace = workspace(RootClass::Repo);
    workspace.project_root = repo.clone();
    workspace.cwd_project_root = Some(repo.clone());
    workspace.worktree_root = repo.clone();
    let launch = || {
        resolve_launch_checkout(
            &workspace,
            &config,
            Some("launch"),
            None,
            LaunchBase::Configured,
        )
        .unwrap()
    };
    assert_eq!(launch().stale_base, expected);
    assert_eq!(launch().stale_base, None);
    git_run(&repo, ["checkout", "--detach"]).unwrap();
    assert_eq!(fresh("detached", Some(WorktreeBase::Head)).stale_base, None);
    git_run(&repo, ["checkout", "main"]).unwrap();
    git_run(&repo, ["reset", "--hard", "origin/main"]).unwrap();
    git_run(&repo, ["commit", "--allow-empty", "-m", "ahead"]).unwrap();
    assert_eq!(fresh("ahead", None).stale_base, None);
}

#[test]
fn team_worktree_fetches_the_remote_default_when_base_is_unset() {
    assert_team_worktree_fetch(None, false);
}

#[test]
fn team_worktree_fetches_an_explicit_fresh_base() {
    assert_team_worktree_fetch(Some(WorktreeBase::Fresh), false);
}

#[test]
fn team_worktree_fetches_before_establishing_a_never_fetched_default() {
    assert_team_worktree_fetch(None, true);
}

#[test]
fn team_worktree_fetches_the_remote_tip_when_its_short_ref_is_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, _, tip) = init_remote_test_repo(dir.path());
    git_run(
        &repo,
        [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )
    .unwrap();
    git_run(&repo, ["branch", "origin/main"]).unwrap();
    let created = create(
        &repo,
        &test_worktree_config(dir.path()),
        Some("team"),
        None,
        None,
        false,
        LaunchBase::Team,
    )
    .unwrap();
    assert!(
        created.trunk_fetch.is_none(),
        "a local branch must not make the remote HEAD ambiguous: {:?}",
        created.trunk_fetch
    );
    assert_eq!(created.marker.base_ref, tip);
    assert_eq!(created.marker.base_branch.as_deref(), Some("origin/main"));
    assert_eq!(
        resolve_base_commit(&repo, "refs/remotes/origin/main").unwrap(),
        tip
    );
    assert_eq!(
        resolve_base_commit(&created.marker.worktree_path, "HEAD").unwrap(),
        tip
    );
}

fn assert_team_worktree_fetch(base: Option<WorktreeBase>, never_fetched: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (repo, origin, local, tip) = init_remote_test_repo(dir.path());
    assert!(origin_head_target(&repo).is_none());
    let remote_branch = if never_fetched {
        git_run(&repo, ["update-ref", "-d", "refs/remotes/origin/main"]).unwrap();
        git_run(&origin, ["branch", "-m", "main", "trunk"]).unwrap();
        "origin/trunk"
    } else {
        "origin/main"
    };
    let mut config = test_worktree_config(dir.path());
    config.base = base;
    let created = create(
        &repo,
        &config,
        Some("team"),
        None,
        None,
        false,
        LaunchBase::Team,
    );
    assert!(
        created.is_ok(),
        "team creation must fetch and establish origin/HEAD: {created:?}"
    );
    let created = created.unwrap();
    assert_eq!(created.marker.base_ref, tip);
    assert_eq!(created.marker.base_branch.as_deref(), Some(remote_branch));
    assert_eq!(resolve_base_commit(&repo, remote_branch).unwrap(), tip);
    assert_eq!(
        origin_head_target(&repo).as_deref(),
        Some(format!("refs/remotes/{remote_branch}").as_str())
    );
    assert_eq!(resolve_base_commit(&repo, "HEAD").unwrap(), local);
    assert!(created.trunk_fetch.is_none());
    assert!(created.stale_base.is_none());
    assert!(git_stdout(&repo, ["config", "branch.team.remote"]).is_err());
}

#[test]
fn configured_and_explicit_team_bases_do_not_fetch() {
    for (policy, base, expected_ref) in [
        (LaunchBase::Configured, None, "HEAD"),
        (LaunchBase::Team, Some(WorktreeBase::Head), "HEAD"),
        (
            LaunchBase::Team,
            Some(WorktreeBase::Explicit("main".into())),
            "HEAD",
        ),
        (
            LaunchBase::Configured,
            Some(WorktreeBase::Fresh),
            "origin/main",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (repo, _, local, _) = init_remote_test_repo(dir.path());
        git_run(
            &repo,
            [
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        )
        .unwrap();
        let mut config = test_worktree_config(dir.path());
        config.base = base;
        let created = create(&repo, &config, Some("local"), None, None, false, policy).unwrap();
        assert_eq!(
            created.marker.base_ref,
            resolve_base_commit(&repo, expected_ref).unwrap()
        );
        assert_eq!(resolve_base_commit(&repo, "origin/main").unwrap(), local);
        assert!(created.trunk_fetch.is_none());
    }
}

#[test]
fn new_non_pr_worktrees_do_not_track_the_remote_base() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, _, _) = init_remote_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("local"),
        Some(WorktreeBase::Explicit("origin/main".into())),
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    assert!(
        git_stdout(
            &repo,
            [
                "config",
                &format!("branch.{}.remote", created.marker.branch)
            ]
        )
        .is_err()
    );
}

#[test]
fn team_worktree_fetch_failure_uses_the_last_fetched_tip() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, local, _) = init_remote_test_repo(dir.path());
    git_run(
        &repo,
        [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )
    .unwrap();
    git_run(
        &repo,
        [
            "remote",
            "set-url",
            "origin",
            dir.path().join("missing.git").to_str().unwrap(),
        ],
    )
    .unwrap();
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("offline"),
        None,
        None,
        false,
        LaunchBase::Team,
    )
    .unwrap();
    assert!(
        created.trunk_fetch.is_some(),
        "an offline origin must carry a fetch warning"
    );
    let failure = created.trunk_fetch.unwrap();
    assert_eq!(failure.remote_ref, "origin/main");
    assert_eq!(failure.fallback, "origin/main");
    assert!(!failure.error.is_empty());
    assert_eq!(
        failure.to_string(),
        format!(
            "could not fetch origin/main for the worktree ({}); branching from origin/main as last fetched",
            failure.error
        )
    );
    assert_eq!(created.marker.base_ref, local);
    assert_eq!(created.marker.base_branch.as_deref(), Some("origin/main"));
    assert!(created.stale_base.is_none());
}

#[test]
fn team_worktree_fetch_failure_without_cached_refs_uses_local_head() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    git_run(
        &repo,
        [
            "remote",
            "add",
            "origin",
            dir.path().join("missing.git").to_str().unwrap(),
        ],
    )
    .unwrap();
    let mut workspace = workspace(RootClass::Repo);
    workspace.project_root = repo.clone();
    workspace.cwd_project_root = Some(repo.clone());
    workspace.worktree_root = repo.clone();
    let config = test_worktree_config(dir.path());
    let launch =
        resolve_launch_checkout(&workspace, &config, Some("offline"), None, LaunchBase::Team)
            .unwrap();
    assert!(
        launch.trunk_fetch.is_some(),
        "launch checkout must carry the fetch warning"
    );
    let failure = launch.trunk_fetch.unwrap();
    assert_eq!(failure.remote_ref, "origin/main");
    assert_eq!(failure.fallback, "main");
    assert_eq!(
        failure.to_string(),
        format!(
            "could not fetch origin/main for the worktree ({}); branching from local main",
            failure.error
        )
    );
    assert_eq!(
        launch.created.unwrap().base_ref,
        resolve_base_commit(&repo, "HEAD").unwrap()
    );
    assert!(launch.stale_base.is_none());
}

#[test]
fn team_worktree_without_origin_keeps_unset_and_explicit_bases_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let mut config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("local"),
        None,
        None,
        false,
        LaunchBase::Team,
    )
    .unwrap();
    assert_eq!(
        created.marker.base_ref,
        resolve_base_commit(&repo, "HEAD").unwrap()
    );
    assert!(created.trunk_fetch.is_none());
    config.base = Some(WorktreeBase::Fresh);
    assert!(
        create(
            &repo,
            &config,
            Some("explicit"),
            None,
            None,
            false,
            LaunchBase::Team
        )
        .is_err()
    );
}

#[test]
fn team_worktree_reuse_does_not_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, local, _) = init_remote_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("reuse"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let reused = create(
        &repo,
        &config,
        Some("reuse"),
        None,
        None,
        true,
        LaunchBase::Team,
    )
    .unwrap();
    assert!(reused.reused);
    assert_eq!(created.marker, reused.marker);
    assert_eq!(resolve_base_commit(&repo, "origin/main").unwrap(), local);
    assert!(reused.trunk_fetch.is_none());
}

#[test]
fn team_worktree_without_origin_keeps_the_stale_base_warning() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, local, _) = init_remote_test_repo(dir.path());
    git_run(&repo, ["remote", "rename", "origin", "upstream"]).unwrap();
    git_run(&repo, ["fetch", "upstream"]).unwrap();
    git_run(&repo, ["branch", "--set-upstream-to=upstream/main", "main"]).unwrap();
    let created = create(
        &repo,
        &test_worktree_config(dir.path()),
        Some("local"),
        None,
        None,
        false,
        LaunchBase::Team,
    )
    .unwrap();
    assert_eq!(
        created.stale_base,
        Some(StaleBase {
            branch: "main".into(),
            upstream: "upstream/main".into(),
            behind: 2,
        })
    );
    assert!(created.trunk_fetch.is_none());
    assert_eq!(created.marker.base_ref, local);
}

fn init_remote_test_repo(parent: &Path) -> (PathBuf, PathBuf, String, String) {
    let repo = init_test_repo(parent);
    let origin = parent.join("origin.git");
    git_run(&repo, ["clone", "--bare", ".", origin.to_str().unwrap()]).unwrap();
    git_run(&repo, ["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
    git_run(&repo, ["fetch", "origin"]).unwrap();
    git_run(
        &repo,
        ["update-ref", "--no-deref", "-d", "refs/remotes/origin/HEAD"],
    )
    .unwrap();
    let local = resolve_base_commit(&repo, "HEAD").unwrap();
    let upstream = parent.join("upstream");
    git_run(
        &repo,
        [
            "clone",
            origin.to_str().unwrap(),
            upstream.to_str().unwrap(),
        ],
    )
    .unwrap();
    git_run(&upstream, ["config", "user.email", "rimz@example.test"]).unwrap();
    git_run(&upstream, ["config", "user.name", "RimZ Test"]).unwrap();
    for _ in 0..2 {
        git_run(&upstream, ["commit", "--allow-empty", "-m", "upstream"]).unwrap();
    }
    git_run(&upstream, ["push", "origin", "main"]).unwrap();
    let tip = resolve_base_commit(&origin, "main").unwrap();
    (repo, origin, local, tip)
}

fn init_test_repo(parent: &Path) -> PathBuf {
    let repo = parent.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    git_run(&repo, ["init", "-b", "main"]).expect("git init");
    git_run(&repo, ["config", "user.email", "rimz@example.test"]).expect("git email");
    git_run(&repo, ["config", "user.name", "RimZ Test"]).expect("git name");
    std::fs::write(repo.join("README.md"), "base\n").expect("base file");
    git_run(&repo, ["add", "README.md"]).expect("git add");
    git_run(&repo, ["commit", "-m", "base"]).expect("base commit");
    repo
}

fn test_worktree_config(parent: &Path) -> WorktreeConfig {
    WorktreeConfig {
        dir: parent.join("worktrees").display().to_string(),
        ..WorktreeConfig::default()
    }
}

fn hook_config(parent: &Path, created: &str, removed: &str) -> WorktreeConfig {
    let mut config: WorktreeConfig = toml::from_str(&format!(
        "[hooks]\ncreated = {}\nremoved = {}\n",
        toml::Value::String(created.to_owned()),
        toml::Value::String(removed.to_owned()),
    ))
    .unwrap();
    config.dir = parent.join("worktrees").display().to_string();
    config
}

#[test]
fn created_hook_sees_seeded_tree_and_environment_and_never_runs_on_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    std::fs::write(repo.join(".worktreeinclude"), "seed\n").unwrap();
    std::fs::write(repo.join("seed"), "seeded").unwrap();
    std::fs::create_dir(repo.join("shared")).unwrap();
    std::fs::write(repo.join(".worktreelink"), "shared\n").unwrap();
    let config = hook_config(
        dir.path(),
        "test -f seed && test -L shared && printf '%s\\n' \"$PWD\" \"$RIMZ_HOOK_EVENT\" \"$RIMZ_WORKTREE_NAME\" \"$RIMZ_WORKTREE_PATH\" \"$RIMZ_WORKTREE_BRANCH\" \"$RIMZ_WORKTREE_REPO_ROOT\" >> hook-env",
        ":",
    );
    let created = create(
        &repo,
        &config,
        Some("feat/demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let path = &created.marker.worktree_path;
    let expected = format!(
        "{}\nworktree.created\nfeat-demo\n{}\nfeat/demo\n{}\n",
        path.display(),
        path.display(),
        repo.display()
    );
    assert_eq!(
        std::fs::read_to_string(path.join("hook-env")).unwrap(),
        expected
    );
    create(
        &repo,
        &config,
        Some("feat/demo"),
        None,
        None,
        true,
        LaunchBase::Configured,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(path.join("hook-env")).unwrap(),
        expected
    );
}

#[test]
fn failed_created_hook_rolls_back_and_fires_removed() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = hook_config(
        dir.path(),
        "echo stdout-tail; echo stderr-tail >&2; exit 3",
        "test ! -e \"$RIMZ_WORKTREE_PATH\" && printf '%s\\n' \"$RIMZ_HOOK_EVENT\" > removed",
    );
    let err = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect_err("hook must fail");
    assert!(matches!(&err, WorktreeErr::CreatedHook { .. }));
    let message = err.to_string();
    for expected in [
        "worktree.created",
        "3",
        "stdout-tail",
        "stderr-tail",
        "tree removed",
        "agents.worktree.hooks.created",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert!(!worktree_path(&repo, &config, "demo").unwrap().exists());
    assert!(git_stdout(&repo, ["rev-parse", "--verify", "refs/heads/demo"]).is_err());
    assert_eq!(
        std::fs::read_to_string(repo.join("removed")).unwrap(),
        "worktree.removed\n"
    );
}

#[test]
fn removed_hook_uses_repo_cwd_and_failure_is_best_effort() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = hook_config(
        dir.path(),
        ":",
        "test ! -e \"$RIMZ_WORKTREE_PATH\" && printf '%s\\n' \"$PWD\" \"$RIMZ_HOOK_EVENT\" \"$RIMZ_WORKTREE_NAME\" \"$RIMZ_WORKTREE_PATH\" \"$RIMZ_WORKTREE_BRANCH\" \"$RIMZ_WORKTREE_REPO_ROOT\" > removed; exit 7",
    );
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    remove(
        &repo,
        &config,
        "demo",
        &created.marker.worktree_path,
        true,
        &ProtectionSet::default(),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("removed")).unwrap(),
        format!(
            "{}\nworktree.removed\ndemo\n{}\ndemo\n{}\n",
            repo.display(),
            created.marker.worktree_path.display(),
            repo.display()
        )
    );
}

#[test]
fn failed_created_hook_reports_rollback_failure() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = hook_config(
        dir.path(),
        "git worktree lock \"$RIMZ_WORKTREE_PATH\"; echo hook-failed >&2; exit 3",
        ":",
    );
    let err = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect_err("hook must fail");
    let message = err.to_string();
    for expected in [
        "hook-failed",
        "rollback failed",
        "locked",
        "agents.worktree.hooks.created",
    ] {
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn sweep_runs_removed_hook_only_after_real_removal() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = hook_config(
        dir.path(),
        ":",
        "test ! -e \"$RIMZ_WORKTREE_PATH\" && printf '%s\\n' \"$PWD\" \"$RIMZ_WORKTREE_PATH\" >> swept",
    );
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&repo);
    let paths = crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();
    let protections = ProtectionSet::default();
    let dry = sweep_owned(&repo, &protections, &store, "test", true, &config.hooks).unwrap();
    assert_eq!(dry.removed.len(), 1);
    assert!(!repo.join("swept").exists());
    assert!(created.marker.worktree_path.exists());
    let sweep = sweep_owned(&repo, &protections, &store, "test", false, &config.hooks).unwrap();
    assert_eq!(sweep.removed.len(), 1);
    assert_eq!(
        std::fs::read_to_string(repo.join("swept")).unwrap(),
        format!(
            "{}\n{}\n",
            repo.display(),
            created.marker.worktree_path.display()
        )
    );
}

#[test]
fn created_hook_timeout_is_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    for command in [
        "echo before-timeout >&2; sleep 30",
        "echo before-timeout >&2; sleep 30 & exit 0",
    ] {
        let hooks = crate::config::WorktreeHooks {
            created: Some(command.to_owned()),
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let err = hooks::run_hook(
            &hooks,
            hooks::WorktreeHookEvent::Created,
            &created.marker,
            Duration::from_secs(1),
        )
        .expect_err("timeout must fail");
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(err.to_string().contains("timed out"));
        assert!(err.to_string().contains("before-timeout"));
    }
}

#[test]
fn created_hook_failure_output_is_a_bounded_tail() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let hooks = crate::config::WorktreeHooks {
        created: Some("echo discarded-prefix; printf '%05000d\\n' 0; echo final-out; echo final-err >&2; exit 2".to_owned()),
        ..Default::default()
    };
    let err = hooks::run_hook(
        &hooks,
        hooks::WorktreeHookEvent::Created,
        &created.marker,
        Duration::from_secs(5),
    )
    .expect_err("exit must fail");
    let message = err.to_string();
    assert!(!message.contains("discarded-prefix"));
    assert!(message.contains("final-out"));
    assert!(message.contains("final-err"));
    assert!(message.len() < 8500);
}

#[test]
fn absent_worktree_hooks_spawn_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("demo"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let before = crate::proc::testkit::spawn_count();
    for event in [
        hooks::WorktreeHookEvent::Created,
        hooks::WorktreeHookEvent::Removed,
    ] {
        hooks::run_hook(&config.hooks, event, &created.marker, Duration::ZERO).unwrap();
    }
    assert_eq!(crate::proc::testkit::spawn_count(), before);
}

#[test]
fn protection_facts_filter_sidebar_own_and_count_user_panes() {
    let worktree = Path::new("/repo-worktrees/demo");
    let own = PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_own");
    let panes = vec![
        pane("terminal_side", Some("rimz-sidebar"), Some(worktree)),
        pane("terminal_outside", Some("zsh"), Some(Path::new("/repo"))),
        pane("terminal_own", Some("codex"), Some(worktree)),
    ];

    assert!(
        !protection_set_from_runtime(&panes, &[], Some(&own), Occupancy::Unproven)
            .protects(worktree)
    );

    let shell_dir = worktree.join("src");
    let agent = vec![pane("terminal_agent", Some("codex"), Some(worktree))];
    let shell = vec![pane("terminal_shell", Some("zsh"), Some(&shell_dir))];

    assert!(
        protection_set_from_runtime(&agent, &[], Some(&own), Occupancy::Unproven)
            .protects(worktree)
    );
    assert!(
        protection_set_from_runtime(&shell, &[], Some(&own), Occupancy::Unproven)
            .protects(worktree)
    );
}

#[test]
fn protection_facts_apply_agent_liveness_and_own_pane() {
    let worktree = Path::new("/repo-worktrees/demo");
    let own = PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_own");
    let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();

    assert!(
        protection_set_from_runtime(
            &[],
            &[agent(
                "inflight",
                Some("/repo/../repo-worktrees/demo"),
                None,
                now,
            )],
            Some(&own),
            Occupancy::Unproven,
        )
        .protects(worktree)
    );
    assert!(
        protection_set_from_runtime(
            &[],
            &[agent(
                "other-pane",
                Some("/repo-worktrees/demo/src"),
                Some("terminal_other"),
                now,
            )],
            Some(&own),
            Occupancy::Unproven,
        )
        .protects(worktree)
    );
    assert!(
        !protection_set_from_runtime(
            &[],
            &[agent(
                "own",
                Some("/repo-worktrees/demo"),
                Some("terminal_own"),
                now,
            )],
            Some(&own),
            Occupancy::Unproven,
        )
        .protects(worktree)
    );
    assert!(
        protection_set_from_runtime(
            &[],
            &[agent(
                "idle-live-unknown",
                Some("/repo-worktrees/demo"),
                None,
                now - std::time::Duration::from_secs(30),
            )],
            Some(&own),
            Occupancy::Unproven,
        )
        .protects(worktree)
    );
    #[cfg(target_os = "linux")]
    {
        let mut dead = agent("dead", Some("/repo-worktrees/demo"), None, now);
        dead.runtime_owner = Some(crate::RuntimeOwner::new(
            crate::RuntimeOwnerKind::Agent,
            "dead",
            u32::MAX,
            None,
        ));
        assert!(
            !protection_set_from_runtime(&[], &[dead], Some(&own), Occupancy::Unproven)
                .protects(worktree)
        );
    }
    let mut live = agent("live", Some("/repo-worktrees/demo"), None, now);
    live.runtime_owner = Some(crate::store::runtime::current_process_owner(
        crate::RuntimeOwnerKind::Agent,
        "live",
    ));
    assert!(
        protection_set_from_runtime(&[], &[live], Some(&own), Occupancy::Unproven)
            .protects(worktree)
    );
    assert!(
        !protection_set_from_runtime(
            &[],
            &[agent(
                "other-worktree",
                Some("/repo-worktrees/other"),
                None,
                now,
            )],
            Some(&own),
            Occupancy::Unproven,
        )
        .protects(worktree)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn runtime_protection_includes_realtime_process_cwd() {
    let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut live = agent("live", Some("/repo-worktrees/other"), None, now);
    live.runtime_owner = Some(crate::store::runtime::current_process_owner(
        crate::RuntimeOwnerKind::Agent,
        "live",
    ));

    let current =
        crate::utils::path::normalize_path_lexical(&std::env::current_dir().expect("current dir"));

    assert!(
        protection_set_from_runtime(&[], &[live], None, Occupancy::Unproven).protects(&current)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn runtime_protection_preserves_foreign_namespace_worktree_under_both_occupancies() {
    let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let worktree = Path::new("/repo-worktrees/foreign");
    let mut foreign = agent("foreign", Some("/repo-worktrees/foreign"), None, now);
    foreign.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::RuntimeOwnerKind::Agent,
        "foreign",
        999_999,
        Some(format!("ns:{current_ns}9:42")),
    ));
    for occupancy in [Occupancy::Unproven, Occupancy::ProvenLive] {
        assert!(
            protection_set_from_runtime(&[], std::slice::from_ref(&foreign), None, occupancy)
                .protects(worktree),
            "{occupancy:?}: foreign-namespace agent worktree must stay protected"
        );
    }
}

fn pane(raw: &str, command: Option<&str>, cwd: Option<&Path>) -> PaneRef {
    PaneRef {
        command: command.map(ToOwned::to_owned),
        cwd: cwd.map(|path| path.display().to_string()),
        ..PaneRef::from_id(PaneId::from_parts(crate::ids::MuxName::Zellij, raw))
    }
}

fn agent(
    id: &str,
    worktree_path: Option<&str>,
    raw_pane: Option<&str>,
    last_seen: jiff::Timestamp,
) -> AgentState {
    AgentState {
        name: Some(id.to_owned()),
        pane: raw_pane.map(|raw| pane(raw, Some("codex"), None)),
        worktree_path: worktree_path.map(ToOwned::to_owned),
        ..crate::testkit::agent_state("codex", id, last_seen)
    }
}

#[test]
fn resolve_trunk_follows_origin_head_before_main_and_master_by_exact_ref() {
    let resolved = |repo: &Path| {
        resolve_trunk(repo).map(|trunk| {
            let short = trunk.short_ref().to_owned();
            (trunk.default_branch, trunk.full_ref, short)
        })
    };
    let mut results = Vec::new();

    {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_test_repo(dir.path());
        git_run(&repo, ["branch", "develop"]).unwrap();
        git_run(&repo, ["update-ref", "refs/remotes/origin/develop", "HEAD"]).unwrap();
        git_run(
            &repo,
            [
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        )
        .unwrap();
        results.push((
            "origin_head_develop_with_local_develop_and_main",
            resolved(&repo),
        ));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_test_repo(dir.path());
        git_run(&repo, ["update-ref", "refs/remotes/origin/develop", "HEAD"]).unwrap();
        git_run(
            &repo,
            [
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        )
        .unwrap();
        results.push((
            "origin_head_develop_remote_only_with_local_main",
            resolved(&repo),
        ));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_test_repo(dir.path());
        git_run(&repo, ["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        git_run(
            &repo,
            [
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        )
        .unwrap();
        results.push(("normal_clone_main", resolved(&repo)));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_test_repo(dir.path());
        git_run(&repo, ["branch", "master"]).unwrap();
        results.push(("no_origin_main_before_master", resolved(&repo)));
        git_run(&repo, ["checkout", "-q", "master"]).unwrap();
        git_run(&repo, ["branch", "-D", "main"]).unwrap();
        results.push(("no_origin_master_only", resolved(&repo)));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_test_repo(dir.path());
        git_run(
            &repo,
            [
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/gone",
            ],
        )
        .unwrap();
        results.push((
            "dangling_origin_head_falls_through_to_main",
            resolved(&repo),
        ));
        git_run(&repo, ["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
        git_run(&repo, ["checkout", "-q", "--detach"]).unwrap();
        git_run(&repo, ["branch", "-D", "main"]).unwrap();
        results.push((
            "dangling_origin_head_falls_through_to_origin_main",
            resolved(&repo),
        ));
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_test_repo(dir.path());
        git_run(&repo, ["checkout", "-q", "-b", "topic"]).unwrap();
        git_run(&repo, ["branch", "-D", "main"]).unwrap();
        git_run(&repo, ["tag", "main"]).unwrap();
        results.push(("tag_only_main_resolves_none", resolved(&repo)));
        git_run(&repo, ["branch", "master"]).unwrap();
        results.push(("tag_main_falls_through_to_master", resolved(&repo)));
    }

    let expected = vec![
        (
            "origin_head_develop_with_local_develop_and_main",
            Some((
                "develop".to_owned(),
                "refs/heads/develop".to_owned(),
                "develop".to_owned(),
            )),
        ),
        (
            "origin_head_develop_remote_only_with_local_main",
            Some((
                "develop".to_owned(),
                "refs/remotes/origin/develop".to_owned(),
                "origin/develop".to_owned(),
            )),
        ),
        (
            "normal_clone_main",
            Some((
                "main".to_owned(),
                "refs/heads/main".to_owned(),
                "main".to_owned(),
            )),
        ),
        (
            "no_origin_main_before_master",
            Some((
                "main".to_owned(),
                "refs/heads/main".to_owned(),
                "main".to_owned(),
            )),
        ),
        (
            "no_origin_master_only",
            Some((
                "master".to_owned(),
                "refs/heads/master".to_owned(),
                "master".to_owned(),
            )),
        ),
        (
            "dangling_origin_head_falls_through_to_main",
            Some((
                "main".to_owned(),
                "refs/heads/main".to_owned(),
                "main".to_owned(),
            )),
        ),
        (
            "dangling_origin_head_falls_through_to_origin_main",
            Some((
                "main".to_owned(),
                "refs/remotes/origin/main".to_owned(),
                "origin/main".to_owned(),
            )),
        ),
        ("tag_only_main_resolves_none", None),
        (
            "tag_main_falls_through_to_master",
            Some((
                "master".to_owned(),
                "refs/heads/master".to_owned(),
                "master".to_owned(),
            )),
        ),
    ];
    assert_eq!(results, expected);
}

#[test]
fn comparison_and_landing_target_follow_origin_head_over_leftover_local_main() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    git_run(&repo, ["checkout", "-q", "-b", "develop"]).unwrap();
    let origin = dir.path().join("origin.git");
    git_run(&repo, ["clone", "--bare", ".", origin.to_str().unwrap()]).unwrap();
    git_run(&repo, ["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
    git_run(&repo, ["fetch", "origin"]).unwrap();
    git_run(
        &repo,
        [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/develop",
        ],
    )
    .unwrap();

    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("feat"),
        Some(WorktreeBase::Fresh),
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    assert_eq!(
        created.marker.base_branch.as_deref(),
        Some("origin/develop")
    );
    let wt = &created.marker.worktree_path;
    std::fs::write(wt.join("work.txt"), "done\n").unwrap();
    git_run(wt, ["add", "work.txt"]).unwrap();
    git_run(wt, ["commit", "-q", "-m", "work"]).unwrap();

    let plan = landing_plan(&repo, &config, "feat").unwrap();
    assert_eq!(plan.target, "develop");

    git_run(&repo, ["merge", "--ff-only", "feat"]).unwrap();
    let mut marker = created.marker.clone();
    marker.base_branch = Some("deleted-base".to_owned());
    let st = status(wt, &marker).unwrap();
    assert_eq!(st.target.as_deref(), Some("develop"));
    assert_eq!(st.landed, LandedVerdict::Landed);
}

#[test]
fn landed_proof_and_landing_plan_ignore_tag_named_like_trunk() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    git_run(&repo, ["checkout", "-q", "-b", "develop"]).unwrap();
    git_run(&repo, ["update-ref", "refs/remotes/origin/develop", "HEAD"]).unwrap();
    git_run(
        &repo,
        [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/develop",
        ],
    )
    .unwrap();

    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("feat"),
        Some(WorktreeBase::Head),
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let wt = &created.marker.worktree_path;
    std::fs::write(wt.join("work.txt"), "unlanded\n").unwrap();
    git_run(wt, ["add", "work.txt"]).unwrap();
    git_run(wt, ["commit", "-q", "-m", "unlanded work"]).unwrap();
    git_run(wt, ["tag", "develop", "HEAD"]).unwrap();

    let marker = &created.marker;
    assert_eq!(marker.base_branch.as_deref(), Some("develop"));

    let memo = LandedMemo::load(wt);
    let st = status(wt, marker).unwrap();
    assert_eq!(st.target.as_deref(), Some("develop"));
    assert_eq!(st.ahead, Some(1));
    assert_eq!(st.landed, LandedVerdict::Unlanded);
    assert!(!branch_landed(&repo, marker, &memo));

    let plan = landing_plan(&repo, &config, "feat").unwrap();
    assert_eq!(plan.target, "develop");

    let stacked = create(
        &repo,
        &config,
        Some("child"),
        Some(WorktreeBase::Explicit("feat".to_owned())),
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let child_wt = &stacked.marker.worktree_path;
    std::fs::write(child_wt.join("child.txt"), "child\n").unwrap();
    git_run(child_wt, ["add", "child.txt"]).unwrap();
    git_run(child_wt, ["commit", "-q", "-m", "child work"]).unwrap();
    let child_st = status(child_wt, &stacked.marker).unwrap();
    assert_eq!(child_st.target.as_deref(), Some("feat"));
    assert_eq!(child_st.ahead, Some(1));
    assert_eq!(child_st.landed, LandedVerdict::Unlanded);
}

#[test]
fn checkout_on_branch_if_cached_reads_only_warm_rows_without_spawning_git() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_test_repo(dir.path());
    let created = create(
        &repo,
        &test_worktree_config(dir.path()),
        Some("feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .unwrap();
    let now = Instant::now();

    let before_cold = crate::proc::testkit::spawn_count();
    assert_eq!(
        checkout_on_branch_if_cached_at(&repo, "feat", now),
        None,
        "cold cache must return None without spawning git"
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - before_cold,
        0,
        "cold cache must not spawn git"
    );

    let _ = worktree_rows_cached_at(&repo, now).unwrap();

    let before_warm = crate::proc::testkit::spawn_count();
    assert_eq!(
        checkout_on_branch_if_cached_at(&repo, "feat", now),
        Some(created.marker.worktree_path.clone()),
        "warm cache must return the matching branch checkout"
    );
    assert_eq!(
        checkout_on_branch_if_cached_at(&repo, "missing-branch", now),
        None
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - before_warm,
        0,
        "warm cache read must not spawn git"
    );

    let before_expired = crate::proc::testkit::spawn_count();
    assert_eq!(
        checkout_on_branch_if_cached_at(&repo, "feat", now + OWNED_WORKTREE_ROWS_TTL),
        None,
        "expired cache must return None without spawning git"
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - before_expired,
        0,
        "expired cache read must not spawn git"
    );
}

#[test]
fn worktree_state_word_formats_landed_unlanded_unknown_dirty_and_external() {
    let cases = [
        (
            WorktreeStateWord {
                landed: LandedVerdict::Landed,
                dirty: false,
                external: false,
            },
            "landed",
            vec![],
            "landed",
        ),
        (
            WorktreeStateWord {
                landed: LandedVerdict::Unlanded,
                dirty: false,
                external: false,
            },
            "unlanded",
            vec![],
            "unlanded",
        ),
        (
            WorktreeStateWord {
                landed: LandedVerdict::Unknown,
                dirty: false,
                external: false,
            },
            "unknown",
            vec![],
            "unknown",
        ),
        (
            WorktreeStateWord {
                landed: LandedVerdict::Landed,
                dirty: true,
                external: false,
            },
            "landed",
            vec!["· dirty"],
            "landed · dirty",
        ),
        (
            WorktreeStateWord {
                landed: LandedVerdict::Unlanded,
                dirty: false,
                external: true,
            },
            "unlanded",
            vec!["· external"],
            "unlanded · external",
        ),
        (
            WorktreeStateWord {
                landed: LandedVerdict::Unknown,
                dirty: true,
                external: true,
            },
            "unknown",
            vec!["· dirty", "· external"],
            "unknown · dirty · external",
        ),
    ];

    for (word, expected_base, expected_suffixes, expected_text) in cases {
        assert_eq!(word.base_word(), expected_base);
        assert_eq!(word.suffixes(), expected_suffixes);
        assert_eq!(word.to_string(), expected_text);
    }
}

#[test]
fn delete_branch_handles_merged_squash_unlanded_missing_and_checked_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let main_oid = resolve_base_commit(&repo, "main").expect("main oid");
    let marker_for = |branch: &str| WorktreeMarker {
        version: MARKER_VERSION,
        name: branch.to_owned(),
        branch: branch.to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr: None,
        base_ref: main_oid.clone(),
        repo_root: repo.clone(),
        worktree_path: dir.path().join("worktrees").join(branch),
        created_at: at(100),
        loop_fire: None,
        external: None,
        pr_head: None,
    };
    let branch_exists = |branch: &str| {
        git_run(
            &repo,
            [
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok()
    };
    let memo = LandedMemo::load(&repo);

    git_run(&repo, ["checkout", "-b", "merged"]).expect("checkout merged");
    commit_merge_file(&repo, "merged.txt", "merged\n");
    git_run(&repo, ["checkout", "main"]).expect("checkout main");
    git_run(&repo, ["merge", "--ff-only", "merged"]).expect("ff merge");
    assert_eq!(
        delete_branch(&repo, &marker_for("merged"), false, &memo).expect("delete merged"),
        BranchDeletion::Deleted
    );
    assert!(!branch_exists("merged"));

    git_run(&repo, ["checkout", "-b", "squashed"]).expect("checkout squashed");
    commit_merge_file(&repo, "squashed.txt", "squashed\n");
    git_run(&repo, ["checkout", "main"]).expect("checkout main");
    git_run(&repo, ["merge", "--squash", "squashed"]).expect("squash");
    git_run(&repo, ["commit", "-m", "squash"]).expect("commit squash");
    assert!(!is_ancestor(&repo, "squashed", "main"));
    assert_eq!(
        delete_branch(&repo, &marker_for("squashed"), false, &memo).expect("delete squashed"),
        BranchDeletion::Deleted
    );
    assert!(!branch_exists("squashed"));

    git_run(&repo, ["checkout", "-b", "unlanded"]).expect("checkout unlanded");
    commit_merge_file(&repo, "unlanded.txt", "unlanded\n");
    git_run(&repo, ["checkout", "main"]).expect("checkout main");
    assert_eq!(
        delete_branch(&repo, &marker_for("unlanded"), false, &memo).expect("keep unlanded"),
        BranchDeletion::KeptUnmerged
    );
    assert!(branch_exists("unlanded"));
    assert_eq!(
        delete_branch(&repo, &marker_for("unlanded"), true, &memo).expect("force delete unlanded"),
        BranchDeletion::Deleted
    );
    assert!(!branch_exists("unlanded"));

    assert_eq!(
        delete_branch(&repo, &marker_for("already-gone"), false, &memo)
            .expect("already gone unforced"),
        BranchDeletion::Deleted
    );
    assert_eq!(
        delete_branch(&repo, &marker_for("already-gone"), true, &memo)
            .expect("already gone forced"),
        BranchDeletion::Deleted
    );

    let held_path = dir.path().join("held-worktree");
    git_run(
        &repo,
        [
            "worktree",
            "add",
            "-b",
            "held",
            held_path.to_str().expect("utf8 path"),
            "main",
        ],
    )
    .expect("add held worktree");
    let forced_err = delete_branch(&repo, &marker_for("held"), true, &memo)
        .expect_err("forced delete on checked-out branch must fail");
    assert!(
        matches!(forced_err, WorktreeErr::Git { .. }),
        "expected Git error, got {forced_err:?}"
    );
    assert!(branch_exists("held"));
    let unforced_err = delete_branch(&repo, &marker_for("held"), false, &memo)
        .expect_err("unforced delete on checked-out branch must fail");
    assert!(
        matches!(unforced_err, WorktreeErr::Git { .. }),
        "expected Git error, got {unforced_err:?}"
    );
    assert!(branch_exists("held"));
}

#[test]
fn worktree_signal_payloads_match_exact_json_for_created_and_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("state");
    let runtime = dir.path().join("runtime");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&repo);
    let paths = crate::StatePaths::under(workspace_id.clone(), &state).expect("paths");
    let runtime_paths =
        crate::RuntimePaths::under(workspace_id.clone(), &runtime).expect("runtime");
    let store = crate::Store::open(paths, runtime_paths).expect("store");
    let ws = ResolvedWorkspace {
        workspace_id,
        project_root: repo.clone(),
        cwd_project_root: Some(repo.clone()),
        root_class: RootClass::Repo,
        worktree_root: repo.clone(),
        worktree_branch: None,
        session_name: "rimz-test".to_owned(),
        mux_hint: None,
    };
    let plain_path = dir.path().join("worktrees/feat-demo");
    let pr_path = dir.path().join("worktrees/pr-42");

    emit_worktree_created(
        &store,
        &ws,
        &WorktreeMarker {
            version: MARKER_VERSION,
            name: "feat-demo".to_owned(),
            branch: "feat/demo".to_owned(),
            base_branch: Some("main".to_owned()),
            from_pr: None,
            base_ref: "abc1234".to_owned(),
            repo_root: repo.clone(),
            worktree_path: plain_path.clone(),
            created_at: at(100),
            loop_fire: None,
            external: None,
            pr_head: None,
        },
    );
    emit_worktree_created(
        &store,
        &ws,
        &WorktreeMarker {
            version: MARKER_VERSION,
            name: "pr-42".to_owned(),
            branch: "feature".to_owned(),
            base_branch: None,
            from_pr: Some(42),
            base_ref: "def5678".to_owned(),
            repo_root: repo.clone(),
            worktree_path: pr_path.clone(),
            created_at: at(101),
            loop_fire: None,
            external: None,
            pr_head: None,
        },
    );

    let retire = |removed: &RemovalOutcome| retire_removal(&store, removed, "rimz-test");
    let _ = retire(&RemovalOutcome {
        repo_root: repo.clone(),
        from_pr: None,
        worktree_name: "feat-demo".to_owned(),
        branch: "feat/demo".to_owned(),
        removed_path: plain_path.clone(),
        branch_deletion: BranchDeletion::Deleted,
        branch_tip: None,
        target: None,
    });
    let _ = retire(&RemovalOutcome {
        repo_root: repo.clone(),
        from_pr: Some(42),
        worktree_name: "pr-42".to_owned(),
        branch: "feature".to_owned(),
        removed_path: pr_path.clone(),
        branch_deletion: BranchDeletion::KeptUnmerged,
        branch_tip: None,
        target: None,
    });

    let payloads: Vec<String> = store
        .read_events()
        .expect("read events")
        .into_iter()
        .filter(|event| event.method == "signal.emit")
        .map(|event| event.params.get().to_owned())
        .collect();
    let repo_json = serde_json::to_string(&repo.to_string_lossy()).unwrap();
    let plain_json = serde_json::to_string(&plain_path.to_string_lossy()).unwrap();
    let pr_json = serde_json::to_string(&pr_path.to_string_lossy()).unwrap();
    assert_eq!(
        payloads,
        vec![
            format!(
                r#"{{"name":"worktree.created","payload":{{"base":"main","branch":"feat/demo","name":"feat-demo","path":{plain_json},"repo":{repo_json}}},"source":"worktree"}}"#
            ),
            format!(
                r#"{{"name":"worktree.created","payload":{{"base":"def5678","branch":"feature","from_pr":42,"name":"pr-42","path":{pr_json},"repo":{repo_json}}},"source":"worktree"}}"#
            ),
            format!(
                r#"{{"name":"worktree.removed","payload":{{"branch":"feat/demo","branch_deleted":true,"name":"feat-demo","path":{plain_json},"repo":{repo_json}}},"source":"worktree"}}"#
            ),
            format!(
                r#"{{"name":"worktree.removed","payload":{{"branch":"feature","branch_deleted":false,"from_pr":42,"name":"pr-42","path":{pr_json},"repo":{repo_json}}},"source":"worktree"}}"#
            ),
        ]
    );
}

#[test]
fn create_handles_existing_plain_and_managed_directories_with_and_without_reuse() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());

    let plain_path = worktree_path(&repo, &config, "plain").expect("plain path");
    std::fs::create_dir_all(&plain_path).expect("create plain dir");
    let plain_reuse = create(
        &repo,
        &config,
        Some("plain"),
        None,
        None,
        true,
        LaunchBase::Configured,
    )
    .expect_err("plain dir with reuse must return Unmarked");
    assert!(
        matches!(
            plain_reuse,
            WorktreeErr::Unmarked { ref name, ref path } if name == "plain" && path == &plain_path
        ),
        "expected Unmarked, got {plain_reuse:?}"
    );
    let plain_fresh = create(
        &repo,
        &config,
        Some("plain"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect_err("plain dir without reuse must return Exists");
    assert!(
        matches!(
            plain_fresh,
            WorktreeErr::Exists { ref name, ref path } if name == "plain" && path == &plain_path
        ),
        "expected Exists, got {plain_fresh:?}"
    );

    let managed = create(
        &repo,
        &config,
        Some("managed"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create managed");
    let reused = create(
        &repo,
        &config,
        Some("managed"),
        None,
        None,
        true,
        LaunchBase::Configured,
    )
    .expect("reuse managed");
    assert!(reused.reused);
    assert_eq!(reused.marker, managed.marker);
    assert_eq!((reused.included, reused.linked), (0, 0));

    let managed_fresh = create(
        &repo,
        &config,
        Some("managed"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect_err("managed dir without reuse must return Exists");
    assert!(
        matches!(
            managed_fresh,
            WorktreeErr::Exists { ref name, ref path }
                if name == "managed" && path == &managed.marker.worktree_path
        ),
        "expected Exists, got {managed_fresh:?}"
    );
}

#[test]
fn team_network_fetch_sets_terminal_prompt_zero_and_c_locale() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, _origin, _local, tip) = init_remote_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let env_log = dir.path().join("uploadpack-env.log");
    let uploadpack = dir.path().join("upload-pack.sh");
    std::fs::write(
        &uploadpack,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"${{GIT_TERMINAL_PROMPT-}}\" \"${{LC_ALL-}}\" >> '{}'\nexec git upload-pack \"$@\"\n",
            env_log.display()
        ),
    )
    .expect("write uploadpack");
    std::fs::set_permissions(&uploadpack, std::fs::Permissions::from_mode(0o755))
        .expect("chmod uploadpack");
    git_run(
        &repo,
        [
            "config",
            "remote.origin.uploadpack",
            uploadpack.to_str().expect("utf8 path"),
        ],
    )
    .expect("configure uploadpack");

    let mut frame_env = std::collections::BTreeMap::from([
        (
            "PATH".to_owned(),
            crate::utils::env::var_os("PATH")
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        ),
        ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "1".to_owned()),
        ("LC_ALL".to_owned(), "not-a-locale".to_owned()),
    ]);
    if let Some(tmpdir) = crate::utils::env::var_os("TMPDIR") {
        frame_env.insert("TMPDIR".to_owned(), tmpdir.to_string_lossy().into_owned());
    }

    let created = crate::utils::env::with_frame(frame_env, repo.clone(), || {
        create(
            &repo,
            &config,
            Some("demo"),
            None,
            None,
            false,
            LaunchBase::Team,
        )
    })
    .expect("team create");
    assert!(created.trunk_fetch.is_none(), "{:?}", created.trunk_fetch);
    assert_eq!(created.marker.base_ref, tip);
    let recorded = std::fs::read_to_string(&env_log).expect("read uploadpack env log");
    assert_eq!(recorded.lines().collect::<Vec<_>>(), vec!["0|C", "0|C"]);
}

#[test]
fn bounded_git_timeout_formats_elapsed_seconds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());

    let zero_err = resolve_trunk_bounded(&repo, Duration::ZERO)
        .expect_err("zero timeout must return a timeout error");
    assert!(
        matches!(&zero_err, WorktreeErr::Git { stderr, .. } if stderr == "timed out after 0s"),
        "expected timed out after 0s, got {zero_err:?}"
    );

    let rev_parse_err = {
        let _timeout = crate::proc::replay::timeout_matching(|_, args| {
            args.iter().any(|arg| arg == "rev-parse")
        });
        resolve_trunk_bounded(&repo, Duration::from_secs(7))
            .expect_err("timed-out rev-parse must return a timeout error")
    };
    assert!(
        matches!(&rev_parse_err, WorktreeErr::Git { stderr, .. } if stderr == "timed out after 7s"),
        "expected timed out after 7s, got {rev_parse_err:?}"
    );
}

#[test]
fn remove_persists_landed_proof_on_success_and_refusal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let memo_path = repo.join(".git/rimz-landed-memo.json");
    let run_remove = |name: &str, path: &Path| {
        remove(&repo, &config, name, path, false, &ProtectionSet::default())
    };
    let read_memo = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(&memo_path).expect("memo file"))
            .expect("memo json")
    };

    let unlanded = create(
        &repo,
        &config,
        Some("unlanded"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create unlanded");
    commit_merge_file(&unlanded.marker.worktree_path, "wip.txt", "wip\n");
    let main_oid = git_stdout(&repo, ["rev-parse", "main"]).expect("main oid");
    let unlanded_oid =
        git_stdout(&unlanded.marker.worktree_path, ["rev-parse", "HEAD"]).expect("unlanded oid");
    assert!(!memo_path.exists());

    let refused = run_remove("unlanded", &unlanded.marker.worktree_path)
        .expect_err("unlanded worktree must be refused");
    assert!(
        matches!(
            refused,
            WorktreeErr::Unlanded {
                ref name,
                ahead: 1,
                ..
            } if name == "unlanded"
        ),
        "expected Unlanded refusal, got {refused:?}"
    );
    let refused_memo = read_memo();
    let refused_key = format!("{main_oid}:{unlanded_oid}");
    assert_eq!(
        refused_memo["entries"][&refused_key]["landed"],
        serde_json::json!(false),
        "{refused_memo}"
    );
    assert_eq!(
        refused_memo["entries"][&refused_key]["ahead"],
        serde_json::json!(1),
        "{refused_memo}"
    );

    std::fs::remove_file(&memo_path).expect("clear memo before removal case");
    let landed = create(
        &repo,
        &config,
        Some("landed"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create landed");
    commit_merge_file(&landed.marker.worktree_path, "done.txt", "done\n");
    git_run(&repo, ["merge", "--squash", "landed"]).expect("squash landed");
    git_run(&repo, ["commit", "-m", "squash landed"]).expect("commit squash");
    let main_oid = git_stdout(&repo, ["rev-parse", "main"]).expect("main oid");
    let landed_oid =
        git_stdout(&landed.marker.worktree_path, ["rev-parse", "HEAD"]).expect("landed oid");
    assert!(!memo_path.exists());

    let outcome = run_remove("landed", &landed.marker.worktree_path)
        .expect("squash-landed worktree should be removed");
    assert_eq!(outcome.branch_deletion(), BranchDeletion::Deleted);
    assert!(!landed.marker.worktree_path.exists());
    let removed_memo = read_memo();
    let removed_key = format!("{main_oid}:{landed_oid}");
    assert_eq!(
        removed_memo["entries"][&removed_key]["landed"],
        serde_json::json!(true),
        "{removed_memo}"
    );
    assert_eq!(
        removed_memo["entries"][&removed_key]["ahead"],
        serde_json::json!(1),
        "{removed_memo}"
    );
}

#[test]
fn land_keeps_stacked_branch_refs_when_update_refs_is_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    git_run(&repo, ["config", "rebase.updateRefs", "true"]).expect("enable updateRefs");
    let created = create(
        &repo,
        &config,
        Some("feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat");
    let feat_path = &created.marker.worktree_path;
    commit_merge_file(feat_path, "first.txt", "first\n");
    let stacked_oid = git_stdout(feat_path, ["rev-parse", "HEAD"]).expect("stacked oid");
    git_run(feat_path, ["branch", "stacked", &stacked_oid]).expect("create stacked branch");
    commit_merge_file(feat_path, "second.txt", "second\n");
    commit_merge_file(&repo, "trunk.txt", "trunk\n");

    let plan = landing_plan(&repo, &config, "feat").expect("landing plan");
    let merged = land(&plan, &ProtectionSet::default()).expect("land feat");

    assert_eq!(
        git_stdout(&repo, ["rev-parse", "main"]).expect("main oid"),
        merged.head
    );
    assert_ne!(
        git_stdout(&repo, ["rev-parse", "feat~1"]).expect("rebased first"),
        stacked_oid
    );
    assert_eq!(
        git_stdout(&repo, ["rev-parse", "stacked"]).expect("stacked after land"),
        stacked_oid
    );
}

#[test]
fn land_conflicted_rebase_omits_carriage_returns_and_dead_rebase_hints() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat");
    let feat_path = &created.marker.worktree_path;
    commit_merge_file(feat_path, "README.md", "feature\n");
    commit_merge_file(&repo, "README.md", "main\n");

    let plan = landing_plan(&repo, &config, "feat").expect("landing plan");
    let err = land(&plan, &ProtectionSet::default()).expect_err("conflicting rebase fails");
    let WorktreeErr::RebaseFailed { stderr, .. } = err else {
        panic!("expected RebaseFailed, got {err:?}");
    };
    assert!(
        !stderr.is_empty(),
        "conflict detail must remain: {stderr:?}"
    );
    assert!(
        !stderr.contains('\r'),
        "stderr must not hold raw carriage returns: {stderr:?}"
    );
    assert!(
        !stderr.contains("git rebase --continue")
            && !stderr.contains("git rebase --abort")
            && !stderr.contains("git rebase --skip")
            && !stderr.contains("hint:"),
        "stderr must not carry dead rebase recovery hints: {stderr:?}"
    );
    assert!(
        !repository_operation_in_progress(feat_path),
        "failed rebase is aborted cleanly"
    );
}

#[test]
fn land_pre_rebase_hook_failure_returns_rebase_failed_with_hook_stderr() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat");
    commit_merge_file(&created.marker.worktree_path, "feat.txt", "feature\n");
    commit_merge_file(&repo, "trunk.txt", "trunk\n");

    let hooks_dir = dir.path().join("hooks");
    std::fs::create_dir_all(&hooks_dir).expect("create hooks dir");
    let hook = hooks_dir.join("pre-rebase");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'blocked by pre-rebase hook' >&2\nexit 1\n",
    )
    .expect("write pre-rebase hook");
    let mut perms = std::fs::metadata(&hook)
        .expect("hook metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&hook, perms).expect("chmod pre-rebase hook");
    git_run(
        &repo,
        [
            "config",
            "core.hooksPath",
            hooks_dir.to_str().expect("hooks dir str"),
        ],
    )
    .expect("set core.hooksPath");

    let plan = landing_plan(&repo, &config, "feat").expect("landing plan");
    let err = land(&plan, &ProtectionSet::default()).expect_err("pre-rebase hook fails");
    let WorktreeErr::RebaseFailed { stderr, .. } = err else {
        panic!("expected RebaseFailed, got {err:?}");
    };
    assert!(
        stderr.contains("blocked by pre-rebase hook"),
        "hook stderr should be preserved: {stderr:?}"
    );
    assert!(
        !stderr.contains('\r'),
        "stderr must not hold CR: {stderr:?}"
    );
}

#[test]
fn clean_rebase_stderr_strips_progress_rewrites_and_git_hints() {
    let raw = "Rebasing (1/2)\rRebasing (2/2)\rerror: could not apply abc123... feat\r\n\
hint: Resolve all conflicts manually, mark them as resolved with\n\
hint: \"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\n\
hint: To abort and get back to the state before \"git rebase\", run \"git rebase --abort\".\n\
Could not apply abc123... feat\n\
Rebasing (2/2)\r";
    assert_eq!(
        clean_rebase_stderr(raw),
        "error: could not apply abc123... feat\nCould not apply abc123... feat"
    );
}

#[test]
fn sweep_retains_per_worktree_failure_and_reclaims_remaining_candidates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let alpha = create(
        &repo,
        &config,
        Some("alpha"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create alpha");
    let beta = create(
        &repo,
        &config,
        Some("beta"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create beta");
    git_run(
        &repo,
        [
            "worktree",
            "lock",
            alpha.marker.worktree_path.to_str().expect("alpha path"),
        ],
    )
    .expect("lock alpha");
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&repo);
    let paths = crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();

    let sweep = sweep_owned(
        &repo,
        &ProtectionSet::default(),
        &store,
        "test",
        false,
        &config.hooks,
    )
    .expect("sweep returns report with per-worktree failure");

    assert_eq!(sweep.failed.len(), 1, "{sweep:?}");
    assert_eq!(sweep.failed[0].path, alpha.marker.worktree_path);
    assert!(alpha.marker.worktree_path.exists());
    assert_eq!(sweep.removed.len(), 1, "{sweep:?}");
    assert_eq!(sweep.removed[0].name, "beta");
    assert!(!beta.marker.worktree_path.exists());
}

#[test]
fn delete_branch_keeps_unlanded_branch_when_landed_tag_shares_its_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat");
    git_run(&repo, ["tag", "feat", "refs/heads/main"]).expect("tag feat at main");
    commit_merge_file(&created.marker.worktree_path, "unlanded.txt", "work\n");
    let unlanded_tip =
        git_stdout(&created.marker.worktree_path, ["rev-parse", "HEAD"]).expect("feat tip");
    git_run(
        &repo,
        [
            "worktree",
            "remove",
            "--force",
            created
                .marker
                .worktree_path
                .to_str()
                .expect("worktree path"),
        ],
    )
    .expect("remove worktree checkout");

    let memo = LandedMemo::load(&repo);
    let outcome = delete_branch(&repo, &created.marker, false, &memo).expect("delete_branch");
    assert_eq!(outcome, BranchDeletion::KeptUnmerged);
    assert_eq!(
        git_stdout(&repo, ["rev-parse", "refs/heads/feat"]).expect("branch survives"),
        unlanded_tip
    );
}

#[test]
fn land_rebases_onto_target_branch_not_same_named_tag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let created = create(
        &repo,
        &config,
        Some("feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat");
    git_run(&repo, ["tag", "main", "refs/heads/main"]).expect("tag main at initial commit");
    git_run(&repo, ["tag", "feat", "refs/heads/main"]).expect("tag feat at initial commit");
    commit_merge_file(&repo, "main-only.txt", "from main\n");
    commit_merge_file(&created.marker.worktree_path, "feat.txt", "from feat\n");

    let plan = landing_plan(&repo, &config, "feat").expect("landing plan");
    assert_eq!(plan.target, "main");
    land(&plan, &ProtectionSet::default()).expect("land onto refs/heads/main");

    assert!(repo.join("main-only.txt").exists());
    assert!(repo.join("feat.txt").exists());
}

#[test]
fn checkout_comparison_ref_prefers_base_branch_over_same_named_tag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let base_tree = create(
        &repo,
        &config,
        Some("base-feat"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create base-feat");
    commit_merge_file(&base_tree.marker.worktree_path, "base.txt", "base\n");

    let child = create(
        &repo,
        &config,
        Some("child"),
        Some(WorktreeBase::Explicit("base-feat".to_owned())),
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create child from base-feat");
    git_run(&repo, ["tag", "base-feat", "refs/heads/main"]).expect("tag base-feat at main");
    let memo = LandedMemo::load(&repo);
    let trunk = resolve_trunk(&child.marker.worktree_path);
    let comparison = checkout_comparison_ref(
        &child.marker.worktree_path,
        Some(&child.marker),
        trunk.as_ref(),
        &memo,
    )
    .expect("comparison ref");
    assert_eq!(comparison.display, "base-feat");
    assert_eq!(comparison.git_ref, "refs/heads/base-feat");
    let child_status = status(&child.marker.worktree_path, &child.marker).expect("status");
    assert_eq!(child_status.landed, LandedVerdict::Landed);

    let plan =
        landing_plan(&repo, &config, "child").expect("landing plan resolves base-feat branch");
    assert_eq!(plan.target, "base-feat");

    git_run(&repo, ["tag", "v1.0", "refs/heads/main"]).expect("tag v1.0");
    let mut tag_marker = child.marker.clone();
    tag_marker.base_branch = Some("v1.0".to_owned());
    let tag_comparison = checkout_comparison_ref(
        &child.marker.worktree_path,
        Some(&tag_marker),
        trunk.as_ref(),
        &memo,
    )
    .expect("explicit tag base still resolves");
    assert_eq!(tag_comparison.display, "v1.0");
    assert_eq!(tag_comparison.git_ref, "v1.0");
}

#[test]
fn stale_base_ignores_same_named_tags_on_branch_and_upstream() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let origin = dir.path().join("origin.git");
    git_run(&repo, ["clone", "--bare", ".", origin.to_str().unwrap()]).expect("bare origin");
    git_run(&repo, ["remote", "add", "origin", origin.to_str().unwrap()]).expect("add origin");
    for index in 1..=3 {
        git_run(
            &repo,
            ["commit", "--allow-empty", "-m", &format!("c{index}")],
        )
        .expect("commit");
    }
    git_run(&repo, ["push", "-u", "origin", "main"]).expect("push main");
    git_run(&repo, ["tag", "main", "refs/heads/main~3"]).expect("tag main at c0");
    git_run(&repo, ["tag", "origin/main", "refs/heads/main~1"]).expect("tag origin/main at c2");

    let level = create(
        &repo,
        &config,
        Some("level"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create while level");
    assert_eq!(level.stale_base, None);

    git_run(&repo, ["reset", "--hard", "refs/remotes/origin/main~1"]).expect("step main back");
    let behind = create(
        &repo,
        &config,
        Some("behind"),
        None,
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create while behind");
    assert_eq!(
        behind.stale_base,
        Some(StaleBase {
            branch: "main".to_owned(),
            upstream: "origin/main".to_owned(),
            behind: 1,
        })
    );
}

#[test]
fn land_from_fresh_remote_base_ignores_same_named_tags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = init_test_repo(dir.path());
    let config = test_worktree_config(dir.path());
    let origin = dir.path().join("origin.git");
    git_run(&repo, ["clone", "--bare", ".", origin.to_str().unwrap()]).expect("bare origin");
    git_run(&repo, ["remote", "add", "origin", origin.to_str().unwrap()]).expect("add origin");
    git_run(&repo, ["push", "-u", "origin", "main"]).expect("push main");
    git_run(
        &repo,
        [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )
    .expect("set origin/HEAD");
    git_run(&repo, ["tag", "main", "refs/heads/main"]).expect("tag main");
    git_run(&repo, ["tag", "origin/main", "refs/heads/main"]).expect("tag origin/main");

    let created = create(
        &repo,
        &config,
        Some("feat"),
        Some(WorktreeBase::Fresh),
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat from fresh");
    assert_eq!(created.marker.base_branch.as_deref(), Some("origin/main"));
    commit_merge_file(&repo, "main-only.txt", "from main\n");
    commit_merge_file(&created.marker.worktree_path, "feat.txt", "from feat\n");

    let plan = landing_plan(&repo, &config, "feat").expect("landing plan");
    assert_eq!(plan.target, "main");
    land(&plan, &ProtectionSet::default()).expect("land tracked fresh tree");
    assert!(repo.join("main-only.txt").exists());
    assert!(repo.join("feat.txt").exists());

    git_run(&repo, ["branch", "--unset-upstream", "main"]).expect("unset main upstream");
    let untracked = create(
        &repo,
        &config,
        Some("feat-untracked"),
        Some(WorktreeBase::Fresh),
        None,
        false,
        LaunchBase::Configured,
    )
    .expect("create feat-untracked from fresh");
    commit_merge_file(
        &untracked.marker.worktree_path,
        "untracked.txt",
        "from untracked\n",
    );

    let fallback_plan =
        landing_plan(&repo, &config, "feat-untracked").expect("landing plan via trunk fallback");
    assert_eq!(fallback_plan.target, "main");
    land(&fallback_plan, &ProtectionSet::default()).expect("land via trunk fallback");
    assert!(repo.join("untracked.txt").exists());
}
