use super::*;
use rimz::launcher::relaunch::relaunch_action;

#[test]
fn restarting_peer_fails_only_its_open_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = rimz::WorkspaceId::from_project_root(dir.path());
    let store = rimz::Store::open(
        rimz::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
        rimz::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let mut peer = rimz::testkit::agent_state("claude", "peer", jiff::Timestamp::now());
    peer.launch_id = Some("peer-launch".into());
    peer.launched_by = Some(rimz::agents::LaunchedBy {
        kind: peer.kind.clone(),
        agent_id: "launcher".into(),
    });
    let adapter = rimz::agents::find_definition("claude").unwrap();
    let record = rimz::harness::run::create_peer_prompt(
        store.paths(),
        &peer,
        None,
        adapter,
        "task",
        dir.path(),
        rimz::store::run::ReportTo::Launcher,
    )
    .unwrap()
    .unwrap();
    rimz::harness::run::record_lifecycle(
        store.paths(),
        &record.run_id,
        "claude",
        &rimz::agents::AgentLifecycleObservation::new(
            Some(peer.agent_id.clone()),
            rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
        None,
        || None,
    )
    .unwrap();
    // The seat's team run stays open for the session that holds it next.
    let mut team = rimz::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        peer.kind.clone(),
        PermissionMode::Auto,
        "ship the feature".to_owned(),
        dir.path().to_path_buf(),
    );
    team.team = Some(rimz::store::run::TeamRun {
        launch_id: "peer-launch".into(),
        instance: "forge#x".parse().unwrap(),
    });
    rimz::harness::run::create(store.paths(), &team).unwrap();
    settle_peer_before_restart(&store, &peer).unwrap();
    let failed = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    assert_eq!(failed.status, rimz::store::run::RunStatus::Failed);
    assert_eq!(failed.failure_tail.as_deref(), Some("peer restarted"));
    assert!(
        failed.report_message_id.is_none(),
        "failed turn remains eligible for the fleet reporter"
    );
    settle_peer_before_restart(&store, &peer).unwrap();
    let mut runs = rimz::harness::run::list(store.paths()).unwrap();
    runs.sort_by_key(|run| run.team.is_some());
    assert_eq!(runs, vec![failed, team]);
}

fn child_run(child: &AgentState) -> rimz::store::run::RunRecord {
    let mut run = rimz::store::run::RunRecord::new(
        rimz::ids::WorkspaceId::from_project_root(Path::new("/tmp")),
        child.kind.clone(),
        PermissionMode::Auto,
        "task".to_owned(),
        PathBuf::from("/tmp"),
    );
    run.agent_id = Some(child.agent_id.clone());
    run
}

#[test]
fn newest_child_run_requires_kind_and_present_names() {
    let child = AgentState::stub("codex", "child", rimz::agents::AgentStatus::Success);
    let mut run = child_run(&child);
    run.agent_id = None;
    assert!(newest_run_for_child(&[run.clone()], &child).is_none());
    run.agent_id = Some(child.agent_id.clone());
    assert!(newest_run_for_child(&[run.clone()], &child).is_some());
    run.kind = rimz::ids::AgentKind::new_unchecked("claude");
    assert!(newest_run_for_child(&[run], &child).is_none());
}

#[test]
fn interrupted_reads_a_working_paused_or_asking_row_and_not_one_at_rest() {
    use rimz::agents::AgentStatus;
    let now = jiff::Timestamp::now();
    for (status, expected) in [
        (AgentStatus::Running, true),
        (AgentStatus::Waiting, true),
        (AgentStatus::Paused, true),
        (AgentStatus::Idle, false),
        (AgentStatus::Success, false),
        (AgentStatus::Failed, false),
    ] {
        let agent = AgentState::stub("claude", "a", status);
        assert_eq!(interrupted(&agent, now), expected, "{status:?}");
    }
}

