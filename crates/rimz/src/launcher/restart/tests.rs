use super::*;

#[test]
fn restarting_peer_fails_only_its_open_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
        crate::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let mut peer = crate::testkit::agent_state("claude", "peer", jiff::Timestamp::now());
    peer.launch_id = Some("peer-launch".into());
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: peer.kind.clone(),
        agent_id: "launcher".into(),
    });
    let adapter = crate::agents::find_definition("claude").unwrap();
    let record = crate::harness::run::create_peer_prompt(
        store.paths(),
        &peer,
        None,
        adapter,
        "task",
        dir.path(),
        crate::store::run::ReportTo::Launcher,
    )
    .unwrap()
    .unwrap();
    crate::harness::run::record_lifecycle(
        store.paths(),
        &record.run_id,
        "claude",
        &crate::agents::AgentLifecycleObservation::new(
            Some(peer.agent_id.clone()),
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
        None,
        || None,
    )
    .unwrap();
    let mut team = crate::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        peer.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "ship the feature".to_owned(),
        dir.path().to_path_buf(),
    );
    team.team = Some(crate::store::run::TeamRun {
        launch_id: "peer-launch".into(),
        instance: "forge#x".parse().unwrap(),
    });
    crate::harness::run::create(store.paths(), &team).unwrap();
    settle_peer(&store, &peer, &mut |warning| panic!("{warning}"));
    let failed = crate::harness::run::load(store.paths(), &record.run_id).unwrap();
    assert_eq!(failed.status, crate::store::run::RunStatus::Failed);
    assert_eq!(failed.failure_tail.as_deref(), Some("peer restarted"));
    assert!(
        failed.report_message_id.is_none(),
        "failed turn remains eligible for the fleet reporter"
    );
    settle_peer(&store, &peer, &mut |warning| panic!("{warning}"));
    let mut runs = crate::harness::run::list(store.paths()).unwrap();
    runs.sort_by_key(|run| run.team.is_some());
    assert_eq!(runs, vec![failed, team]);
}
