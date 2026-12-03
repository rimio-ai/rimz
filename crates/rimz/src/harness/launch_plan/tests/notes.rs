use super::*;

#[test]
fn a_team_seat_gets_its_checkout_team_run_on_host_and_in_the_sandbox() {
    let project = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root_under(project.path(), project.path()).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, project.path());
    let machine: crate::config::MachineConfig =
        toml::from_str("[agents]\nallow-routine-rimz=false\nruntime-env=false").unwrap();
    let mut effective =
        crate::config::effective::load_with_roots(&machine, project.path(), project.path())
            .unwrap();
    effective.teams.0.insert(
        "forge".into(),
        toml::from_str("leader='coder'\n[[roles]]\nrole='coder'\nprofile='claude'\nowns=['Build']")
            .unwrap(),
    );
    let stamp = "2026-11-07T00:23:36Z".parse().unwrap();
    let team_relative = crate::store::notes::allocate(
        &state,
        crate::store::notes::Kind::Team {
            team: "forge".into(),
            worktree: None,
        },
        project.path(),
        stamp,
    )
    .unwrap();
    let team_run = state
        .notes_run(crate::disk::paths::Class::TeamNotes, &team_relative)
        .canonicalize()
        .unwrap();
    std::fs::write(team_run.join("blackboard.md"), "Stage: Build\n").unwrap();
    std::fs::create_dir_all(project.path().join(".rimz")).unwrap();
    std::os::unix::fs::symlink(&team_run, project.path().join(".rimz/team")).unwrap();
    assert_eq!(
        super::super::super::scratch::run_dir(&state, project.path()),
        Some(team_run.clone())
    );
    let parent = crate::testkit::agent_state("claude", "parent", stamp);
    let audit = crate::store::runtime::AuditRows::from(vec![parent.clone()]);
    let mut request = request("claude", action_with_args("launch", vec![]));
    request.identity.params.launched_by = Some(Box::new(crate::agents::LaunchedBy {
        kind: parent.kind.clone(),
        agent_id: parent.agent_id.clone(),
    }));
    request.identity.params.team = Some("forge".into());
    request.identity.params.role = Some("coder".into());
    for scoped in [false, true] {
        let plan = compile(LaunchPlanInputs {
            request: &request,
            cwd: project.path(),
            project_root: project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &runtime,
            state: &state,
            machine: &machine,
            effective: Some(&effective),
            accounts: &machine.accounts,
            isolation: if scoped {
                Isolation::Scoped
            } else {
                Isolation::Host
            },
            bwrap: scoped.then_some(Path::new("/bin/bwrap")),
            agents: Ok(&audit),
            ambient_env: &BTreeMap::new(),
            agent_shell: None,
            hibernate: false,
            recorded_system_prompt_digest: None,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap();
        let argv = &plan.process().provider_argv;
        let dirs = argv
            .windows(2)
            .find(|args| args[0] == "--settings")
            .map(|args| {
                serde_json::from_str::<serde_json::Value>(&args[1]).unwrap()["permissions"]
                    ["additionalDirectories"]
                    .clone()
            })
            .unwrap_or_default();
        assert_eq!(dirs, serde_json::json!([team_run]), "scoped: {scoped}");
        let reachable = plan.sandbox.as_ref().is_none_or(|sandbox| {
            sandbox.plan.mounts.iter().any(|mount| {
                matches!(mount, crate::sandbox::Mount::Bind { source, target }
                if team_run.starts_with(target) && source == target)
            })
        });
        assert!(reachable, "scoped: {scoped}");
        let reminder = &plan.process().reminder;
        assert!(
            reminder.contains("blackboard.md") && reminder.contains("[Build]"),
            "{reminder}"
        );
    }
}
