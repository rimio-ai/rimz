use super::*;
use crate::store::workflow_run::{Ended, Ending, Origin, Record, StepAgents, Work};

fn launch(run: &crate::store::run::RunRecord) -> Work {
    Work::Launch {
        launches: vec![run.run_id.as_str().to_owned()],
        handle: None,
    }
}

/// A supervised run in `worktree` launched as `agent`'s launch.
fn supervised(agent: &AgentState, worktree: &Path) -> crate::store::run::RunRecord {
    let mut run = crate::store::run::RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(worktree),
        agent.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "step".to_owned(),
        worktree.to_path_buf(),
    );
    run.launch_id = agent.launch_id.clone();
    run
}

fn opened_at(mut record: Record, step: u64, secs: i64) -> Record {
    record.open.get_mut(&step).unwrap().opened = Timestamp::from_second(secs).unwrap();
    record
}

#[test]
fn seeds_name_the_asking_step_else_the_oldest_and_skip_ended_and_task_command_runs() {
    let mut asker = root_agent("codex", "asker", None);
    asker.launch_id = Some("launch-asker".to_owned().into());
    asker.status = AgentStatus::Waiting;
    let run = supervised(&asker, Path::new("/repo"));
    let runs = [run.clone()];
    let agents = [asker];
    let agents = StepAgents::new(&runs, &agents);
    let sample =
        |checkout: &str| Record::sample(crate::ids::WorkflowRunId::new(), Path::new(checkout));
    let asking = opened_at(
        opened_at(
            sample("/repo/a")
                .with_step(1, "wait for ci", Work::Watch)
                .with_step(2, "review", launch(&run)),
            1,
            10,
        ),
        2,
        20,
    );
    let oldest = opened_at(
        opened_at(
            sample("/repo/b")
                .with_step(1, "later", Work::Due)
                .with_step(2, "earlier", Work::Watch),
            1,
            30,
        ),
        2,
        20,
    );
    let sleeping = sample("/repo/sleep").with_step(
        1,
        "15m",
        Work::Sleep {
            until: Timestamp::from_second(900).unwrap(),
        },
    );
    let mut ended = sample("/repo/c").with_step(1, "gone", Work::Watch);
    ended.ended = Some(Ended {
        ending: Ending::Canceled,
        at: Timestamp::UNIX_EPOCH,
        open: vec![1],
    });
    let mut task_command = sample("/repo/d")
        .with_step(1, "command", Work::Due)
        .task_started(
            "nightly",
            crate::ids::FireId::new(&crate::ids::TaskId::new()),
        );
    task_command.origin = Origin::Script("return 1".to_owned());

    let seeds = super::super::workflows::seeds(
        &[
            asking.clone(),
            oldest.clone(),
            sleeping.clone(),
            ended,
            task_command,
        ],
        &agents,
    );

    assert_eq!(
        seeds
            .iter()
            .map(|seed| (
                seed.run.clone(),
                seed.step.as_ref().map(|step| (
                    step.summary.as_str(),
                    step.word.as_str(),
                    step.asking
                )),
                seed.open,
                seed.agent.as_ref().map(|(_, id)| id.as_str()),
            ))
            .collect::<Vec<_>>(),
        [
            (
                asking.id,
                Some(("review", "asking", true)),
                2,
                Some("asker")
            ),
            (oldest.id, Some(("earlier", "watching", false)), 2, None),
            (sleeping.id, Some(("15m", "sleeping", false)), 1, None),
        ]
    );
}

#[test]
fn a_waiting_team_step_routes_to_its_asking_seat_not_the_leader() {
    let mut leader = root_agent("claude", "leader", None);
    leader.launch_id = Some("launch-leader".to_owned().into());
    leader.status = AgentStatus::Running;
    let mut follower = root_agent("codex", "helper", None);
    follower.launch_id = Some("helper".to_owned().into());
    follower.status = AgentStatus::Waiting;
    let leader_run = supervised(&leader, Path::new("/repo"));
    let runs = [leader_run.clone()];
    let agents_list = [leader.clone(), follower.clone()];
    let agents = StepAgents::new(&runs, &agents_list);

    let team_work = Work::Launch {
        launches: vec![
            leader_run.run_id.as_str().to_owned(),
            crate::store::workflow_run::seat_launch(&follower),
        ],
        handle: None,
    };
    let record = Record::sample(crate::ids::WorkflowRunId::new(), Path::new("/repo"))
        .with_step(1, "crew", team_work);

    // `seeds` routes to the asking follower seat rather than the running leader.
    let seeds = super::super::workflows::seeds(std::slice::from_ref(&record), &agents);
    assert_eq!(seeds.len(), 1);
    assert_eq!(
        seeds[0]
            .agent
            .as_ref()
            .map(|(k, id)| (k.as_str(), id.as_str())),
        Some(("codex", "helper"))
    );

    // `bind_agents` does the same when updating a snapshot's workflow strips.
    let mut snapshot = SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(Path::new("/repo")),
        agents_list.to_vec(),
        Timestamp::UNIX_EPOCH,
    );
    let mut strip = seeds[0].clone();
    strip.agent = None;
    let group = crate::store::snapshot::SidebarWorktreeGroup {
        key: "/repo".to_owned(),
        label: "repo".to_owned(),
        label_qualifier: None,
        branch: None,
        kind: crate::store::snapshot::SidebarWorktreeKind::Root,
        place: None,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: vec![strip],
        stalled_since: None,
        status_counts: Vec::new(),
        rows: Vec::new().into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: None,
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
        pr_stack: Default::default(),
    };
    snapshot.worktree_groups = vec![group].into();
    super::super::workflows::bind_agents(&mut snapshot, std::slice::from_ref(&record), &runs);
    assert_eq!(
        snapshot.worktree_groups[0].workflows[0]
            .agent
            .as_ref()
            .map(|(k, id)| (k.as_str(), id.as_str())),
        Some(("codex", "helper"))
    );

    // When neither seat asks, routing falls back to the first launch (the leader).
    let mut calm_follower = follower;
    calm_follower.status = AgentStatus::Running;
    let calm_agents_list = [leader, calm_follower];
    let calm_agents = StepAgents::new(&runs, &calm_agents_list);
    let calm_seeds = super::super::workflows::seeds(std::slice::from_ref(&record), &calm_agents);
    assert_eq!(
        calm_seeds[0]
            .agent
            .as_ref()
            .map(|(k, id)| (k.as_str(), id.as_str())),
        Some(("claude", "leader"))
    );
}

