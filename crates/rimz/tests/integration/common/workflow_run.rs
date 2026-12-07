//! Script workflow run records seeded as the run engine writes them, for tests of their readers.

use rimz::StatePaths;
use rimz::ids::{FireId, WorkflowRunId};
use rimz::store::workflow_run::{
    Bounds, Ended, Ending, Hold, LogCursor, OpenStep, Origin, Record, Starter, Work,
};
use std::collections::BTreeMap;
use std::path::Path;

/// A live run of installed workflow `name` in `checkout`, started by `starter`.
pub fn record(name: &str, checkout: &Path, starter: Starter) -> Record {
    Record {
        version: rimz::store::workflow_run::VERSION,
        id: WorkflowRunId::new(),
        origin: Origin::Name(name.to_owned()),
        checkout: checkout.to_path_buf(),
        args: None,
        engine: 1,
        bounds: Bounds {
            launches: 50,
            steps: 10_000,
            parallel: 8,
            timeout: None,
            expires: None,
            paused: None,
        },
        give_up: None,
        skip_capacity: false,
        launches: 0,
        files: 1,
        log: LogCursor {
            generation: 1,
            length: 0,
            lines: 0,
        },
        display_log: 0,
        journal: 0,
        covered: None,
        open: BTreeMap::new(),
        owed: Vec::new(),
        ended: None,
        created_at: jiff::Timestamp::now(),
        report: matches!(starter, Starter::Task { .. }),
        starter,
        parent_run: None,
        depth: 0,
    }
}

/// Fire `fire` of the task named `task`, as the starter of the run it started.
pub fn task_starter(task: &str, fire: FireId) -> Starter {
    Starter::Task {
        task: task.to_owned(),
        fire,
        evidence: None,
        facts: serde_json::Value::Null,
        manual: false,
        booked_by: Vec::new(),
        on: None,
    }
}

/// `record` ended as `ending` now, its report delivered.
pub fn ended(mut record: Record, ending: Ending) -> Record {
    record.ended = Some(Ended {
        ending,
        at: jiff::Timestamp::now(),
        open: Vec::new(),
    });
    record.report = false;
    record
}

/// Open step 1 of `record`, an agent step opened at `opened` that waits on `work`.
pub fn open_agent_step(record: &mut Record, opened: jiff::Timestamp, work: Work) {
    let step = OpenStep {
        number: 1,
        parent: None,
        block: "agent".to_owned(),
        object: serde_json::Value::Null,
        digest: String::new(),
        phase: None,
        summary: "needs a look".to_owned(),
        opened,
        attempt: 0,
        expires: None,
        paused: None,
        work,
        last_look: None,
    };
    record.open.insert(step.number, step);
}

/// A start the room holds since `since` for `reason`, a hold of `kind` when the machine gate
/// held it.
pub fn room_hold(since: jiff::Timestamp, reason: &str, kind: Option<rimz::ids::HoldKind>) -> Work {
    Work::Held {
        since,
        hold: Hold::Room {
            reason: reason.to_owned(),
            kind,
        },
    }
}

/// Seed, in the room at `root`, an agent asking the user and the supervised run that launched
/// it; returns the launch an open step names for it.
#[cfg(target_os = "linux")]
pub fn asking_agent(env: &super::Env, root: &Path) -> Work {
    use rimz::agents::{AgentLifecycleObservation, AskKind, LifecycleSignal};
    use rimz::ids::AgentKind;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let store = env.store_for(root);
    let workspace = env.resolve_workspace(root);
    let kind = AgentKind::new_unchecked("claude");
    let session = rimz::ids::AgentSessionId::from("asking-session");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: session.clone(),
                launch_id: Some("launch_asking".into()),
                agent_name: "asker".to_owned(),
                agent_name_explicit: true,
                launch: Default::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let asks = LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: AskKind::Permission,
        ask_id: None,
        detail: None,
        native_key: None,
        granted_mode: None,
    };
    for (event, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        ("PermissionRequest", asks),
    ] {
        let mut observation = AgentLifecycleObservation::new(Some(session.clone()), signal);
        observation.worktree_path = Some(root.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                workspace.session_name.clone(),
                "claude",
                event,
                &observation,
            ))
            .unwrap();
    }
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id,
        kind,
        rimz::agents::PermissionMode::Auto,
        "go".to_owned(),
        root.to_path_buf(),
    );
    run.launch_id = Some("launch_asking".into());
    run.agent_id = Some(session);
    rimz::harness::run::create(store.paths(), &run).unwrap();
    // Readers take the agents from the published snapshot, whose publish the appends' cadence
    // may have skipped.
    rimz::disk::atomic::write_temp_then_rename_cache(
        &store.paths().latest_snapshot().unwrap(),
        &store.snapshot().unwrap(),
    )
    .unwrap();
    Work::Launch {
        launches: vec![run.run_id.to_string()],
        handle: None,
    }
}

/// Write `record` as its run's home in `state`'s room.
pub fn seed(state: &StatePaths, record: &Record) {
    let paths = state.workflow_run(&record.id);
    std::fs::create_dir_all(&paths.home).unwrap();
    std::fs::write(&paths.record, serde_json::to_vec(record).unwrap()).unwrap();
}