#[test]
fn account_flag_takes_an_account_in_the_session_pool_and_refuses_others() {
    let agent = AgentState {
        login: Some("personal".parse().expect("login name")),
        name: Some("x".to_owned()),
        ..rimz::testkit::agent_state("claude", "session-1", jiff::Timestamp::now())
    };
    let config: rimz::config::AccountsConfig = toml::from_str(
        "[claude.work]\nhome = \"/srv/claude-work\"\nhistory = \"standalone\"\n\
         [claude.personal]\nhome = \"/srv/claude-personal\"\n\
         [claude.team]\nhome = \"/srv/claude-team\"\n",
    )
    .expect("accounts toml");
    let name = |name: &str| -> rimz::ids::LoginName { name.parse().expect("login name") };
    let resolve = |flag: &str, resumes: bool| {
        let target = name(flag);
        rimz::harness::resume::relaunch_login(&agent, Some(&target), resumes, &config)
            .map(|login| (!login.is_default()).then(|| login.name().clone()))
            .map_err(|error| match error {
                rimz::harness::resume::RelaunchLoginErr::Mismatch(mismatch) => {
                    anyhow::anyhow!("restart refused: {mismatch}")
                }
                other => other.into(),
            })
    };

    assert_eq!(resolve("team", true).unwrap(), Some(name("team")));
    assert_eq!(resolve("default", true).unwrap(), None);
    let err = resolve("work", true).unwrap_err();
    assert_eq!(
        err.to_string(),
        "restart refused: @x's session belongs to claude account `personal`, and `work` keeps \
         its history apart, so the session cannot resume there; pass an account that shares \
         `personal`'s history, or `personal` itself"
    );
    assert!(!err.to_string().contains("accounts use"));
    // A fresh fallback resumes nothing, so the pool does not bind it.
    assert_eq!(resolve("work", false).unwrap(), Some(name("work")));
    let unknown = resolve("nobody", true).unwrap_err();
    assert_eq!(
        unknown.to_string(),
        rimz::agents::session_login(&agent.kind, Some(&name("nobody")), &config)
            .unwrap_err()
            .to_string()
    );
}

#[test]
fn relaunch_keeps_the_sessions_own_account_and_refuses_an_undeclared_one() {
    let agent = AgentState {
        login: Some("personal".parse().expect("login name")),
        name: Some("x".to_owned()),
        ..rimz::testkit::agent_state("claude", "session-1", jiff::Timestamp::now())
    };
    let accounts = |work_history: &str| -> rimz::config::AccountsConfig {
        toml::from_str(&format!(
            "[claude.work]\nhome = \"/srv/claude-work\"\nhistory = \"{work_history}\"\n\
             [claude.personal]\nhome = \"/srv/claude-personal\"\n"
        ))
        .expect("accounts toml")
    };
    let standalone = accounts("standalone");
    let shared = accounts("shared");

    // Standalone or shared, switching the room leaves the session on its own recorded account.
    for (label, cfg) in [("standalone", &standalone), ("shared", &shared)] {
        let (action, provider_login, _) = relaunch_action(&agent, None, cfg, Path::new("/repo"))
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        let login = (!provider_login.is_default()).then(|| provider_login.name().clone());
        assert_eq!(login, Some("personal".parse().expect("login name")));
        let request = relaunch_request(&agent, &ResumePosture::default(), action, login, None);
        let dir = tempfile::tempdir().unwrap();
        rimz::harness::launch_plan::testkit::assert_claude_stamped_home(
            &request,
            dir.path(),
            Some("personal"),
        );
    }

    // An undeclared recorded account refuses naming the account and fix, without `--account`.
    let gone = AgentState {
        login: Some("removed".parse().expect("login name")),
        ..agent
    };
    let err = relaunch_action(&gone, None, &standalone, Path::new("/repo")).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("removed")
            && text.contains("rimz accounts add claude removed")
            && !text.contains("--account")
            && !text.contains("accounts use"),
        "{text}"
    );
}