#[test]
fn every_frame_fold_seeds_a_live_run_and_clears_an_ended_one() {
    let (dir, runtime, snapshot) = runtime();
    let state = StatePaths::under(runtime.workspace_id.clone(), &runtime.root).unwrap();
    let checkout = dir.path().join("trees/lane");
    let id = crate::ids::WorkflowRunId::new();
    let paths = state.workflow_run(&id);
    std::fs::create_dir_all(&paths.home).unwrap();
    let live = Record::sample(id.clone(), &checkout).with_step(1, "watch", Work::Watch);
    let mut ended = live.clone();
    ended.ended = Some(Ended {
        ending: Ending::Canceled,
        at: snapshot.now,
        open: vec![1],
    });
    let snapshot = snapshot.with_project_root(Some(dir.path().to_path_buf()));
    let frame = crate::sidebar::frame::assemble_frame(Vec::new(), unix_now_ms(), "rimz-test");
    for record in [live, ended] {
        std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
        let is_live = record.ended.is_none();
        for opts in [cached_opts(), producing_opts()] {
            let projected = fold(snapshot.clone(), Some(&frame), &runtime, opts);
            assert_eq!(
                projected.worktree_groups.len(),
                usize::from(is_live),
                "live {is_live}: both fold paths project a live run's checkout only"
            );
            if is_live {
                let runs = &projected.worktree_groups[0].workflows;
                assert_eq!(runs.len(), 1);
                assert_eq!(runs[0].run, id);
                assert_eq!(
                    runs[0].step.as_ref().map(|step| step.summary.as_str()),
                    Some("watch")
                );
                assert!(
                    fold_cached(snapshot.clone(), None, &runtime)
                        .worktree_groups
                        .is_empty(),
                    "frameless rollup folds have no groups"
                );
            }
        }
    }
}

#[test]
fn a_runs_step_agent_stays_an_ordinary_card_in_its_lane_and_binds_the_line() {
    let (dir, runtime, _) = runtime();
    let state = StatePaths::under(runtime.workspace_id.clone(), &runtime.root).unwrap();
    let checkout = dir.path().join("trees/lane");
    let worktree = checkout.to_string_lossy().into_owned();
    let now = Timestamp::now();
    let mut agent = codex_root("step", &worktree, "terminal_1");
    agent.launch_id = Some("launch-step".to_owned().into());
    let run = supervised(&agent, &checkout);
    std::fs::create_dir_all(&state.runs_dir).unwrap();
    std::fs::write(
        state.runs_dir.join(format!("{}.json", run.run_id)),
        serde_json::to_vec(&run).unwrap(),
    )
    .unwrap();
    let id = crate::ids::WorkflowRunId::new();
    let paths = state.workflow_run(&id);
    std::fs::create_dir_all(&paths.home).unwrap();
    let record = Record::sample(id, &checkout).with_step(1, "work", launch(&run));
    std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    let snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), vec![agent], now)
            .with_project_root(Some(dir.path().to_path_buf()));
    let frame = crate::sidebar::frame::assemble_frame(
        vec![pane("terminal_1", "codex", &worktree)],
        unix_now_ms(),
        "rimz-test",
    );
    for opts in [cached_opts(), producing_opts()] {
        let projected = fold(snapshot.clone(), Some(&frame), &runtime, opts);
        assert_eq!(projected.worktree_groups.len(), 1);
        let group = &projected.worktree_groups[0];
        assert_eq!(
            group
                .rows
                .iter()
                .filter(|row| row.is_agent())
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["step"],
            "the step agent keeps its card in its lane's group"
        );
        assert_eq!(
            group.workflows[0]
                .agent
                .as_ref()
                .map(|(_, session)| session.as_str()),
            Some("step"),
            "the line binds its step's agent"
        );
    }
}