#[test]
fn restart_account_move_hint_appears_only_when_the_restart_can_move_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = rimz::WorkspaceId::from_project_root(dir.path());
    let runtime = rimz::RuntimePaths::under(workspace_id, &dir.path().join("rt")).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = jiff::Timestamp::now();
    let config: rimz::config::AccountsConfig = toml::from_str(
        "[claude.work]\nhome = \"/srv/claude-work\"\nhistory = \"standalone\"\n\
         [claude.personal]\nhome = \"/srv/claude-personal\"\n",
    )
    .unwrap();
    let kind = rimz::ids::AgentKind::new_unchecked("claude");
    let shared_login =
        rimz::agents::session_login(&kind, Some(&"personal".parse().unwrap()), &config).unwrap();
    let standalone_login =
        rimz::agents::session_login(&kind, Some(&"work".parse().unwrap()), &config).unwrap();

    let base = anyhow::anyhow!("RimZ hooks are missing for claude account `personal`");
    let movable = rimz::harness::resume::with_account_move_hint(
        anyhow::anyhow!("{base}"),
        rimz::harness::resume::account_move_hint(&shared_login, true, &config),
    )
    .to_string();
    assert!(
        movable.contains("or pass `--account <other>` to run it on another account"),
        "{movable}"
    );
    let fixed = rimz::harness::resume::with_account_move_hint(
        base,
        rimz::harness::resume::account_move_hint(&standalone_login, true, &config),
    )
    .to_string();
    assert!(!fixed.contains("--account"), "{fixed}");

    let spent_window = rimz::agents::RateLimitWindow {
        used_percentage: Some(100),
        resets_at: Some(now + std::time::Duration::from_secs(3600)),
        duration_mins: Some(300),
        observed_at: Some(now),
        ..Default::default()
    };
    let mut entries = std::collections::BTreeMap::new();
    for login in [&shared_login, &standalone_login] {
        entries.insert(
            login.key().into(),
            rimz::agents::account::RateLimitCacheEntry {
                limits: rimz::agents::AgentRateLimits {
                    windows: vec![spent_window.clone()],
                },
                ..Default::default()
            },
        );
    }
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::account::RateLimitsCache::shared_path(&runtime),
        &rimz::agents::account::RateLimitsCache {
            entries,
            ..Default::default()
        },
    )
    .unwrap();
    let agent = AgentState {
        name: Some("coder".to_owned()),
        ..rimz::testkit::agent_state("claude", "session-1", now)
    };
    let auto_redeem = rimz::config::AutoRedeemConfig::default();

    let shared_err = refuse_spent(&runtime, &agent, &shared_login, &config, &auto_redeem, now)
        .unwrap_err()
        .to_string();
    assert!(
        shared_err.contains("pass `--account <other>`") && shared_err.contains("`--no-continue`"),
        "{shared_err}"
    );
    let standalone_err = refuse_spent(
        &runtime,
        &agent,
        &standalone_login,
        &config,
        &auto_redeem,
        now,
    )
    .unwrap_err()
    .to_string();
    assert!(
        !standalone_err.contains("--account") && standalone_err.contains("`--no-continue`"),
        "{standalone_err}"
    );

    // Shared predicate: never offers `--account <other>` for providers with no named accounts,
    // or when no other account of the kind can take the launch.
    let empty_accounts = rimz::config::AccountsConfig::default();
    for kind_name in ["opencode", "gemini", "claude"] {
        let kind = rimz::ids::AgentKind::new_unchecked(kind_name);
        let default_login = rimz::agents::session_login(&kind, None, &empty_accounts).unwrap();
        for resumes in [false, true] {
            assert_eq!(
                rimz::harness::resume::account_move_hint(&default_login, resumes, &empty_accounts),
                None,
                "{kind_name} resumes={resumes} with no named accounts"
            );
        }
    }
    let opencode = rimz::ids::AgentKind::new_unchecked("opencode");
    let opencode_login = rimz::agents::session_login(&opencode, None, &config).unwrap();
    let opencode_agent = AgentState {
        name: Some("coder".to_owned()),
        ..rimz::testkit::agent_state("opencode", "session-2", now)
    };
    let mut entries = std::collections::BTreeMap::new();
    entries.insert(
        opencode_login.key().into(),
        rimz::agents::account::RateLimitCacheEntry {
            limits: rimz::agents::AgentRateLimits {
                windows: vec![spent_window],
            },
            ..Default::default()
        },
    );
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::account::RateLimitsCache::shared_path(&runtime),
        &rimz::agents::account::RateLimitsCache {
            entries,
            ..Default::default()
        },
    )
    .unwrap();
    let opencode_err = refuse_spent(
        &runtime,
        &opencode_agent,
        &opencode_login,
        &config,
        &auto_redeem,
        now,
    )
    .unwrap_err()
    .to_string();
    assert!(
        !opencode_err.contains("--account") && opencode_err.contains("`--no-continue`"),
        "opencode has no named accounts: {opencode_err}"
    );
    let standalone_only: rimz::config::AccountsConfig =
        toml::from_str("[claude.work]\nhome = \"/srv/claude-work\"\nhistory = \"standalone\"\n")
            .unwrap();
    let claude_default = rimz::agents::session_login(&kind, None, &standalone_only).unwrap();
    assert_eq!(
        rimz::harness::resume::account_move_hint(&claude_default, true, &standalone_only),
        None,
        "resumed default cannot move when only a standalone named account exists"
    );
    assert!(
        rimz::harness::resume::account_move_hint(&claude_default, false, &standalone_only)
            .is_some(),
        "fresh default can move when a standalone named account exists"
    );
    assert!(
        rimz::harness::resume::account_move_hint(&shared_login, true, &config).is_some(),
        "resumed shared account can move to default"
    );
    assert_eq!(
        rimz::harness::resume::account_move_hint(&standalone_login, true, &config),
        None,
        "resumed standalone account cannot move"
    );
    assert!(
        rimz::harness::resume::account_move_hint(&standalone_login, false, &config).is_some(),
        "fresh launch on standalone account can move to another declared account"
    );
}

#[test]
fn restart_only_hands_over_an_open_run_when_the_turn_can_continue() {
    let child = AgentState::stub("claude", "child", rimz::agents::AgentStatus::Success);
    let mut run = child_run(&child);
    assert_eq!(open_run_fate(Some(&run), true, false), (Some(&run), None));
    assert_eq!(open_run_fate(Some(&run), false, false), (None, Some(&run)));
    assert_eq!(open_run_fate(Some(&run), true, true), (None, Some(&run)));
    assert_eq!(open_run_fate(None, true, false), (None, None));
    run.status = rimz::store::run::RunStatus::Completed;
    assert_eq!(open_run_fate(Some(&run), true, false), (None, None));
}
