use std::sync::atomic::{AtomicUsize, Ordering};

use crate::agents::AgentLifecycleObservation;
use crate::agents::lifecycle::LifecycleSignal;
use crate::ids::{AgentSessionId, MuxName, PaneId};
use crate::pane::{PaneRef, RuntimeOwnerKind};
use crate::store::runtime::process_owner;

use super::super::lifecycle::{
    fill_root_launch_identity, handle_lifecycle_hook, root_identity_rollup,
};
use super::super::proctree::matches_agent_kind;

fn id(raw: &str) -> PaneId {
    PaneId::from_parts(MuxName::Zellij, raw)
}

fn pane(raw: &str, command: &str, cwd: &str, _focused: bool) -> PaneRef {
    PaneRef {
        pane_id: id(raw),
        session_name: "rimz-test".to_owned(),
        view_id: None,
        view_kind: None,
        view_name: None,
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some(cwd.to_owned()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

fn candidate(raw: &str, focused: bool) -> PaneRef {
    pane(raw, "codex", "/repo/main", focused)
}

fn root_observation() -> AgentLifecycleObservation {
    AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-1")),
        LifecycleSignal::Registered,
    )
}

fn decode_hook(
    agent: &crate::agents::AgentDefinition,
    event: &str,
    payload: &serde_json::Value,
) -> crate::agents::HookOutput {
    agent
        .decode_hook(event, payload, &Default::default())
        .unwrap()
}

fn hooks_test_store() -> (tempfile::TempDir, crate::Store) {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = crate::disk::paths::RuntimePaths::under(workspace_id, dir.path()).unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();
    (dir, store)
}

/// Apply one `event` frame for an agent holding a raised ask in `state`, its prompt
/// "headerless notice"; `run_prompt` makes the turn a supervised child's, its run's prompt.
fn apply_raised_frame(
    event: &str,
    replay: bool,
    state: crate::agents::state::RaisedAskState,
    run_prompt: Option<&str>,
) -> (
    crate::store::raised::RaisedRecord,
    Vec<crate::store::event::EventEnvelope>,
) {
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
        .unwrap();
    let runtime =
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let at = jiff::Timestamp::now();
    crate::store::raised::raise(
        store.paths(),
        crate::store::raised::Entry {
            kind: agent.spec().kind_id(),
            agent_id: "session".into(),
            value: crate::agents::state::RaisedAsk {
                ask_id: crate::ids::AskId::new(),
                state,
                raised_at: at - std::time::Duration::from_secs(1),
                basis_at: at - std::time::Duration::from_secs(1),
                opened_at: None,
                text: None,
                brief: None,
                raised_by: None,
            },
        },
    )
    .unwrap();
    let mut env = std::collections::BTreeMap::from([
        ("RIMZ_AGENT_KIND".into(), "claude".into()),
        ("RIMZ_AGENT_ID".into(), "session".into()),
        ("RIMZ_AGENT_NAME".into(), "worker".into()),
    ]);
    if let Some(prompt) = run_prompt {
        let mut run = crate::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            agent.spec().kind_id(),
            crate::agents::PermissionMode::Auto,
            prompt.to_owned(),
            workspace.project_root.clone(),
        );
        run.subagent = true;
        run.status = crate::store::run::RunStatus::Running;
        run.agent_id = Some("session".into());
        crate::harness::run::create(store.paths(), &run).unwrap();
        env.insert(
            crate::harness::launch::ENV_RUN_ID.into(),
            run.run_id.to_string(),
        );
    }
    let mut payload = serde_json::json!({"session_id": "session", "prompt": "headerless notice",
        "last_assistant_message": "Ship?"});
    if event == "StopFailure" {
        payload["error"] = serde_json::json!("failed");
    }
    let mut decoded = decode_hook(agent, event, &payload);
    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: at,
        source: agent.spec().kind_id(),
        event: Some(event.into()),
        payload: payload.to_string(),
        cwd: workspace.project_root.clone(),
        hook_pid: std::process::id(),
        env,
    };
    let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
    if replay {
        scoped
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: agent.spec().kind_id(),
                event_name: event,
                observation: decoded.lifecycle().unwrap(),
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let recovered = store.read_events().unwrap();
    with_frame_env(
        &frame,
        if replay {
            FrameAttempt::Replay
        } else {
            FrameAttempt::First
        },
        || {
            super::super::lifecycle::handle_lifecycle_frame(
                &workspace,
                &frame.cwd,
                &scoped,
                agent,
                &mut decoded,
                &payload,
                &frame.env,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
                &recovered,
            )
        },
    )
    .unwrap();
    (
        crate::store::raised::read(store.paths()),
        store.read_events().unwrap(),
    )
}

#[test]
fn raised_attention_replay_does_not_stamp_human_turns_but_still_opens_armed_asks() {
    use crate::agents::state::RaisedAskState;
    let (record, _) = apply_raised_frame("UserPromptSubmit", true, RaisedAskState::Open, None);
    assert!(
        record.human_turns.is_empty(),
        "a replay cannot reclassify a prompt as human"
    );
    assert!(record.is_open(&record.asks[0]));
    let (record, _) = apply_raised_frame("Stop", true, RaisedAskState::Armed, None);
    assert_eq!(record.asks[0].value.state, RaisedAskState::Open);
}

/// A prompt the user types into a supervised child's pane closes its raised ask as on a
/// root, while the run's own prompt, which RimZ submits for the parent, leaves it open.
#[test]
fn typed_prompt_closes_a_supervised_childs_raised_ask_and_its_run_prompt_does_not() {
    use crate::agents::state::RaisedAskState;
    let actual = [Some("headerless notice"), Some("the parent's task"), None].map(|run_prompt| {
        let (record, _) =
            apply_raised_frame("UserPromptSubmit", false, RaisedAskState::Open, run_prompt);
        (
            run_prompt,
            record.asks.first().is_some_and(|ask| record.is_open(ask)),
        )
    });
    assert_eq!(
        actual,
        [
            (Some("headerless notice"), true),
            (Some("the parent's task"), false),
            (None, false),
        ]
    );
}

#[test]
fn clean_stop_hook_with_armed_ask_parks_run_skips_answer_notice_and_opens_ask_in_one_frame() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::harness::block::Stay;
    use crate::harness::call::CallSpec;
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::call::Seat;
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::run::{ParkCause, RunRecord, RunStatus};

    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
        .unwrap();
    let runtime =
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let kind = agent.spec().kind_id();
    let launch_id = crate::ids::AgentSessionId::from("launch-ask-hook");
    let session_id = crate::ids::AgentSessionId::from("session-ask-hook");

    let mut run = RunRecord::new(
        workspace.workspace_id.clone(),
        kind.clone(),
        crate::agents::PermissionMode::Auto,
        "fix the bug".to_owned(),
        workspace.project_root.clone(),
    );
    run.status = RunStatus::Running;
    run.agent_id = Some(session_id.clone());
    run.launch_id = Some(launch_id.clone());
    crate::harness::run::create(store.paths(), &run).unwrap();

    let t0 = jiff::Timestamp::now() - std::time::Duration::from_secs(10);
    CallSpec {
        stay: Stay::TurnEnd,
        schema: Some(crate::harness::block::Schema::parse("{ ok: any }").unwrap()),
        timeout: None,
    }
    .publish(
        store.paths(),
        vec![Seat {
            kind: kind.clone(),
            launch_id: launch_id.clone(),
        }],
        t0,
    )
    .unwrap();

    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                agent_id: session_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: "fixer".to_owned(),
                agent_name_explicit: false,
                launch: crate::agents::LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: Some(run.run_id.clone()),
                pane_id: Some(crate::ids::PaneId::parse("tmux:%1").unwrap()),
                runtime_owner: None,
                worktree_path: Some(workspace.project_root.display().to_string()),
                worktree_branch: None,
                prompt: Some("fix the bug".to_owned()),
                description: None,
            },
        ))
        .unwrap();

    crate::store::raised::raise(
        store.paths(),
        crate::store::raised::Entry {
            kind: kind.clone(),
            agent_id: session_id.clone(),
            value: RaisedAsk {
                ask_id: crate::ids::AskId::new(),
                state: RaisedAskState::Armed,
                raised_at: t0 + std::time::Duration::from_secs(1),
                basis_at: t0 + std::time::Duration::from_secs(1),
                opened_at: None,
                text: None,
                brief: Some("Keep legacy flag?".to_owned()),
                raised_by: None,
            },
        },
    )
    .unwrap();

    let apply = |event: &str, at: jiff::Timestamp, payload: serde_json::Value| {
        let env = std::collections::BTreeMap::from([
            ("RIMZ_AGENT_KIND".into(), "claude".into()),
            ("RIMZ_AGENT_ID".into(), session_id.to_string()),
            ("RIMZ_AGENT_NAME".into(), "fixer".into()),
            (
                crate::harness::launch::ENV_RUN_ID.into(),
                run.run_id.to_string(),
            ),
        ]);
        let mut decoded = decode_hook(agent, event, &payload);
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: at,
            source: kind.clone(),
            event: Some(event.into()),
            payload: payload.to_string(),
            cwd: workspace.project_root.clone(),
            hook_pid: std::process::id(),
            env,
        };
        let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
        let recovered = store.read_events().unwrap();
        with_frame_env(&frame, FrameAttempt::First, || {
            super::super::lifecycle::handle_lifecycle_frame(
                &workspace,
                &frame.cwd,
                &scoped,
                agent,
                &mut decoded,
                &payload,
                &frame.env,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
                &recovered,
            )
        })
        .unwrap();
    };

    // Frame 1: clean Stop with Armed raised ask parks on ask, suppresses answer notice, opens ask.
    apply(
        "Stop",
        t0 + std::time::Duration::from_secs(2),
        serde_json::json!({
            "session_id": session_id.as_str(),
            "last_assistant_message": "Should we keep the legacy flag?"
        }),
    );
    let after_stop1 = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_stop1.status,
            after_stop1.parked_at.is_some(),
            after_stop1.parked_on
        ),
        (RunStatus::Running, true, Some(ParkCause::Message)),
        "clean Stop with armed ask must park the run"
    );
    assert!(
        store.list_messages().unwrap().is_empty(),
        "submit reminder must stay suppressed while ask is open"
    );
    let raised_after_stop1 = crate::store::raised::read(store.paths());
    assert_eq!(raised_after_stop1.asks.len(), 1);
    assert_eq!(raised_after_stop1.asks[0].value.state, RaisedAskState::Open);
    assert_eq!(
        raised_after_stop1.asks[0].value.text.as_deref(),
        Some("Should we keep the legacy flag?")
    );

    // Frame 2: human answer opens turn 2, unparking the run and closing the raised ask.
    apply(
        "UserPromptSubmit",
        t0 + std::time::Duration::from_secs(5),
        serde_json::json!({
            "session_id": session_id.as_str(),
            "prompt": "Yes, keep it."
        }),
    );
    let after_answer = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_answer.status,
            after_answer.parked_at,
            after_answer.parked_answer.as_deref()
        ),
        (
            RunStatus::Running,
            None,
            Some("Should we keep the legacy flag?")
        )
    );
    assert!(
        crate::store::raised::read(store.paths())
            .asks
            .iter()
            .all(|ask| !crate::store::raised::read(store.paths()).is_open(ask)),
        "human reply must close the raised ask"
    );

    // Frame 3: clean Stop without submit now parks on Answer and queues one submit reminder.
    apply(
        "Stop",
        t0 + std::time::Duration::from_secs(8),
        serde_json::json!({
            "session_id": session_id.as_str(),
            "last_assistant_message": "Kept it and ran tests."
        }),
    );
    let after_stop2 = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_stop2.status,
            after_stop2.parked_at.is_some(),
            after_stop2.parked_on
        ),
        (RunStatus::Running, true, Some(ParkCause::Wait))
    );
    assert_eq!(
        store.list_messages().unwrap().len(),
        1,
        "submit reminder must queue once the ask is closed"
    );
}

#[test]
fn superseded_turn_clean_stop_with_armed_ask_does_not_park_run_while_ask_stays_armed() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::harness::block::Stay;
    use crate::harness::call::CallSpec;
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::call::Seat;
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::run::{ParkCause, RunRecord, RunStatus};

    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
        .unwrap();
    let runtime =
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();
    let agent = crate::agents::definition_by_kind("muse").unwrap();
    let kind = agent.spec().kind_id();
    let launch_id = crate::ids::AgentSessionId::from("launch-a2");
    let session_id = crate::ids::AgentSessionId::from("session-a2");

    let mut run = RunRecord::new(
        workspace.workspace_id.clone(),
        kind.clone(),
        crate::agents::PermissionMode::Auto,
        "fix the bug".to_owned(),
        workspace.project_root.clone(),
    );
    run.status = RunStatus::Running;
    run.agent_id = Some(session_id.clone());
    run.launch_id = Some(launch_id.clone());
    crate::harness::run::create(store.paths(), &run).unwrap();

    let t0 = jiff::Timestamp::now() - std::time::Duration::from_secs(20);
    // Schema call confirms the superseded Turn A Stop leaves the run unparked
    // and queues no owed-answer notice, while Turn B's live Stop opens the ask
    // and parks the run on it.
    CallSpec {
        stay: Stay::TurnEnd,
        schema: Some(crate::harness::block::Schema::parse("{ ok: any }").unwrap()),
        timeout: None,
    }
    .publish(
        store.paths(),
        vec![Seat {
            kind: kind.clone(),
            launch_id: launch_id.clone(),
        }],
        t0,
    )
    .unwrap();

    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                agent_id: session_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: "fixer".to_owned(),
                agent_name_explicit: false,
                launch: crate::agents::LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: Some(run.run_id.clone()),
                pane_id: Some(crate::ids::PaneId::parse("tmux:%1").unwrap()),
                runtime_owner: None,
                worktree_path: Some(workspace.project_root.display().to_string()),
                worktree_branch: None,
                prompt: Some("fix the bug".to_owned()),
                description: None,
            },
        ))
        .unwrap();

    let apply = |event: &str, at: jiff::Timestamp, payload: serde_json::Value| {
        let env = std::collections::BTreeMap::from([
            ("RIMZ_AGENT_KIND".into(), "muse".into()),
            ("RIMZ_AGENT_ID".into(), launch_id.to_string()),
            ("RIMZ_AGENT_NAME".into(), "fixer".into()),
            (
                crate::harness::launch::ENV_RUN_ID.into(),
                run.run_id.to_string(),
            ),
        ]);
        let mut decoded = decode_hook(agent, event, &payload);
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: at,
            source: kind.clone(),
            event: Some(event.into()),
            payload: payload.to_string(),
            cwd: workspace.project_root.clone(),
            hook_pid: std::process::id(),
            env,
        };
        let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
        let recovered = store.read_events().unwrap();
        with_frame_env(&frame, FrameAttempt::First, || {
            super::super::lifecycle::handle_lifecycle_frame(
                &workspace,
                &frame.cwd,
                &scoped,
                agent,
                &mut decoded,
                &payload,
                &frame.env,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
                &recovered,
            )
        })
        .unwrap();
    };

    // Turn A starts, then Turn B supersedes Turn A.
    apply(
        "UserPromptSubmit",
        t0,
        serde_json::json!({
            "session_id": session_id.as_str(),
            "turn_id": "turn-a",
            "prompt": "first"
        }),
    );
    apply(
        "UserPromptSubmit",
        t0 + std::time::Duration::from_secs(1),
        serde_json::json!({
            "session_id": session_id.as_str(),
            "turn_id": "turn-b",
            "prompt": "second"
        }),
    );

    // During Turn B, the agent arms a raised ask at t0 + 3s.
    crate::store::raised::raise(
        store.paths(),
        crate::store::raised::Entry {
            kind: kind.clone(),
            agent_id: session_id.clone(),
            value: RaisedAsk {
                ask_id: crate::ids::AskId::new(),
                state: RaisedAskState::Armed,
                raised_at: t0 + std::time::Duration::from_secs(3),
                basis_at: t0 + std::time::Duration::from_secs(3),
                opened_at: None,
                text: None,
                brief: Some("Keep legacy flag?".to_owned()),
                raised_by: None,
            },
        },
    )
    .unwrap();

    // Late clean Stop for superseded Turn A ingressed at t0 + 2s: dropped by the
    // tracker as superseded, so the run stays unparked with no message or queued
    // answer notice, and the ask stays Armed.
    apply(
        "Stop",
        t0 + std::time::Duration::from_secs(2),
        serde_json::json!({
            "session_id": session_id.as_str(),
            "turn_id": "turn-a",
            "last_assistant_message": "partial from turn a"
        }),
    );
    let after_stale = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_stale.status,
            after_stale.parked_at,
            after_stale.parked_on,
            after_stale.parked_on_ask,
            after_stale.last_message.as_deref(),
        ),
        (RunStatus::Running, None, None, false, None),
        "superseded turn Stop must leave the running run untouched: {after_stale:?}"
    );
    assert!(
        store.list_messages().unwrap().is_empty(),
        "superseded turn Stop must not queue an owed-answer notice"
    );
    let raised_after_stale = crate::store::raised::read(store.paths());
    assert_eq!(raised_after_stale.asks.len(), 1);
    assert_eq!(
        raised_after_stale.asks[0].value.state,
        RaisedAskState::Armed
    );

    // Clean Stop for live Turn B parks the run on the ask AND opens the ask in the same frame.
    apply(
        "Stop",
        t0 + std::time::Duration::from_secs(5),
        serde_json::json!({
            "session_id": session_id.as_str(),
            "turn_id": "turn-b",
            "last_assistant_message": "Should we keep the legacy flag?"
        }),
    );
    let after_live = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_live.status,
            after_live.parked_at.is_some(),
            after_live.parked_on,
            after_live.parked_on_ask,
        ),
        (RunStatus::Running, true, Some(ParkCause::Message), true)
    );
    let raised_after_live = crate::store::raised::read(store.paths());
    assert_eq!(raised_after_live.asks.len(), 1);
    assert_eq!(raised_after_live.asks[0].value.state, RaisedAskState::Open);
    assert_eq!(
        raised_after_live.asks[0].value.text.as_deref(),
        Some("Should we keep the legacy flag?")
    );
}

struct HookFrameFixture {
    dir: tempfile::TempDir,
    workspace: crate::workspace::ResolvedWorkspace,
    store: crate::Store,
    agent: &'static crate::agents::AgentDefinition,
    kind: crate::ids::AgentKind,
    launch_id: AgentSessionId,
    session_id: AgentSessionId,
    run_id: Option<crate::ids::RunId>,
}

impl HookFrameFixture {
    fn new(kind_name: &str, label: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
        let paths =
            crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
                .unwrap();
        let runtime =
            crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
                .unwrap();
        let store = crate::Store::open(paths, runtime).unwrap();
        store.record_workspace(&workspace).unwrap();
        let agent = crate::agents::definition_by_kind(kind_name).unwrap();
        let kind = agent.spec().kind_id();
        Self {
            dir,
            workspace,
            store,
            agent,
            kind,
            launch_id: AgentSessionId::from(format!("launch-{label}")),
            session_id: AgentSessionId::from(format!("session-{label}")),
            run_id: None,
        }
    }

    fn bind_run(
        &mut self,
        configure: impl FnOnce(&mut crate::store::run::RunRecord, &std::path::Path),
    ) -> crate::store::run::RunRecord {
        use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
        use crate::store::run::{RunRecord, RunStatus};

        let mut run = RunRecord::new(
            self.workspace.workspace_id.clone(),
            self.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "fix the bug".to_owned(),
            self.workspace.project_root.clone(),
        );
        run.status = RunStatus::Running;
        run.agent_id = Some(self.session_id.clone());
        run.launch_id = Some(self.launch_id.clone());
        run.agent_name = Some("fixer".to_owned());
        configure(&mut run, self.dir.path());
        crate::harness::run::create(self.store.paths(), &run).unwrap();
        self.store
            .append_event(&EventEnvelope::agent_launched(
                self.workspace.workspace_id.clone(),
                &self.workspace.session_name,
                &self.kind,
                AgentLaunchPayload {
                    agent_id: self.session_id.clone(),
                    launch_id: Some(self.launch_id.clone()),
                    system_prompt_digest: None,
                    agent_name: "fixer".to_owned(),
                    agent_name_explicit: false,
                    launch: crate::agents::LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: Some(run.run_id.clone()),
                    pane_id: Some(PaneId::parse("tmux:%1").unwrap()),
                    runtime_owner: None,
                    worktree_path: Some(self.workspace.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: Some("fix the bug".to_owned()),
                    description: None,
                },
            ))
            .unwrap();
        self.run_id = Some(run.run_id.clone());
        run
    }

    fn apply(&self, event: &str, at: jiff::Timestamp, payload: serde_json::Value, replay: bool) {
        use crate::hook_drain::{FrameAttempt, with_frame_env};

        let mut env = std::collections::BTreeMap::new();
        if let Some(run_id) = &self.run_id {
            env.insert("RIMZ_AGENT_KIND".into(), self.kind.as_str().to_owned());
            env.insert("RIMZ_AGENT_ID".into(), self.launch_id.to_string());
            env.insert("RIMZ_AGENT_NAME".into(), "fixer".into());
            env.insert(
                crate::harness::launch::ENV_RUN_ID.into(),
                run_id.to_string(),
            );
        }
        let mut decoded = decode_hook(self.agent, event, &payload);
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: at,
            source: self.kind.clone(),
            event: Some(event.into()),
            payload: payload.to_string(),
            cwd: self.workspace.project_root.clone(),
            hook_pid: std::process::id(),
            env,
        };
        let scoped = self
            .store
            .for_hook_ingress(frame.event_id.clone(), frame.ts);
        if replay {
            scoped
                .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                    session_name: &self.workspace.session_name,
                    agent_kind: self.kind.clone(),
                    event_name: event,
                    observation: decoded.lifecycle().unwrap(),
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        let recovered = self.store.read_events().unwrap();
        let attempt = if replay {
            FrameAttempt::Replay
        } else {
            FrameAttempt::First
        };
        with_frame_env(&frame, attempt, || {
            super::super::lifecycle::handle_lifecycle_frame(
                &self.workspace,
                &frame.cwd,
                &scoped,
                self.agent,
                &mut decoded,
                &payload,
                &frame.env,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
                &recovered,
            )
        })
        .unwrap();
    }
}

#[test]
fn idless_delayed_clean_stop_before_armed_ask_does_not_park_run_on_ask() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::harness::block::Stay;
    use crate::harness::call::CallSpec;
    use crate::store::call::Seat;
    use crate::store::run::{ParkCause, RunStatus};

    let mut fx = HookFrameFixture::new("claude", "idless-ask");
    let run = fx.bind_run(|_, _| {});
    let t0 = jiff::Timestamp::now() - std::time::Duration::from_secs(20);
    CallSpec {
        stay: Stay::TurnEnd,
        schema: Some(crate::harness::block::Schema::parse("{ ok: any }").unwrap()),
        timeout: None,
    }
    .publish(
        fx.store.paths(),
        vec![Seat {
            kind: fx.kind.clone(),
            launch_id: fx.launch_id.clone(),
        }],
        t0,
    )
    .unwrap();

    fx.apply(
        "UserPromptSubmit",
        t0,
        serde_json::json!({ "session_id": fx.session_id.as_str(), "prompt": "first" }),
        false,
    );
    crate::store::raised::raise(
        fx.store.paths(),
        crate::store::raised::Entry {
            kind: fx.kind.clone(),
            agent_id: fx.session_id.clone(),
            value: RaisedAsk {
                ask_id: crate::ids::AskId::new(),
                state: RaisedAskState::Armed,
                raised_at: t0 + std::time::Duration::from_secs(3),
                basis_at: t0 + std::time::Duration::from_secs(3),
                opened_at: None,
                text: None,
                brief: Some("Keep legacy flag?".to_owned()),
                raised_by: None,
            },
        },
    )
    .unwrap();

    // Delayed Stop ingressed before `raised_at` on a provider with no turn id: `awaiting_ask`'s
    // `at >= raised_at` gate keeps it off the ask park while `observe` leaves the ask Armed.
    fx.apply(
        "Stop",
        t0 + std::time::Duration::from_secs(2),
        serde_json::json!({
            "session_id": fx.session_id.as_str(),
            "last_assistant_message": "earlier turn"
        }),
        false,
    );
    let after_delayed = crate::harness::run::load(fx.store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_delayed.status,
            after_delayed.parked_on,
            after_delayed.parked_on_ask,
        ),
        (RunStatus::Running, Some(ParkCause::Wait), false),
        "delayed id-less Stop before raised_at must not take an ask park: {after_delayed:?}"
    );
    assert_eq!(
        crate::store::raised::read(fx.store.paths()).asks[0]
            .value
            .state,
        RaisedAskState::Armed
    );

    fx.apply(
        "Stop",
        t0 + std::time::Duration::from_secs(5),
        serde_json::json!({
            "session_id": fx.session_id.as_str(),
            "last_assistant_message": "Should we keep the legacy flag?"
        }),
        false,
    );
    let after_live = crate::harness::run::load(fx.store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after_live.status,
            after_live.parked_at.is_some(),
            after_live.parked_on,
            after_live.parked_on_ask,
        ),
        (RunStatus::Running, true, Some(ParkCause::Message), true)
    );
    assert_eq!(
        crate::store::raised::read(fx.store.paths()).asks[0]
            .value
            .state,
        RaisedAskState::Open
    );
}

#[test]
fn late_superseded_turn_report_leaves_turn_run_and_side_effects_untouched() {
    use crate::harness::block::Stay;
    use crate::harness::call::CallSpec;
    use crate::store::call::Seat;
    use crate::store::run::RunStatus;
    use crate::transcript::TranscriptKind;

    #[derive(Clone, Copy)]
    enum FixtureKind {
        Plain,
        Subagent,
        ResultFileSubagent,
        RestStay,
    }

    let cases = [
        ("plain_stop", FixtureKind::Plain, "Stop", false),
        (
            "plain_stop_failure",
            FixtureKind::Plain,
            "StopFailure",
            false,
        ),
        ("plain_interrupt", FixtureKind::Plain, "Interrupt", false),
        (
            "subagent_interrupt",
            FixtureKind::Subagent,
            "Interrupt",
            false,
        ),
        (
            "result_file_stop",
            FixtureKind::ResultFileSubagent,
            "Stop",
            false,
        ),
        ("rest_stay_stop", FixtureKind::RestStay, "Stop", false),
        ("replay_stop", FixtureKind::Plain, "Stop", true),
        ("replay_interrupt", FixtureKind::Plain, "Interrupt", true),
    ];

    #[derive(Debug, PartialEq, Eq)]
    struct Outcome {
        label: &'static str,
        status_after_late: RunStatus,
        parked_after_late: bool,
        interrupted_after_late: bool,
        reminder_after_late: bool,
        message_after_late: Option<String>,
        assistant_entries_after_late: usize,
        active_after_late: bool,
        messages_after_late: usize,
        rest_booked_after_late: bool,
        idle_stops_after_late: usize,
        status_after_live: RunStatus,
        message_after_live: Option<String>,
        rest_booked_after_live: bool,
        idle_stops_after_live: usize,
    }

    let mut actual = Vec::new();
    for (label, fixture_kind, late_event, replay) in cases {
        let mut fx = HookFrameFixture::new("muse", label);
        let run = fx.bind_run(|run, dir| match fixture_kind {
            FixtureKind::Plain | FixtureKind::RestStay => {}
            FixtureKind::Subagent => {
                run.subagent = true;
            }
            FixtureKind::ResultFileSubagent => {
                run.subagent = true;
                run.result_file = Some(dir.join("fixer.output"));
            }
        });

        let t0 = jiff::Timestamp::now() - std::time::Duration::from_secs(20);
        if matches!(fixture_kind, FixtureKind::RestStay) {
            CallSpec {
                stay: Stay::Rest(std::time::Duration::from_secs(300)),
                schema: None,
                timeout: None,
            }
            .publish(
                fx.store.paths(),
                vec![Seat {
                    kind: fx.kind.clone(),
                    launch_id: fx.launch_id.clone(),
                }],
                t0,
            )
            .unwrap();
        }

        fx.apply(
            "UserPromptSubmit",
            t0,
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-a",
                "prompt": "first"
            }),
            false,
        );
        fx.apply(
            "UserPromptSubmit",
            t0 + std::time::Duration::from_secs(1),
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-b",
                "prompt": "second"
            }),
            false,
        );

        let late_payload = match late_event {
            "Stop" => serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-a",
                "last_assistant_message": "partial from turn a"
            }),
            "StopFailure" => serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-a",
                "error": "model failure",
                "last_assistant_message": "partial failure from turn a"
            }),
            "Interrupt" => serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-a"
            }),
            other => unreachable!("unexpected late event {other}"),
        };
        fx.apply(
            late_event,
            t0 + std::time::Duration::from_secs(2),
            late_payload,
            replay,
        );

        let after_late = crate::harness::run::load(fx.store.paths(), &run.run_id).unwrap();
        let assistant_entries_after_late = crate::transcript::read_all(fx.store.paths())
            .unwrap()
            .into_iter()
            .filter(|entry| entry.entry == TranscriptKind::Assistant)
            .count();
        let active_after_late = crate::store::active_time::read_for_keys(
            fx.store.runtime_paths(),
            [("muse", fx.session_id.as_str())],
        )
        .into_iter()
        .next()
        .is_some_and(|record| record.active);
        let messages_after_late = fx.store.list_messages().unwrap().len();
        let rest_booked_after_late = crate::store::call::load(fx.store.paths(), &fx.launch_id)
            .unwrap()
            .and_then(|call| call.rest_booked_at)
            .is_some();
        let idle_stops_after_late = crate::store::idle_stop::read(fx.store.paths()).len();

        // Live Turn B Stop settles the run cleanly afterward.
        if let Some(result_file) = &run.result_file {
            std::fs::write(result_file, "result from turn b").unwrap();
        }
        fx.apply(
            "Stop",
            t0 + std::time::Duration::from_secs(5),
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-b",
                "last_assistant_message": "final from turn b"
            }),
            false,
        );
        let after_live = crate::harness::run::load(fx.store.paths(), &run.run_id).unwrap();
        let rest_booked_after_live = crate::store::call::load(fx.store.paths(), &fx.launch_id)
            .unwrap()
            .and_then(|call| call.rest_booked_at)
            .is_some();
        let idle_stops_after_live = crate::store::idle_stop::read(fx.store.paths()).len();

        actual.push(Outcome {
            label,
            status_after_late: after_late.status,
            parked_after_late: after_late.parked_at.is_some(),
            interrupted_after_late: after_late.interrupted_at.is_some(),
            reminder_after_late: after_late.result_reminder.is_some(),
            message_after_late: after_late.last_message,
            assistant_entries_after_late,
            active_after_late,
            messages_after_late,
            rest_booked_after_late,
            idle_stops_after_late,
            status_after_live: after_live.status,
            message_after_live: after_live.last_message,
            rest_booked_after_live,
            idle_stops_after_live,
        });
    }

    let expected: Vec<_> = cases
        .into_iter()
        .map(|(label, fixture_kind, _, _)| {
            let is_rest = matches!(fixture_kind, FixtureKind::RestStay);
            let live_message = if matches!(fixture_kind, FixtureKind::ResultFileSubagent) {
                "result from turn b"
            } else {
                "final from turn b"
            };
            Outcome {
                label,
                status_after_late: RunStatus::Running,
                parked_after_late: false,
                interrupted_after_late: false,
                reminder_after_late: false,
                message_after_late: None,
                assistant_entries_after_late: 0,
                active_after_late: true,
                messages_after_late: 0,
                rest_booked_after_late: false,
                idle_stops_after_late: 0,
                status_after_live: RunStatus::Completed,
                message_after_live: Some(live_message.to_owned()),
                rest_booked_after_live: is_rest,
                idle_stops_after_live: usize::from(is_rest),
            }
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn late_superseded_turn_report_leaves_live_wait_and_error_sidecar_untouched() {
    use crate::agents::AgentStatus;
    use crate::store::run::RunStatus;
    use crate::transcript::TranscriptKind;

    // 1. Keyless Waiting ask opened on Turn B stays awaiting input across late Turn A Stop and
    //    Interrupt (heartbeat and row clock must not advance past `waiting_since`).
    let mut wait_results = Vec::new();
    for late_event in ["Stop", "Interrupt"] {
        let fx = HookFrameFixture::new("muse", &format!("wait-{late_event}"));
        let t0 = jiff::Timestamp::now() - std::time::Duration::from_secs(20);
        fx.apply(
            "UserPromptSubmit",
            t0,
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-a",
                "prompt": "first"
            }),
            false,
        );
        let turn_b_at = t0 + std::time::Duration::from_secs(1);
        fx.apply(
            "UserPromptSubmit",
            turn_b_at,
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-b",
                "prompt": "second"
            }),
            false,
        );
        let wait_at = t0 + std::time::Duration::from_secs(2);
        fx.apply(
            "PermissionRequest",
            wait_at,
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-b",
                "tool_name": "shell"
            }),
            false,
        );
        fx.apply(
            late_event,
            t0 + std::time::Duration::from_secs(3),
            serde_json::json!({
                "session_id": fx.session_id.as_str(),
                "turn_id": "turn-a",
                "last_assistant_message": "partial from turn a"
            }),
            false,
        );

        let snapshot = fx.store.snapshot().unwrap();
        let row = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id == fx.session_id)
            .expect("agent row present");
        let heartbeat = crate::agent_activity::read_for_keys(
            fx.store.runtime_paths(),
            [("muse", fx.session_id.as_str())],
        )
        .into_iter()
        .next()
        .map(|activity| activity.at);
        wait_results.push((
            late_event,
            row.status,
            row.effective_status(jiff::Timestamp::now()),
            row.is_awaiting_input(),
            row.last_activity == wait_at,
            heartbeat == Some(turn_b_at),
        ));
    }
    assert_eq!(
        wait_results,
        vec![
            (
                "Stop",
                AgentStatus::Waiting,
                AgentStatus::Waiting,
                true,
                true,
                true,
            ),
            (
                "Interrupt",
                AgentStatus::Waiting,
                AgentStatus::Waiting,
                true,
                true,
                true,
            ),
        ]
    );

    // 2. Grok StopFailure for superseded Turn A must not write a turn_error sidecar marker, append
    //    an Error transcript entry, or paint live Turn B as Paused/Failed.
    let mut fx = HookFrameFixture::new("grok", "grok-superseded");
    let run = fx.bind_run(|_, _| {});
    let t0 = jiff::Timestamp::now() - std::time::Duration::from_secs(20);
    fx.apply(
        "UserPromptSubmit",
        t0,
        serde_json::json!({
            "sessionId": fx.session_id.as_str(),
            "promptId": "p1",
            "prompt": "first"
        }),
        false,
    );
    fx.apply(
        "UserPromptSubmit",
        t0 + std::time::Duration::from_secs(1),
        serde_json::json!({
            "sessionId": fx.session_id.as_str(),
            "promptId": "p2",
            "prompt": "second"
        }),
        false,
    );
    fx.apply(
        "StopFailure",
        t0 + std::time::Duration::from_secs(2),
        serde_json::json!({
            "sessionId": fx.session_id.as_str(),
            "promptId": "p1",
            "error": "rate_limit",
            "errorDetails": "HTTP 429",
            "lastAssistantMessage": "partial from p1"
        }),
        false,
    );

    let after_run = crate::harness::run::load(fx.store.paths(), &run.run_id).unwrap();
    let sidecar_error = crate::store::agent_context::read_one(
        fx.store.runtime_paths(),
        "grok",
        fx.session_id.as_str(),
    )
    .and_then(|record| record.context.turn_error);
    let bad_entries = crate::transcript::read_all(fx.store.paths())
        .unwrap()
        .into_iter()
        .filter(|entry| {
            matches!(
                entry.entry,
                TranscriptKind::Error | TranscriptKind::Assistant
            )
        })
        .count();
    let snapshot = fx.store.snapshot().unwrap();
    let row = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == fx.session_id)
        .expect("grok row present");
    assert_eq!(
        (
            after_run.status,
            after_run.last_message.clone(),
            sidecar_error.is_some(),
            bad_entries,
            row.effective_status(jiff::Timestamp::now()),
        ),
        (RunStatus::Running, None, false, 0, AgentStatus::Running),
        "superseded Grok StopFailure must leave run, sidecar, transcript, and card untouched"
    );
}

#[test]
fn opencode_snapshot_frames_leave_edge_consumers_untouched_on_apply_and_replay() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::message::{DeliveryGate, MessageRecord, MessageStatus};
    let mut actual = Vec::new();
    for event in ["client_idle", "client_running"] {
        for repeated in [false, true] {
            for replay in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let workspace =
                    crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
                let paths = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
                let runtime = crate::disk::paths::RuntimePaths::under(
                    workspace.workspace_id.clone(),
                    dir.path(),
                )
                .unwrap();
                let store = crate::Store::open(paths, runtime).unwrap();
                store.record_workspace(&workspace).unwrap();
                let agent = crate::agents::definition_by_kind("opencode").unwrap();
                let mut state =
                    crate::testkit::agent_state("opencode", "session", jiff::Timestamp::now());
                state.launch_id = Some("launch".into());
                state.launched_by = Some(crate::agents::LaunchedBy {
                    kind: crate::ids::AgentKind::new_unchecked("codex"),
                    agent_id: "launcher".into(),
                });
                let run = crate::harness::run::create_peer_prompt(
                    store.paths(),
                    &state,
                    None,
                    agent,
                    "original task",
                    &workspace.worktree_root,
                    crate::store::run::ReportTo::Launcher,
                )
                .unwrap()
                .unwrap();
                let run_before = serde_json::to_value(&run).unwrap();
                let mut message = MessageRecord::new(
                    workspace.workspace_id.clone(),
                    &state,
                    "pending sent prompt".into(),
                    DeliveryGate::Done,
                );
                message.status = MessageStatus::Sent;
                store
                    .queue_message(&message, &workspace.session_name)
                    .unwrap();
                // A one-shot signal delivery row, as an older `loop add --wait` stored it.
                let subscriptions = store.paths().root.join("records/loop-instances.json");
                let row = crate::config::TaskEntry {
                    root: workspace.project_root.clone(),
                    signal: Some("agent.started".into()),
                    matches: Some(std::collections::BTreeMap::from([(
                        "session".into(),
                        "session".into(),
                    )])),
                    wait: Some(crate::config::TaskTarget {
                        kind: crate::ids::AgentKind::new_unchecked("opencode"),
                        session: "recipient".into(),
                        handle: "@recipient".into(),
                    }),
                    ..crate::config::TaskEntry::default()
                };
                let rows = crate::config::Tasks(std::collections::BTreeMap::from([(
                    "arrival".to_owned(),
                    row,
                )]));
                std::fs::create_dir_all(subscriptions.parent().unwrap()).unwrap();
                std::fs::write(&subscriptions, serde_json::to_vec(&rows).unwrap()).unwrap();
                let subscriptions_before = std::fs::read(&subscriptions).unwrap();
                let payload = serde_json::json!({"session_id": "session", "on_screen": true,
                    "session_name": "screen title", "model": "gpt-5.5"});
                let mut decoded = decode_hook(agent, event, &payload);
                let Some(observation) = decoded.lifecycle() else {
                    actual.push((event, repeated, replay, None));
                    continue;
                };
                if repeated {
                    store
                        .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
                            workspace.workspace_id.clone(),
                            &workspace.session_name,
                            "opencode",
                            event,
                            observation,
                        ))
                        .unwrap();
                }
                let frame = crate::store::ingress::HookIngress {
                    soft_compact_claim: None,
                    boot_id: None,
                    schema_version: "1".into(),
                    event_id: crate::EventId::new(),
                    ts: jiff::Timestamp::now(),
                    source: state.kind.clone(),
                    event: Some(event.into()),
                    payload: payload.to_string(),
                    cwd: workspace.project_root.clone(),
                    hook_pid: std::process::id(),
                    env: std::collections::BTreeMap::from([(
                        "RIMZ_RUN_ID".into(),
                        run.run_id.to_string(),
                    )]),
                };
                let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
                if replay {
                    scoped
                        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                            session_name: &workspace.session_name,
                            agent_kind: state.kind.clone(),
                            event_name: event,
                            observation: decoded.lifecycle().unwrap(),
                            spawned_subagents: &[],
                        })
                        .unwrap();
                }
                let recovered = store.read_events().unwrap();
                let non_lifecycle_before = recovered
                    .iter()
                    .filter(|row| row.method != "agent.lifecycle")
                    .map(|row| row.event_id.clone())
                    .collect::<Vec<_>>();
                with_frame_env(
                    &frame,
                    if replay {
                        FrameAttempt::Replay
                    } else {
                        FrameAttempt::First
                    },
                    || {
                        super::super::lifecycle::handle_lifecycle_frame(
                            &workspace,
                            &frame.cwd,
                            &scoped,
                            agent,
                            &mut decoded,
                            &payload,
                            &frame.env,
                            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                            None,
                            &recovered,
                        )
                    },
                )
                .unwrap();
                let events = store.read_events().unwrap();
                let run_after = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
                actual.push((
                    event,
                    repeated,
                    replay,
                    Some([
                        subscriptions_before == std::fs::read(&subscriptions).unwrap_or_default(),
                        run_before == serde_json::to_value(run_after).unwrap(),
                        store.list_messages().unwrap().iter().any(|row| {
                            row.message_id == message.message_id
                                && row.status == MessageStatus::Sent
                        }),
                        non_lifecycle_before
                            == events
                                .iter()
                                .filter(|row| row.method != "agent.lifecycle")
                                .map(|row| row.event_id.clone())
                                .collect::<Vec<_>>(),
                        !store.paths().transcript_dir.exists()
                            || std::fs::read_dir(&store.paths().transcript_dir)
                                .unwrap()
                                .next()
                                .is_none(),
                        crate::store::active_time::read_for_keys(
                            store.runtime_paths(),
                            [("opencode", "session")],
                        )
                        .is_empty(),
                        std::fs::read_dir(&store.runtime_paths().agent_activity_dir)
                            .unwrap()
                            .next()
                            .is_none(),
                    ]),
                ));
            }
        }
    }
    let expected = ["client_idle", "client_running"]
        .into_iter()
        .flat_map(|event| {
            [false, true].into_iter().flat_map(move |repeated| {
                [false, true].map(move |replay| (event, repeated, replay, Some([true; 7])))
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual, expected,
        "snapshots must never reach lifecycle edge consumers"
    );
}

#[test]
fn cold_apply_frame_reads_one_carryover_and_resolves_git_once() {
    for published_base in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut workspace =
            crate::workspace::WorkspaceResolver::resolve_under(&repo, None, dir.path()).unwrap();
        let paths = crate::StatePaths::for_project_root_under(&repo, dir.path()).unwrap();
        let runtime =
            crate::disk::paths::RuntimePaths::under(paths.workspace_id.clone(), dir.path())
                .unwrap();
        let store = crate::Store::open(paths.clone(), runtime).unwrap();
        store.record_workspace(&workspace).unwrap();
        crate::testkit::fleet::seed_ended_carryover(&store, 3_300).unwrap();
        let registration = crate::testkit::fleet::registered_lifecycle(&paths.workspace_id, 0);
        if published_base {
            store.append_event(&registration).unwrap();
            // Changing snapshot identity forces a persisted base before the cold frame.
            workspace.session_name.push_str("-seeded");
            store.record_workspace(&workspace).unwrap();
        } else {
            crate::store::event_log::append(&paths.events_log, &registration).unwrap();
        }
        let raw_len = std::fs::metadata(&paths.agents_carryover).unwrap().len();
        let mut env = crate::workspace::pin_env(&paths.workspace_id, &repo);
        env.insert("HOME".into(), dir.path().display().to_string());
        env.insert("RIMZ_HOME".into(), dir.path().display().to_string());
        env.insert("RIMZ_AGENT_PID".into(), std::process::id().to_string());
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: crate::ids::AgentKind::new_unchecked("claude"),
            event: Some("UserPromptSubmit".into()),
            payload: serde_json::json!({"session_id": "agent-0", "cwd": repo, "prompt": "work"})
                .to_string(),
            cwd: repo,
            hook_pid: std::process::id(),
            env,
        };
        std::thread::spawn(move || {
            let raw_before = crate::testkit::carryover_bytes_parsed();
            let spawns_before = crate::testkit::spawn_count();
            crate::hook_drain::with_frame_env(
                &frame,
                crate::hook_drain::FrameAttempt::First,
                || {
                    super::process_frame(
                        &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                        &frame,
                        &[],
                    )
                },
            )
            .unwrap();
            let projection = store
                .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
                .unwrap();
            let agent = projection
                .agents
                .iter()
                .find(|agent| agent.agent_id == "agent-0")
                .unwrap();
            assert_eq!(agent.status, crate::agents::AgentStatus::Running);
            assert_eq!(agent.prompt.as_deref(), Some("work"));
            assert_eq!(crate::testkit::spawn_count() - spawns_before, 1);
            assert_eq!(
                crate::testkit::carryover_bytes_parsed() - raw_before,
                raw_len
            );
        })
        .join()
        .unwrap();
    }
}

#[test]
fn cold_plain_frames_read_a_constant_number_of_sidecars() {
    let mut budgets = Vec::new();
    for event in ["UserPromptSubmit", "Stop"] {
        let mut counts = Vec::new();
        for population in [8, 216] {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            for args in [
                vec!["init", "-q", "-b", "main"],
                vec![
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.test",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "fixture",
                ],
            ] {
                assert!(
                    std::process::Command::new("git")
                        .current_dir(&repo)
                        .args(args)
                        .status()
                        .unwrap()
                        .success()
                );
            }
            let workspace =
                crate::WorkspaceResolver::resolve_under(&repo, None, dir.path()).unwrap();
            let paths = crate::StatePaths::for_project_root_under(&repo, dir.path()).unwrap();
            let runtime =
                crate::RuntimePaths::under(paths.workspace_id.clone(), dir.path()).unwrap();
            let store = crate::Store::open(paths.clone(), runtime).unwrap();
            store.record_workspace(&workspace).unwrap();
            for slot in 0..population {
                crate::store::event_log::append(
                    &paths.events_log,
                    &crate::testkit::fleet::registered_lifecycle(&paths.workspace_id, slot),
                )
                .unwrap();
                crate::store::agent_context::write(
                    store.runtime_paths(),
                    "claude",
                    &format!("agent-{slot}"),
                    &crate::agents::AgentContext::new("claude", jiff::Timestamp::now()),
                    None,
                    false,
                )
                .unwrap();
            }
            let mut env = crate::workspace::pin_env(&paths.workspace_id, &repo);
            env.insert("HOME".into(), dir.path().display().to_string());
            env.insert("RIMZ_HOME".into(), dir.path().display().to_string());
            env.insert("RIMZ_AGENT_PID".into(), std::process::id().to_string());
            let frame = crate::store::ingress::HookIngress {
                soft_compact_claim: None,
                boot_id: None,
                schema_version: "1".into(),
                event_id: crate::EventId::new(),
                ts: jiff::Timestamp::now(),
                source: crate::ids::AgentKind::new_unchecked("claude"),
                event: Some(event.into()),
                payload: serde_json::json!({
                    "session_id": "agent-0", "cwd": repo, "prompt": "work",
                    "last_assistant_message": "done"
                })
                .to_string(),
                cwd: repo,
                hook_pid: std::process::id(),
                env,
            };
            counts.push(
                std::thread::spawn(move || {
                    let before = crate::testkit::sidecar_read_counts();
                    crate::hook_drain::with_frame_env(
                        &frame,
                        crate::hook_drain::FrameAttempt::First,
                        || {
                            super::process_frame(
                                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                                &frame,
                                &[],
                            )
                        },
                    )
                    .unwrap();
                    let after = crate::testkit::sidecar_read_counts();
                    let projection = store
                        .runtime_projection(crate::store::RuntimeScope::Audit)
                        .unwrap();
                    let agent = projection
                        .agents
                        .iter()
                        .find(|agent| agent.agent_id == "agent-0")
                        .unwrap();
                    assert_eq!(
                        agent.status,
                        if event == "UserPromptSubmit" {
                            crate::agents::AgentStatus::Running
                        } else {
                            crate::agents::AgentStatus::Success
                        }
                    );
                    let entries = crate::transcript::read_all(store.paths()).unwrap();
                    assert!(entries.iter().any(|entry| entry.ingress.as_ref()
                        == Some(&frame.event_id)
                        && entry.text
                            == if event == "UserPromptSubmit" {
                                "work"
                            } else {
                                "done"
                            }));
                    (after.0 - before.0, after.1 - before.1, after.2 - before.2)
                })
                .join()
                .unwrap(),
            );
        }
        budgets.push(counts);
    }
    assert_eq!(
        budgets.iter().map(|counts| counts[0]).collect::<Vec<_>>(),
        budgets.iter().map(|counts| counts[1]).collect::<Vec<_>>(),
        "prompt and Stop sidecar work must not grow with the fleet"
    );
    // Parses include the direct reads that locked sidecar updates make; no frame
    // enumerates the context directory.
    for counts in budgets {
        assert_eq!((counts[0].1, counts[0].2), (0, 3), "{counts:?}");
    }
}

/// A team member's tool use can raise no team signal, so its frame reads no
/// room-wide sidecars for the team address view.
#[test]
fn cold_team_tool_frames_read_a_constant_number_of_sidecars() {
    use crate::harness::launch::ENV_TEAM;
    use crate::hook_drain::{FrameAttempt, with_frame_env};

    let mut counts = Vec::new();
    for population in [8, 216] {
        let (_dir, store) = hooks_test_store();
        let store = std::sync::Arc::new(store);
        for slot in 0..population {
            crate::store::event_log::append(
                &store.paths().events_log,
                &crate::testkit::fleet::registered_lifecycle(&store.paths().workspace_id, slot),
            )
            .unwrap();
            crate::store::agent_context::write(
                store.runtime_paths(),
                "claude",
                &format!("agent-{slot}"),
                &crate::agents::AgentContext::new("claude", jiff::Timestamp::now()),
                None,
                false,
            )
            .unwrap();
        }
        let adapter = crate::agents::definition_by_kind("claude").unwrap();
        let env = std::collections::BTreeMap::from([(ENV_TEAM.to_owned(), "forge".to_owned())]);
        let apply = |event: &'static str, payload: serde_json::Value| {
            let store = std::sync::Arc::clone(&store);
            let env = env.clone();
            std::thread::spawn(move || {
                let frame = crate::store::ingress::HookIngress {
                    soft_compact_claim: None,
                    boot_id: None,
                    schema_version: "1".into(),
                    event_id: crate::EventId::new(),
                    ts: jiff::Timestamp::now(),
                    source: adapter.spec().kind_id(),
                    event: Some(event.into()),
                    payload: payload.to_string(),
                    cwd: "/tmp/hooks-test".into(),
                    hook_pid: std::process::id(),
                    env,
                };
                let before = crate::testkit::sidecar_read_counts();
                with_frame_env(&frame, FrameAttempt::First, || {
                    let mut decoded = adapter.decode_hook(event, &payload, &frame.env).unwrap();
                    handle_lifecycle_hook(
                        &hooks_test_workspace(Some("main")),
                        &store,
                        adapter,
                        &mut decoded,
                        &payload,
                        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                        None,
                    )
                    .unwrap()
                });
                let after = crate::testkit::sidecar_read_counts();
                (after.0 - before.0, after.1 - before.1, after.2 - before.2)
            })
            .join()
            .unwrap()
        };
        apply("SessionStart", serde_json::json!({"session_id": "leader"}));
        apply(
            "UserPromptSubmit",
            serde_json::json!({"session_id": "leader", "prompt": "work"}),
        );
        let events = std::fs::metadata(&store.paths().events_log).unwrap().len();
        let tool = apply(
            "PostToolUse",
            serde_json::json!({
                "session_id": "leader", "tool_name": "Bash",
                "tool_input": {"command": "true"}, "tool_response": {}
            }),
        );
        assert!(
            std::fs::metadata(&store.paths().events_log).unwrap().len() > events,
            "the tool use appended an event"
        );
        counts.push(tool);
    }
    assert_eq!(
        counts[0], counts[1],
        "a team member's tool frame must not read sidecars per room row: {counts:?}"
    );
}

#[test]
fn cold_team_frames_read_a_constant_number_of_run_records() {
    use crate::harness::launch::ENV_TEAM;
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::run::{RunRecord, RunStatus, TeamRun};

    let mut reads = Vec::new();
    for terminal in [4, 40] {
        let (_dir, store) = hooks_test_store();
        let store = std::sync::Arc::new(store);
        let adapter = crate::agents::definition_by_kind("claude").unwrap();
        let instance = crate::ids::TeamInstanceId::new("forge", None).unwrap();
        let team_run = |launch: &str, status: RunStatus| {
            let mut run = RunRecord::new(
                store.paths().workspace_id.clone(),
                adapter.spec().kind_id(),
                crate::agents::PermissionMode::Auto,
                "task".into(),
                "/tmp/hooks-test".into(),
            );
            run.status = status;
            run.team = Some(TeamRun {
                launch_id: launch.into(),
                instance: instance.clone(),
            });
            crate::harness::run::create(store.paths(), &run).unwrap();
            run
        };
        for _ in 0..terminal {
            team_run("leader", RunStatus::Completed);
        }
        let open = team_run("leader", RunStatus::Running);
        let env = std::collections::BTreeMap::from([(ENV_TEAM.to_owned(), "forge".to_owned())]);
        let apply = |event: &'static str, payload: serde_json::Value| {
            let store = std::sync::Arc::clone(&store);
            let env = env.clone();
            std::thread::spawn(move || {
                let frame = crate::store::ingress::HookIngress {
                    soft_compact_claim: None,
                    boot_id: None,
                    schema_version: "1".into(),
                    event_id: crate::EventId::new(),
                    ts: jiff::Timestamp::now(),
                    source: adapter.spec().kind_id(),
                    event: Some(event.into()),
                    payload: payload.to_string(),
                    cwd: "/tmp/hooks-test".into(),
                    hook_pid: std::process::id(),
                    env,
                };
                let before = crate::testkit::run_record_reads();
                with_frame_env(&frame, FrameAttempt::First, || {
                    let mut decoded = adapter.decode_hook(event, &payload, &frame.env).unwrap();
                    handle_lifecycle_hook(
                        &hooks_test_workspace(Some("main")),
                        &store,
                        adapter,
                        &mut decoded,
                        &payload,
                        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                        None,
                    )
                    .unwrap()
                });
                crate::testkit::run_record_reads() - before
            })
            .join()
            .unwrap()
        };
        apply("SessionStart", serde_json::json!({"session_id": "leader"}));
        let stop = apply(
            "Stop",
            serde_json::json!({"session_id": "leader", "last_assistant_message": "done"}),
        );
        let answered = crate::harness::run::load(store.paths(), &open.run_id).unwrap();
        assert_eq!(
            answered.last_message.as_deref(),
            Some("done"),
            "the frame found the open team run"
        );
        reads.push(stop);
    }
    assert_eq!(
        reads[0], reads[1],
        "a cold team frame's run-record reads must not grow with terminal runs: {reads:?}"
    );
}

#[test]
fn delayed_progress_hook_preserves_credit_limit_park_instead_of_stall() {
    use crate::agents::{
        AgentContext, AgentState, AgentStatus, AgentTurnError, PermissionMode, TurnErrorClass,
    };
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::run::{RunRecord, RunStatus};
    use crate::store::snapshot::SidebarSnapshot;
    use std::time::Duration;

    let (dir, store) = hooks_test_store();
    let now = jiff::Timestamp::now();
    let ingress_at = now - Duration::from_secs(10);
    let marker_at = now - Duration::from_secs(5);
    let label = "Your workspace is out of credits. Ask your workspace owner to refill in order to continue.";
    let parent = AgentState::stub("claude", "parent", AgentStatus::Sleeping);
    let mut child = AgentState::stub("codex", "child", AgentStatus::Running);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.last_activity = ingress_at - Duration::from_secs(1);
    let mut context = AgentContext::new("codex", marker_at);
    context.turn_error = Some(AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: marker_at,
        label: Some(label.to_owned()),
        refill_at: None,
    });
    child.context = Some(context);
    let mut run = RunRecord::new(
        store.paths().workspace_id.clone(),
        child.kind.clone(),
        PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.agent_id = Some(child.agent_id.clone());
    let payload = serde_json::json!({"session_id": "child", "tool_name": "Bash", "tool_input": {"command": "true"}});
    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: ingress_at,
        source: child.kind.clone(),
        event: Some("PostToolUse".into()),
        payload: payload.to_string(),
        cwd: "/tmp/hooks-test".into(),
        hook_pid: std::process::id(),
        env: std::collections::BTreeMap::from([(
            "HOME".into(),
            dir.path().to_string_lossy().into_owned(),
        )]),
    };
    let adapter = crate::agents::definition_by_kind("codex").unwrap();
    with_frame_env(&frame, FrameAttempt::First, || {
        let mut decoded = adapter
            .decode_hook("PostToolUse", &payload, &frame.env)
            .unwrap();
        handle_lifecycle_hook(
            &hooks_test_workspace(None),
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            adapter,
            &mut decoded,
            &payload,
            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
    });
    let activity =
        crate::agent_activity::read_for_keys(store.runtime_paths(), [("codex", "child")]);
    let snapshot = SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![parent, child],
        now,
    )
    .with_agent_activity(&activity);
    let park = crate::harness::park_notice::unnoticed_park(&run, &snapshot.agents, snapshot.now)
        .expect("delayed hook apply must not hide the child's credit-limit park");
    let (class, error) = park.child.displayed_turn_error(snapshot.now).unwrap();
    assert_eq!(class, TurnErrorClass::PausedRateLimit);
    assert_eq!(error.label.as_deref(), Some(label));
    assert_eq!(park.child.last_activity, ingress_at);
    assert_eq!(activity[0].tool_at, Some(ingress_at));
    assert!(
        crate::harness::stall_notice::unnoticed_stall(
            &run,
            &snapshot.agents,
            &crate::agents::ParkDemotion::default(),
            now + Duration::from_secs(1_800),
            1_800,
            60,
            |_| crate::harness::park_notice::Continuation::Off,
        )
        .is_none(),
        "the limit marker suppresses silent_child_for even past the stall window"
    );
}

#[test]
fn lifecycle_records_pane_roles_for_roots_and_native_children() {
    use crate::harness::launch::{ENV_AGENT_PROFILE, ENV_AGENT_ROLE, ENV_RUN_ID, ENV_TEAM};
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::run::RunRecord;
    for (subagent, profile, native_child, team, role) in [
        (Some(true), Some("fast"), false, None, None),
        (Some(true), None, false, None, None),
        (Some(false), Some("peer"), false, None, None),
        (None, None, false, None, None),
        (Some(true), Some("fast"), true, None, None),
        (
            None,
            Some("plain-profile"),
            false,
            Some("forge"),
            Some("coder"),
        ),
        (
            None,
            Some("plain-profile"),
            true,
            Some("forge"),
            Some("coder"),
        ),
        (None, Some("solo.dotted"), false, None, None),
        (None, Some("peer"), false, Some("forge"), None),
        (None, None, false, Some("forge"), None),
        (None, Some("peer"), false, None, Some("inline")),
        (
            Some(true),
            Some("fast"),
            false,
            Some("forge"),
            Some("coder"),
        ),
    ] {
        let (_dir, store) = hooks_test_store();
        let adapter = crate::agents::definition_by_kind("claude").unwrap();
        let mut env = std::collections::BTreeMap::new();
        if let Some(subagent) = subagent {
            let mut run = RunRecord::new(
                store.paths().workspace_id.clone(),
                adapter.spec().kind_id(),
                crate::agents::PermissionMode::Auto,
                "task".into(),
                "/tmp/hooks-test".into(),
            );
            run.subagent = subagent;
            env.insert(ENV_RUN_ID.into(), run.run_id.to_string());
            crate::harness::run::create(store.paths(), &run).unwrap();
        }
        if let Some(profile) = profile {
            env.insert(ENV_AGENT_PROFILE.into(), profile.into());
        }
        if let Some(team) = team {
            env.insert(ENV_TEAM.into(), team.into());
        }
        if let Some(role) = role {
            env.insert(ENV_AGENT_ROLE.into(), role.into());
        }
        let payload = if native_child {
            serde_json::json!({"session_id":"parent", "agent_id":"child", "agent_type":"review"})
        } else {
            serde_json::json!({"session_id":"parent"})
        };
        let event = if native_child {
            "SubagentStart"
        } else {
            "SessionStart"
        };
        let frame_for =
            |event: &str, payload: &serde_json::Value| crate::store::ingress::HookIngress {
                soft_compact_claim: None,
                boot_id: None,
                schema_version: "1".into(),
                event_id: crate::EventId::new(),
                ts: jiff::Timestamp::now(),
                source: adapter.spec().kind_id(),
                event: Some(event.into()),
                payload: payload.to_string(),
                cwd: "/tmp/hooks-test".into(),
                hook_pid: std::process::id(),
                env: env.clone(),
            };
        let frame = frame_for(event, &payload);
        let feed_event = |event: &str, payload: &serde_json::Value| {
            let frame = frame_for(event, payload);
            with_frame_env(&frame, FrameAttempt::First, || {
                let mut decoded = adapter.decode_hook(event, payload, &frame.env).unwrap();
                handle_lifecycle_hook(
                    &hooks_test_workspace(Some("main")),
                    &store,
                    adapter,
                    &mut decoded,
                    payload,
                    crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                    None,
                )
                .unwrap()
            })
        };
        let feed = || feed_event(event, &payload);
        let reply = feed();
        let path = store
            .runtime_paths()
            .spending_history
            .roles(frame.ts.to_zoned_datetime(jiff::tz::TimeZone::UTC).year());
        assert!(path.exists(), "hook must persist session provenance");
        let before = std::fs::read(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&before).unwrap();
        assert_eq!(
            saved["session"],
            if native_child { "child" } else { "parent" }
        );
        assert_eq!(
            saved["role"],
            if subagent == Some(true) {
                "subagent"
            } else {
                "agent"
            }
        );
        assert_eq!(
            saved["profile"].as_str(),
            profile.or((subagent == Some(true)).then_some("claude"))
        );
        if subagent == Some(true) {
            assert!(saved.get("seat").is_none());
        } else {
            assert_eq!(
                saved["seat"],
                match team {
                    Some(team) => serde_json::json!({
                        "team": team,
                        "role": role.or(profile).unwrap_or("claude"),
                    }),
                    None => serde_json::json!("solo"),
                }
            );
        }
        feed();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        if !native_child {
            std::fs::remove_file(&path).unwrap();
            feed_event(
                "UserPromptSubmit",
                &serde_json::json!({"session_id":"parent", "prompt":"go"}),
            );
            assert!(
                !path.exists(),
                "a frame for a session already in the room must not reach the index"
            );
            feed();
            let again: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                (&again["session"], &again["role"]),
                (&saved["session"], &saved["role"]),
                "a registering frame indexes a session the room already knows"
            );
        }
        let directory = store.runtime_paths().spending_history.roles_dir();
        std::fs::remove_dir_all(&directory).unwrap();
        std::fs::write(&directory, b"not a directory").unwrap();
        assert_eq!(
            feed(),
            reply,
            "provenance write failure must not fail or alter the hook reply"
        );
    }
}

#[test]
fn lifecycle_records_subagent_owners_for_the_pane_and_native_children() {
    use crate::harness::launch::{ENV_AGENT_ID, ENV_RUN_ID};
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use serde_json::json;

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (subagent, parent_exists, team) in [
        (true, true, Some("forge")),
        (true, true, None),
        (true, false, None),
        (false, true, Some("forge")),
    ] {
        let (_dir, store) = hooks_test_store();
        let adapter = crate::agents::definition_by_kind("claude").unwrap();
        let mut run = crate::store::run::RunRecord::new(
            store.paths().workspace_id.clone(),
            adapter.spec().kind_id(),
            crate::agents::PermissionMode::Auto,
            "work".into(),
            "/tmp/hooks-test".into(),
        );
        run.subagent = subagent;
        crate::harness::run::create(store.paths(), &run).unwrap();
        for (session, kind) in [("owner-launch", "codex"), ("pane-launch", "claude")] {
            if session == "owner-launch" && !parent_exists {
                continue;
            }
            let mut observation =
                AgentLifecycleObservation::new(Some(session.into()), LifecycleSignal::Registered);
            if session == "owner-launch" {
                observation.launch.profile = Some("planner".into());
                observation.launch.team = team.map(Into::into);
                observation.launch.role = Some("coder".into());
            } else {
                observation.launch.parent_agent_id = Some("owner-launch".into());
                observation.launch.parent_agent_kind =
                    Some(crate::ids::AgentKind::new_unchecked("codex"));
            }
            store
                .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                    session_name: "hooks-test",
                    agent_kind: crate::ids::AgentKind::new_unchecked(kind),
                    event_name: "seed",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        for (event, payload) in [
            ("SessionStart", json!({"session_id":"pane-launch"})),
            (
                "SubagentStart",
                json!({"session_id":"pane-launch", "agent_id":"native-child"}),
            ),
        ] {
            let frame = crate::store::ingress::HookIngress {
                soft_compact_claim: None,
                boot_id: None,
                schema_version: "1".into(),
                event_id: crate::EventId::new(),
                ts: jiff::Timestamp::now(),
                source: adapter.spec().kind_id(),
                event: Some(event.into()),
                payload: payload.to_string(),
                cwd: "/tmp/hooks-test".into(),
                hook_pid: std::process::id(),
                env: std::collections::BTreeMap::from([
                    (ENV_RUN_ID.into(), run.run_id.to_string()),
                    (ENV_AGENT_ID.into(), "pane-launch".into()),
                ]),
            };
            with_frame_env(&frame, FrameAttempt::First, || {
                let mut decoded = adapter.decode_hook(event, &payload, &frame.env).unwrap();
                handle_lifecycle_hook(
                    &hooks_test_workspace(Some("main")),
                    &store,
                    adapter,
                    &mut decoded,
                    &payload,
                    crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                    None,
                )
                .unwrap();
            });
        }
        let path = store.runtime_paths().spending_history.roles(
            jiff::Timestamp::now()
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .year(),
        );
        let records = std::fs::read_to_string(path).unwrap();
        for line in records.lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            actual.push((row["session"].clone(), row["owner"].clone()));
            expected.push((
                row["session"].clone(),
                if !subagent || !parent_exists {
                    json!(null)
                } else if let Some(team) = team {
                    json!({"team":team, "role":"coder"})
                } else {
                    json!({"profile":"planner"})
                },
            ));
        }
        assert_eq!(records.lines().count(), 2);
    }
    assert_eq!(actual, expected);
}

#[test]
fn sandbox_path_mapping_preserves_rebound_roots_and_maps_native_path_lists() {
    let (_dir, store) = hooks_test_store();
    let home = store.paths().root.join("home");
    let unit = store.paths().temp_unit_dir(Some("scout"));
    let mut frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: crate::ids::AgentKind::new_unchecked("claude"),
        event: Some("SessionStart".into()),
        payload: serde_json::json!({"cwd": "/tmp/work", "transcript_path": "/var/tmp/tail.jsonl", "prompt": "/tmp/user text"}).to_string(),
        cwd: home.clone(),
        hook_pid: std::process::id(),
        env: std::collections::BTreeMap::from([
            ("RIMZ_AGENT_NAME".into(), "scout".into()),
            ("HOME".into(), home.display().to_string()),
            ("TMPDIR".into(), "/tmp".into()),
            ("ZELLIJ_SOCKET_DIR".into(), "/tmp/hook-zellij".into()),
            ("TMUX".into(), "/tmp/hook-tmux/default,123,0".into()),
            ("PATH".into(), "/tmp/bin:/var/tmp/tools:/usr/bin".into()),
            ("PI_AGENT_DIR".into(), "/tmp/one,/var/tmp/two".into()),
            ("CLAUDE_CONFIG_DIR".into(), "/tmp/account,/var/tmp/other".into()),
        ]),
    };
    let mounts = crate::sandbox::MountPlan {
        mounts: vec![
            crate::sandbox::Mount::Bind {
                source: home.clone(),
                target: home.clone(),
            },
            crate::sandbox::Mount::Bind {
                source: "/tmp/hook-zellij".into(),
                target: "/tmp/hook-zellij".into(),
            },
        ],
    };
    frame.env.insert(
        crate::config::Isolation::SCOPED_HOST_PATHS_ENV.into(),
        serde_json::to_string(&mounts.host_bound_paths()).unwrap(),
    );
    for isolation in ["sandbox", "scoped"] {
        let mut frame = frame.clone();
        frame.env.insert("RIMZ_ISOLATION".into(), isolation.into());
        super::map_sandbox_paths(&store, &mut frame).unwrap();
        assert_eq!(frame.cwd, home);
        assert_eq!(frame.env["HOME"], home.display().to_string());
        assert_eq!(frame.env["TMPDIR"], unit.display().to_string());
        assert_eq!(frame.env["ZELLIJ_SOCKET_DIR"], "/tmp/hook-zellij");
        assert_eq!(frame.env["TMUX"], "/tmp/hook-tmux/default,123,0");
        assert_eq!(
            frame.env["PATH"],
            format!("{}/bin:{}/tools:/usr/bin", unit.display(), unit.display())
        );
        assert_eq!(
            frame.env["PI_AGENT_DIR"],
            format!("{}/one,{}/two", unit.display(), unit.display())
        );
        assert_eq!(
            frame.env["CLAUDE_CONFIG_DIR"],
            format!("{}/account,{}/other", unit.display(), unit.display())
        );
        let payload: serde_json::Value = serde_json::from_str(&frame.payload).unwrap();
        assert_eq!(payload["cwd"], unit.join("work").display().to_string());
        assert_eq!(
            payload["transcript_path"],
            unit.join("tail.jsonl").display().to_string()
        );
        assert_eq!(payload["prompt"], "/tmp/user text");
    }
}

fn hooks_test_workspace(worktree_branch: Option<&str>) -> crate::ResolvedWorkspace {
    crate::ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(std::path::Path::new(
            "/tmp/hooks-test",
        )),
        project_root: std::path::PathBuf::from("/tmp/hooks-test"),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: std::path::PathBuf::from("/tmp/hooks-test"),
        worktree_branch: worktree_branch.map(ToOwned::to_owned),
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    }
}

/// Antigravity with a fixed table of provider-native children in place of its transcript
/// correlation. Any id outside this list is uncorrelated: a test of a child's hook asserts the
/// child row's `parent_agent_id` before it asserts an absence.
#[derive(Default)]
struct CorrelationTestAdapter {
    correlation_calls: AtomicUsize,
}

fn hook_definition<T>(provider: &'static T) -> crate::agents::AgentDefinition
where
    T: crate::agents::capabilities::AgentIntegration,
{
    crate::agents::AgentDefinition::new(provider)
}

impl crate::agents::capabilities::CoreCapability for CorrelationTestAdapter {
    fn spec(&self) -> &'static crate::agents::AgentSpec {
        crate::agents::definition_by_kind("antigravity")
            .unwrap()
            .spec()
    }
}

impl crate::agents::capabilities::HookCapability for CorrelationTestAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &serde_json::Value,
        login_env: &std::collections::BTreeMap<String, String>,
    ) -> crate::agents::Result<crate::agents::HookOutput> {
        let mut decoded = crate::agents::definition_by_kind("antigravity")
            .unwrap()
            .decode_hook(event_name, payload, login_env)?;
        decoded.update_lifecycle(|observation| {
            observation.pane_id = Some(id("terminal_77"));
        });
        Ok(decoded)
    }

    fn correlate_subagent(
        &self,
        input: crate::agents::SubagentCorrelationInput<'_>,
    ) -> Option<crate::agents::SubagentCorrelation> {
        self.correlation_calls.fetch_add(1, Ordering::Relaxed);
        let child = input.child_agent_id.as_str();
        let parent = input.parent_agent_id.as_str();
        let matches = match child {
            "child-clean" | "child-failed" | "child-parked" | "child-recovered" => parent == "root",
            "nested-child" => parent == "child-clean",
            "ambiguous-child" => {
                matches!(parent, "ambiguous-parent-a" | "ambiguous-parent-b")
            }
            "cycle-child" => parent == "cycle-parent",
            _ => false,
        };
        matches.then(|| crate::agents::SubagentCorrelation {
            agent_name: Some(format!("name-{child}")),
            role: Some(format!("role-{child}")),
            task: Some(format!("task-{child}")),
            prompt: Some(format!("prompt-{child}")),
            model: None,
        })
    }

    fn spawned_subagents(
        &self,
        input: crate::agents::SubagentSpawnInput<'_>,
    ) -> Vec<crate::agents::SpawnedSubagent> {
        let child =
            |id: &'static str, name: &'static str, role: &'static str, prompt: &'static str| {
                crate::agents::SpawnedSubagent {
                    child_agent_id: AgentSessionId::from(id),
                    agent_name: Some(name.to_owned()),
                    role: Some(role.to_owned()),
                    prompt: Some(prompt.to_owned()),
                    model: None,
                    usage: Default::default(),
                    finished: true,
                    interrupted: false,
                }
            };
        match input.parent_agent_id.as_str() {
            "late-root" => vec![
                child(
                    "late-child-clean",
                    "clean-name",
                    "clean-role",
                    "clean prompt",
                ),
                child(
                    "late-child-failed",
                    "failed-name",
                    "failed-role",
                    "failed prompt",
                ),
            ],
            "reaped-root" => vec![child(
                "late-child-reaped",
                "reaped-name",
                "reaped-role",
                "reaped prompt",
            )],
            _ => Vec::new(),
        }
    }
}

fn antigravity_payload(agent_id: &str) -> serde_json::Value {
    serde_json::json!({
        "conversationId": agent_id,
        "workspacePaths": ["/tmp/hooks-test"],
        "transcriptPath": format!("/tmp/{agent_id}.jsonl"),
    })
}

fn feed_antigravity(
    store: &crate::Store,
    adapter: &crate::agents::AgentDefinition,
    event_name: &str,
    payload: serde_json::Value,
) {
    let mut decoded = decode_hook(adapter, event_name, &payload);
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        store,
        adapter,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
}

fn antigravity_row(store: &crate::Store, agent_id: &str) -> crate::agents::AgentState {
    store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == agent_id)
        .cloned()
        .unwrap()
}

fn create_antigravity_child_run(
    store: &crate::Store,
    agent_id: &str,
) -> crate::store::run::RunRecord {
    let mut run = crate::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("antigravity"),
        crate::agents::PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    run.subagent = true;
    run.status = crate::store::run::RunStatus::Running;
    run.agent_id = Some(agent_id.into());
    crate::harness::run::create(store.paths(), &run).unwrap();
    run
}

fn write_antigravity_transcript(
    home: &std::path::Path,
    agent_id: &str,
    reply: &str,
) -> std::path::PathBuf {
    let path = home
        .join(".gemini/antigravity-cli/brain")
        .join(agent_id)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let user = serde_json::json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": "2026-07-13T23:23:08Z",
        "content": "run task",
    });
    let assistant = serde_json::json!({
        "step_index": 1,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": "2026-07-13T23:23:09Z",
        "content": reply,
    });
    std::fs::write(&path, format!("{user}\n{assistant}\n")).unwrap();
    path
}

struct CopilotCorrelationAdapter;

impl crate::agents::capabilities::CoreCapability for CopilotCorrelationAdapter {
    fn spec(&self) -> &'static crate::agents::AgentSpec {
        crate::agents::definition_by_kind("copilot").unwrap().spec()
    }
}

impl crate::agents::capabilities::HookCapability for CopilotCorrelationAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &serde_json::Value,
        login_env: &std::collections::BTreeMap<String, String>,
    ) -> crate::agents::Result<crate::agents::HookOutput> {
        let mut decoded = crate::agents::definition_by_kind("copilot")
            .unwrap()
            .decode_hook(event_name, payload, login_env)?;
        decoded.update_lifecycle(|observation| {
            observation.pane_id = Some(id("terminal_88"));
        });
        Ok(decoded)
    }

    fn correlate_subagent(
        &self,
        input: crate::agents::SubagentCorrelationInput<'_>,
    ) -> Option<crate::agents::SubagentCorrelation> {
        crate::agents::definition_by_kind("copilot")
            .unwrap()
            .correlate_subagent(input)
    }

    fn spawned_subagents(
        &self,
        input: crate::agents::SubagentSpawnInput<'_>,
    ) -> Vec<crate::agents::SpawnedSubagent> {
        crate::agents::definition_by_kind("copilot")
            .unwrap()
            .spawned_subagents(input)
    }
}

fn feed_copilot(store: &crate::Store, event_name: &str, payload: serde_json::Value) {
    let adapter = hook_definition(Box::leak(Box::new(CopilotCorrelationAdapter)));
    let mut decoded = decode_hook(&adapter, event_name, &payload);
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        store,
        &adapter,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
}

struct PiAdoptionTestAdapter {
    pane_id: PaneId,
}

impl crate::agents::capabilities::CoreCapability for PiAdoptionTestAdapter {
    fn spec(&self) -> &'static crate::agents::AgentSpec {
        crate::agents::definition_by_kind("pi").unwrap().spec()
    }
}

impl crate::agents::capabilities::HookCapability for PiAdoptionTestAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &serde_json::Value,
        login_env: &std::collections::BTreeMap<String, String>,
    ) -> crate::agents::Result<crate::agents::HookOutput> {
        let mut decoded = crate::agents::definition_by_kind("pi")
            .unwrap()
            .decode_hook(event_name, payload, login_env)?;
        decoded.update_lifecycle(|observation| {
            observation.pane_id = Some(self.pane_id.clone());
        });
        Ok(decoded)
    }
}

fn feed_pi(
    store: &crate::Store,
    adapter: &crate::agents::AgentDefinition,
    event_name: &str,
    payload: serde_json::Value,
) {
    let mut decoded = decode_hook(adapter, event_name, &payload);
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        store,
        adapter,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
}

fn pi_session_payload(session_id: &str) -> serde_json::Value {
    serde_json::json!({
        "session_id": session_id,
        "cwd": "/tmp/hooks-test",
        "model": "gpt-5.6-sol",
        "effort": "xhigh",
        "context_pct": 12,
        "context_window": 200_000,
        "total_tokens": 24_000,
        "input_tokens": 24_000,
    })
}

fn pi_bridge_payload(parent_id: &str, child_id: &str) -> serde_json::Value {
    serde_json::json!({
        "session_id": parent_id,
        "cwd": "/tmp/hooks-test",
        "subagent_id": child_id,
        "subagent_label": "general-purpose: inspect the bridge",
        "subagent_source": "pi-session",
    })
}

fn adoption_signals(store: &crate::Store) -> Vec<LifecycleSignal> {
    store
        .read_events()
        .unwrap()
        .iter()
        .filter_map(|event| match event.kind() {
            crate::store::event::EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("SubagentAdopted") =>
            {
                Some(payload.observation.signal.clone())
            }
            _ => None,
        })
        .collect()
}

fn seed_subagent_candidate(store: &crate::Store, agent_id: &str, parent_id: &str) {
    let mut candidate = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::SubagentStarted,
    );
    candidate.parent_agent_id = Some(AgentSessionId::from(parent_id));
    candidate.agent_name = Some(agent_id.to_owned());
    candidate.task = Some("seeded candidate".to_owned());
    candidate.pane_id = Some(id("terminal_77"));
    candidate.worktree_path = Some("/tmp/hooks-test".to_owned());
    candidate.transcript_path = Some(format!("/tmp/{agent_id}.jsonl"));
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "hooks-test",
            agent_kind: crate::ids::AgentKind::new_unchecked("antigravity"),
            event_name: "seed-candidate",
            observation: &candidate,
            spawned_subagents: &[],
        })
        .unwrap();
}

fn launch_identity_env(_agent_pid: Option<u32>, var: &'static str) -> Option<String> {
    match var {
        crate::harness::launch::ENV_AGENT_ROLE => Some("coder".to_owned()),
        crate::harness::launch::ENV_TEAM => Some("forge".to_owned()),
        crate::harness::launch::ENV_LAUNCH_GROUP => Some("launch_group_1".to_owned()),
        crate::harness::launch::ENV_LAUNCH_ORDINAL => Some("2".to_owned()),
        crate::harness::launch::ENV_AGENT_PROFILE => Some("codex-coder".to_owned()),
        crate::harness::launch::ENV_AGENT_MODEL => Some("env-model".to_owned()),
        crate::harness::launch::ENV_AGENT_EFFORT => Some("env-effort".to_owned()),
        crate::harness::launch::ENV_AGENT_ID => Some("launch_coder".to_owned()),
        crate::harness::launch::ENV_AGENT_EPOCH => Some("2".to_owned()),
        _ => None,
    }
}

#[test]
fn agent_kind_matches_known_launch_shapes() {
    for (comm, source, expected) in [
        ("claude", "claude", true),
        ("codex", "codex", true),
        ("codex-aarch64-a", "codex", true),
        ("node", "codex", true),
        ("node", "claude", false),
        ("kiro-cli", "kiro", true),
        ("kiro-cli-chat", "kiro", true),
        ("kiro-cli-term", "kiro", false),
        ("zsh", "claude", false),
        ("bash", "codex", false),
    ] {
        assert_eq!(
            matches_agent_kind(comm, source),
            expected,
            "{comm}/{source}"
        );
    }
}

#[test]
fn stop_failure_records_turn_error_transcript_entry() {
    let (_dir, store) = hooks_test_store();
    let workspace = hooks_test_workspace(Some("main"));

    let payload = serde_json::json!({
        "session_id": "sess-1",
        "error": "overloaded",
        "last_assistant_message": "API Error: Response stalled mid-stream. The response above may be incomplete."
    });
    let mut decoded = decode_hook(
        crate::agents::definition_by_kind("claude").unwrap(),
        "StopFailure",
        &payload,
    );
    handle_lifecycle_hook(
        &workspace,
        &store,
        crate::agents::definition_by_kind("claude").unwrap(),
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    let [entry] = entries.as_slice() else {
        panic!("expected one transcript entry, got {entries:?}");
    };
    assert_eq!(entry.entry, crate::transcript::TranscriptKind::Error);
    assert_eq!(entry.kind.as_str(), "claude");
    assert_eq!(entry.agent_id.as_str(), "sess-1");
    assert_eq!(
        entry.channel.as_ref().map(crate::ids::LaneName::as_str),
        Some("root")
    );
    assert_eq!(
        entry.text,
        "API Error: Response stalled mid-stream. The response above may be incomplete."
    );
}

#[test]
fn canonical_droid_prompt_and_worker_stop_record_one_conversation() {
    let (dir, store) = hooks_test_store();
    let workspace = hooks_test_workspace(Some("main"));
    let transcript_path = dir.path().join("droid-session.jsonl");
    std::fs::write(
        &transcript_path,
        concat!(
            "{\"type\":\"session_start\",\"version\":2}\n",
            "{\"type\":\"message\",\"id\":\"user\",\"timestamp\":\"2026-07-13T20:19:51.315Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"ping\"}]}}\n",
            "{\"type\":\"message\",\"id\":\"assistant\",\"parentId\":\"user\",\"timestamp\":\"2026-07-13T20:19:54.616Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"pong\"}]}}\n",
        ),
    )
    .unwrap();
    let path = transcript_path.to_string_lossy();
    let owner_pid = std::process::id();

    let prompt_payload = serde_json::json!({
        "session_id": "droid-session",
        "transcript_path": path,
        "prompt": "ping"
    });
    let mut prompt_decoded = decode_hook(
        crate::agents::definition_by_kind("droid").unwrap(),
        "UserPromptSubmit",
        &prompt_payload,
    );
    handle_lifecycle_hook(
        &workspace,
        &store,
        crate::agents::definition_by_kind("droid").unwrap(),
        &mut prompt_decoded,
        &prompt_payload,
        crate::agents::HookIngressOwner::agent(Some(owner_pid)),
        None,
    )
    .unwrap();
    let stop_payload = serde_json::json!({
        "session_id": "droid-session",
        "transcript_path": path
    });
    let mut stop_decoded = decode_hook(
        crate::agents::definition_by_kind("droid").unwrap(),
        "Stop",
        &stop_payload,
    );
    handle_lifecycle_hook(
        &workspace,
        &store,
        crate::agents::definition_by_kind("droid").unwrap(),
        &mut stop_decoded,
        &stop_payload,
        crate::agents::HookIngressOwner::agent(Some(owner_pid)),
        None,
    )
    .unwrap();

    let entries = crate::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].entry, crate::transcript::TranscriptKind::Prompt);
    assert_eq!(entries[0].text, "ping");
    assert_eq!(
        entries[1].entry,
        crate::transcript::TranscriptKind::Assistant
    );
    assert_eq!(entries[1].text, "pong");
    let user_inputs = crate::agents::spending::user_input::load_in(dir.path());
    assert_eq!(user_inputs.len(), 1);
    assert_eq!(user_inputs[0].kind.as_str(), "droid");
    assert_eq!(
        user_inputs[0].origin.as_deref(),
        Some(std::path::Path::new("/tmp/hooks-test"))
    );
}

#[test]
fn non_pricing_context_merge_does_not_load_a_price_book() {
    let (_dir, store) = hooks_test_store();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let payload = serde_json::json!({"session_id": "no-pricing", "cwd": "/tmp/hooks-test"});
    let mut decoded = decode_hook(agent, "SessionStart", &payload);
    decoded.take_lifecycle();
    assert!(decoded.context_agent_id().is_some());
    let before = crate::agents::pricing::testkit::book_loads();
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        &store,
        agent,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
    assert_eq!(crate::agents::pricing::testkit::book_loads(), before);
}

#[test]
fn context_only_session_end_cleans_up_sidecar() {
    let (_dir, store) = hooks_test_store();
    let agent = crate::agents::definition_by_kind("claude").unwrap();
    let payload = serde_json::json!({"session_id": "context-only", "cwd": "/tmp/hooks-test"});
    let mut decoded = decode_hook(agent, "SessionEnd", &payload);
    decoded.take_lifecycle();
    assert!(decoded.lifecycle().is_none());
    assert_eq!(decoded.context_agent_id().unwrap().as_str(), "context-only");
    let mut context = crate::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.model_id = Some("stale-model".into());
    crate::store::agent_context::merge_observed(
        store.runtime_paths(),
        "claude",
        "context-only",
        context,
    )
    .unwrap();
    assert!(
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "context-only")
            .is_some()
    );
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        &store,
        agent,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
    assert!(
        crate::store::agent_context::read_one(store.runtime_paths(), "claude", "context-only")
            .is_none()
    );
}

#[test]
fn root_launch_identity_fills_from_env_then_config_without_clobbering_payload() {
    let mut observed = root_observation();
    observed.agent_pid = Some(123);
    fill_root_launch_identity(
        &mut observed,
        (Some("cfg-model".to_owned()), Some("cfg-effort".to_owned())),
        (true, true),
        |agent_pid, var| {
            assert_eq!(agent_pid, Some(123));
            launch_identity_env(agent_pid, var)
        },
    );
    assert_eq!(observed.launch.role.as_deref(), Some("coder"));
    assert_eq!(observed.launch.team.as_deref(), Some("forge"));
    assert_eq!(
        observed.launch.launch_group.as_deref(),
        Some("launch_group_1")
    );
    assert_eq!(observed.launch.launch_ordinal, Some(2));
    assert_eq!(observed.launch.profile.as_deref(), Some("codex-coder"));
    assert_eq!(observed.launch.model.as_deref(), Some("env-model"));
    assert_eq!(observed.launch.effort.as_deref(), Some("env-effort"));
    assert_eq!(
        (
            observed.launch_id.as_ref().map(|id| id.as_str()),
            observed.launch.epoch
        ),
        (Some("launch_coder"), Some(2)),
        "the hook stamps the launch and epoch it ran under"
    );

    let mut payload = root_observation();
    payload.launch.role = Some("payload-role".to_owned());
    payload.launch.team = Some("payload-team".to_owned());
    payload.launch.launch_group = Some("payload-group".to_owned());
    payload.launch.launch_ordinal = Some(7);
    payload.launch.profile = Some("payload-profile".to_owned());
    payload.launch.model = Some("payload-model".to_owned());
    payload.launch.effort = Some("payload-effort".to_owned());
    fill_root_launch_identity(
        &mut payload,
        (Some("cfg-model".to_owned()), Some("cfg-effort".to_owned())),
        (true, true),
        launch_identity_env,
    );
    assert_eq!(payload.launch.role.as_deref(), Some("payload-role"));
    assert_eq!(payload.launch.team.as_deref(), Some("payload-team"));
    assert_eq!(
        payload.launch.launch_group.as_deref(),
        Some("payload-group")
    );
    assert_eq!(payload.launch.launch_ordinal, Some(7));
    assert_eq!(payload.launch.profile.as_deref(), Some("payload-profile"));
    assert_eq!(payload.launch.model.as_deref(), Some("payload-model"));
    assert_eq!(payload.launch.effort.as_deref(), Some("payload-effort"));

    let mut configured = root_observation();
    fill_root_launch_identity(
        &mut configured,
        (Some("cfg-model".to_owned()), Some("cfg-effort".to_owned())),
        (true, true),
        |_agent_pid, var| match var {
            crate::harness::launch::ENV_AGENT_ROLE => Some("coder".to_owned()),
            crate::harness::launch::ENV_TEAM => Some("forge".to_owned()),
            crate::harness::launch::ENV_LAUNCH_ORDINAL => Some("not-a-number".to_owned()),
            crate::harness::launch::ENV_AGENT_PROFILE => Some("codex-coder".to_owned()),
            _ => None,
        },
    );
    assert_eq!(configured.launch.model.as_deref(), Some("cfg-model"));
    assert_eq!(configured.launch.effort.as_deref(), Some("cfg-effort"));
    assert_eq!(configured.launch.launch_ordinal, None);
}

#[test]
fn root_launch_identity_seeds_model_and_effort_independently() {
    for seed in [(false, false), (true, false), (false, true)] {
        let mut observed = root_observation();
        fill_root_launch_identity(
            &mut observed,
            (Some("cfg-model".to_owned()), Some("cfg-effort".to_owned())),
            seed,
            launch_identity_env,
        );
        assert_eq!(
            observed.launch.model.as_deref(),
            seed.0.then_some("env-model")
        );
        assert_eq!(
            observed.launch.effort.as_deref(),
            seed.1.then_some("env-effort")
        );
        assert_eq!(observed.launch.role.as_deref(), Some("coder"));
        assert_eq!(observed.launch.team.as_deref(), Some("forge"));
        assert_eq!(
            observed.launch.launch_group.as_deref(),
            Some("launch_group_1")
        );
        assert_eq!(observed.launch.launch_ordinal, Some(2));
        assert_eq!(observed.launch.profile.as_deref(), Some("codex-coder"));
    }
}

#[test]
fn root_identity_rollup_seeds_until_observed_and_hints_the_shown_model() {
    let (_dir, store) = hooks_test_store();
    let claude = crate::agents::definition_by_kind("claude").unwrap();
    assert_eq!(
        root_identity_rollup(&store, "claude", &root_observation()),
        ((true, true), None)
    );

    let payload = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-1",
        "cwd": "/tmp/hooks-test",
        "source": "startup",
        "model": "claude-fable-5-1",
    });
    let mut decoded = decode_hook(claude, "SessionStart", &payload);
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        &store,
        claude,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();

    assert_eq!(
        root_identity_rollup(&store, "claude", &root_observation()),
        ((false, true), Some("claude-fable-5-1".to_owned()))
    );
}

#[test]
fn subagent_launch_identity_is_not_inherited_from_parent_env() {
    let mut observed = root_observation();
    observed.parent_agent_id = Some(AgentSessionId::from("parent-1"));

    fill_root_launch_identity(
        &mut observed,
        (Some("cfg-model".to_owned()), Some("cfg-effort".to_owned())),
        (true, true),
        |_, _| panic!("child identity must not read parent env"),
    );

    assert_eq!(observed.launch.role, None);
    assert_eq!(observed.launch.team, None);
    assert_eq!(observed.launch.launch_group, None);
    assert_eq!(observed.launch.launch_ordinal, None);
    assert_eq!(observed.launch.profile, None);
    assert_eq!(observed.launch.model, None);
    assert_eq!(observed.launch.effort, None);
}

#[test]
fn grok_child_session_hooks_resolve_children_under_the_spawning_parent() {
    let (_dir, store) = hooks_test_store();
    let grok = crate::agents::definition_by_kind("grok").unwrap();
    let feed = |event: &str, payload: serde_json::Value| feed_pi(&store, grok, event, payload);
    let agent = |agent_id: &str| {
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == agent_id)
            .cloned()
            .unwrap()
    };
    let root = |extra: serde_json::Value| {
        let mut payload = serde_json::json!({"sessionId": "grok-root", "cwd": "/tmp/hooks-test"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        payload
    };
    let child = |child_id: &str, extra: serde_json::Value| {
        let mut payload = serde_json::json!({
            "sessionId": child_id,
            "cwd": "/tmp/hooks-test",
            "subagentType": "explore",
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        payload
    };

    feed("session_start", root(serde_json::json!({"source": "new"})));
    feed(
        "user_prompt_submit",
        root(serde_json::json!({"prompt": "go"})),
    );
    for child_id in ["grok-child-ok", "grok-child-failed"] {
        feed(
            "subagent_start",
            root(serde_json::json!({"subagentId": child_id, "subagentType": "explore"})),
        );
        feed(
            "user_prompt_submit",
            child(child_id, serde_json::json!({"prompt": "map it"})),
        );
    }
    feed(
        "subagent_stop",
        child(
            "grok-child-ok",
            serde_json::json!({"subagentId": "grok-child-ok", "phase": "gate"}),
        ),
    );
    feed(
        "session_end",
        child("grok-child-ok", serde_json::json!({"reason": "shutdown"})),
    );
    feed(
        "stop_failure",
        child(
            "grok-child-failed",
            serde_json::json!({"error": "server_error"}),
        ),
    );

    let ok = agent("grok-child-ok");
    assert_eq!(ok.parent_agent_id.as_deref(), Some("grok-root"));
    assert_eq!(ok.status, crate::agents::AgentStatus::Success);
    let failed = agent("grok-child-failed");
    assert_eq!(failed.parent_agent_id.as_deref(), Some("grok-root"));
    assert_eq!(failed.status, crate::agents::AgentStatus::Failed);
    assert_eq!(
        agent("grok-root").status,
        crate::agents::AgentStatus::Running
    );

    feed(
        "stop_cancelled",
        root(serde_json::json!({"reason": "user_interrupt", "cancelledBy": "user"})),
    );
    assert_eq!(agent("grok-root").status, crate::agents::AgentStatus::Idle);
    feed(
        "user_prompt_submit",
        root(serde_json::json!({"prompt": "again"})),
    );
    feed(
        "stop_failure",
        root(serde_json::json!({"error": "invalid_request", "errorDetails": "HTTP 400"})),
    );
    assert_eq!(
        agent("grok-root").status,
        crate::agents::AgentStatus::Failed
    );
}

#[test]
fn qwen_rate_limit_stop_failure_keeps_admitted_subagent_run_open() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::run::RunStatus;

    let (_dir, store) = hooks_test_store();
    let adapter = crate::agents::definition_by_kind("qwen").unwrap();
    let mut run = crate::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("qwen"),
        crate::agents::PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.agent_id = Some("qwen-child".into());
    crate::harness::run::create(store.paths(), &run).unwrap();
    let env =
        std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);
    let payload = serde_json::json!({
        "session_id": "qwen-child",
        "cwd": "/tmp/hooks-test",
        "error": "rate_limit",
        "last_assistant_message": "Rate limit exceeded"
    });
    let ts = jiff::Timestamp::now();
    let workspace = hooks_test_workspace(Some("main"));
    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts,
        source: adapter.spec().kind_id(),
        event: Some("StopFailure".to_owned()),
        payload: serde_json::to_string(&payload).unwrap(),
        cwd: workspace.project_root.clone(),
        hook_pid: std::process::id(),
        env: env.clone(),
    };
    with_frame_env(&frame, FrameAttempt::First, || {
        let mut decoded = adapter.decode_hook("StopFailure", &payload, &env).unwrap();
        handle_lifecycle_hook(
            &workspace,
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            adapter,
            &mut decoded,
            &payload,
            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
    });
    let after = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        after.status,
        RunStatus::Running,
        "Qwen rate-limit StopFailure keeps admitted subagent run open"
    );
    assert_eq!(after.completed_at, None);
}

#[test]
fn correlated_antigravity_children_keep_independent_lifecycle_and_root_parent() {
    let (_dir, store) = hooks_test_store();
    let provider = Box::leak(Box::new(CorrelationTestAdapter::default()));
    let adapter = hook_definition(&*provider);
    let mut root = antigravity_payload("root");
    root["invocationNum"] = serde_json::json!(0);
    root["modelName"] = serde_json::json!("parent-model");
    feed_antigravity(&store, &adapter, "PreInvocation", root);

    let mut clean = antigravity_payload("child-clean");
    clean["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", clean.clone());
    let calls_after_start = provider.correlation_calls.load(Ordering::Relaxed);
    let child = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "child-clean")
        .cloned()
        .unwrap();
    assert_eq!(child.parent_agent_id.as_deref(), Some("root"));
    assert_eq!(child.name.as_deref(), Some("name-child-clean"));
    assert_eq!(child.role.as_deref(), Some("role-child-clean"));
    assert_eq!(child.task.as_deref(), Some("task-child-clean"));
    assert_eq!(child.prompt.as_deref(), Some("prompt-child-clean"));
    assert_eq!(child.status, crate::agents::AgentStatus::Running);
    assert!(child.profile.is_none() && child.team.is_none());
    assert!(child.model.is_none() && child.effort.is_none());

    feed_antigravity(&store, &adapter, "PostToolUse:observed", clean.clone());
    let mut clean_stop = clean;
    clean_stop["fullyIdle"] = serde_json::json!(true);
    clean_stop["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", clean_stop);
    assert_eq!(
        provider.correlation_calls.load(Ordering::Relaxed),
        calls_after_start,
        "a persisted child relation must skip later transcript correlation"
    );
    let child = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "child-clean")
        .cloned()
        .unwrap();
    assert_eq!(child.status, crate::agents::AgentStatus::Success);
    assert_eq!(child.parent_agent_id.as_deref(), Some("root"));

    let mut failed = antigravity_payload("child-failed");
    failed["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", failed.clone());
    failed["fullyIdle"] = serde_json::json!(true);
    failed["terminationReason"] = serde_json::json!("max_steps_exceeded");
    feed_antigravity(&store, &adapter, "Stop", failed);

    let mut parked = antigravity_payload("child-parked");
    parked["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", parked.clone());
    parked["fullyIdle"] = serde_json::json!(false);
    parked["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", parked.clone());
    let parked_state = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "child-parked")
        .cloned()
        .unwrap();
    assert_eq!(parked_state.status, crate::agents::AgentStatus::Running);
    assert_eq!(parked_state.phase, crate::agents::TurnPhase::Parked);
    parked["fullyIdle"] = serde_json::json!(true);
    feed_antigravity(&store, &adapter, "Stop", parked);

    let mut recovered = antigravity_payload("child-recovered");
    recovered["fullyIdle"] = serde_json::json!(true);
    recovered["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", recovered);

    let mut nested = antigravity_payload("nested-child");
    nested["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", nested);

    let mut uncorrelated = antigravity_payload("unrelated-root");
    uncorrelated["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", uncorrelated);

    let agents = store.snapshot_cached().unwrap().agents;
    let state = |id: &str| agents.iter().find(|state| state.agent_id == id).unwrap();
    assert_eq!(
        state("child-failed").status,
        crate::agents::AgentStatus::Failed
    );
    assert_eq!(
        state("child-parked").status,
        crate::agents::AgentStatus::Success
    );
    assert_eq!(
        state("child-recovered").status,
        crate::agents::AgentStatus::Success
    );
    assert_eq!(
        state("child-recovered").parent_agent_id.as_deref(),
        Some("root")
    );
    assert_eq!(
        state("nested-child").parent_agent_id.as_deref(),
        Some("root")
    );
    assert_eq!(state("unrelated-root").parent_agent_id, None);
}

#[test]
fn a_prompt_taken_in_mid_turn_confirms_its_steer_without_opening_a_turn() {
    use crate::store::message::{DeliveryGate, MessageRecord};
    let (_dir, store) = hooks_test_store();
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let mut opener = antigravity_payload("steered");
    opener["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, adapter, "PreInvocation", opener.clone());
    let row = || {
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == "steered")
            .cloned()
            .unwrap()
    };
    let opened = row();
    let steer = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &opened,
        "Also include STEERAPPLE.".to_owned(),
        DeliveryGate::Done,
    );
    store.queue_message(&steer, "hooks-test").unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&steer), "hooks-test")
        .unwrap();

    // What the adapter reports from the PostInvocation of the invocation that took it in.
    let mut decoded = decode_hook(adapter, "PreInvocation", &opener);
    decoded.update_lifecycle(|observation| {
        observation.state_snapshot = Some(true);
        observation.prompt = crate::agents::SanitizedPrompt::new(Some("Also include STEERAPPLE."));
    });
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        &store,
        adapter,
        &mut decoded,
        &opener,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();

    assert!(
        store.list_messages().unwrap().is_empty(),
        "the steer is confirmed delivered"
    );
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    let recorded: Vec<_> = entries
        .iter()
        .filter(|entry| entry.message_id.as_ref() == Some(&steer.message_id))
        .collect();
    assert_eq!(recorded.len(), 1, "{entries:?}");
    assert_eq!(recorded[0].text, "Also include STEERAPPLE.");
    let steered = row();
    assert_eq!(steered.status, crate::agents::AgentStatus::Running);
    assert_eq!(
        steered.turn_started_at, opened.turn_started_at,
        "a steer joins the running turn"
    );
}

/// Live run 1, case 3: agy took two steers in during one invocation, and the person typed a
/// third prompt among them. Each RimZ record is confirmed and recorded once, in the order agy
/// took them in, and the person's text is recorded as direct input.
#[test]
fn prompts_taken_in_by_one_invocation_each_confirm_their_steer() {
    use crate::store::message::{DeliveryGate, MessageRecord};
    let (_dir, store) = hooks_test_store();
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let mut opener = antigravity_payload("steered");
    opener["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, adapter, "PreInvocation", opener.clone());
    let opened = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "steered")
        .cloned()
        .unwrap();
    let steers = [
        "Also include RZLIVE3TA.",
        "Also include RZLIVE3TB.",
        "Also include RZLIVE3TC.",
    ]
    .map(|text| {
        let steer = MessageRecord::new(
            store.paths().workspace_id.clone(),
            &opened,
            text.to_owned(),
            DeliveryGate::Done,
        );
        store.queue_message(&steer, "hooks-test").unwrap();
        store
            .record_sent_batch(std::slice::from_ref(&steer), "hooks-test")
            .unwrap();
        steer
    });
    let mut decoded = decode_hook(adapter, "PreInvocation", &opener);
    decoded.update_lifecycle(|observation| {
        observation.state_snapshot = Some(true);
        observation.prompt = crate::agents::SanitizedPrompt::new(Some(
            "Also include RZLIVE3TA.\n\nAnd keep it short.\n\nAlso include RZLIVE3TB.\n\nAlso include RZLIVE3TC.",
        ));
    });
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        &store,
        adapter,
        &mut decoded,
        &opener,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();

    assert!(
        store.list_messages().unwrap().is_empty(),
        "every steer is confirmed delivered: {:?}",
        store.list_messages().unwrap()
    );
    let entries = crate::transcript::read_all(store.paths()).unwrap();
    let inputs = entries
        .iter()
        .filter(|entry| entry.agent_id == "steered" && entry.text != "steered")
        .map(|entry| (entry.text.as_str(), entry.message_id.as_ref()))
        .collect::<Vec<_>>();
    assert_eq!(
        inputs,
        [
            ("Also include RZLIVE3TA.", Some(&steers[0].message_id)),
            ("And keep it short.", None),
            ("Also include RZLIVE3TB.", Some(&steers[1].message_id)),
            ("Also include RZLIVE3TC.", Some(&steers[2].message_id)),
        ],
        "{entries:?}"
    );
}

fn feed_antigravity_in(
    store: &crate::Store,
    adapter: &crate::agents::AgentDefinition,
    event_name: &str,
    payload: serde_json::Value,
    env: &std::collections::BTreeMap<String, String>,
    ts: jiff::Timestamp,
) {
    use crate::hook_drain::{FrameAttempt, with_frame_env};

    let workspace = hooks_test_workspace(Some("main"));
    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts,
        source: adapter.spec().kind_id(),
        event: Some(event_name.to_owned()),
        payload: serde_json::to_string(&payload).unwrap(),
        cwd: workspace.project_root.clone(),
        hook_pid: std::process::id(),
        env: env.clone(),
    };
    with_frame_env(&frame, FrameAttempt::First, || {
        let mut decoded = adapter.decode_hook(event_name, &payload, env).unwrap();
        handle_lifecycle_hook(
            &workspace,
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            adapter,
            &mut decoded,
            &payload,
            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
    });
}

fn write_antigravity_transcript_rows(
    home: &std::path::Path,
    agent_id: &str,
    rows: &[serde_json::Value],
) -> std::path::PathBuf {
    let path = home
        .join("brain")
        .join(agent_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let content = rows
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, format!("{content}\n")).unwrap();
    path
}

fn delivered_message_ids(store: &crate::Store) -> Vec<crate::ids::MessageId> {
    store
        .read_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.method == "message.delivered")
        .filter_map(|event| match event.kind() {
            crate::store::event::EventKind::Message { payload, .. } => Some(payload.message_id),
            _ => None,
        })
        .collect()
}

struct AntigravityPostCompactFixture {
    _dir: tempfile::TempDir,
    agy_home: tempfile::TempDir,
    store: crate::Store,
    adapter: &'static crate::agents::AgentDefinition,
    agent_id: &'static str,
    run_id: crate::ids::RunId,
    env: std::collections::BTreeMap<String, String>,
    transcript: std::path::PathBuf,
    t0: jiff::Timestamp,
    checkpoint_rows: Vec<serde_json::Value>,
    follow_ups: Vec<crate::store::message::MessageRecord>,
}

impl AntigravityPostCompactFixture {
    fn new(agent_id: &'static str, follow_up_texts: &[&str]) -> Self {
        use crate::store::message::{DeliveryGate, MessageRecord, MessageSender};
        use crate::store::run::RunStatus;

        let (dir, store) = hooks_test_store();
        let agy_home = tempfile::tempdir().unwrap();
        let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
        let t0 = jiff::Timestamp::now();
        let run = create_antigravity_child_run(&store, agent_id);
        let env = std::collections::BTreeMap::from([
            ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
            (
                "RIMZ_ANTIGRAVITY_HOME".to_owned(),
                agy_home.path().to_string_lossy().into_owned(),
            ),
        ]);

        let first_turn_row = serde_json::json!({
            "step_index": 619,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-30T11:45:19Z",
            "content": "first turn answer"
        });
        let transcript = write_antigravity_transcript_rows(
            agy_home.path(),
            agent_id,
            std::slice::from_ref(&first_turn_row),
        );
        let mut fixture = Self {
            _dir: dir,
            agy_home,
            store,
            adapter,
            agent_id,
            run_id: run.run_id,
            env,
            transcript,
            t0,
            checkpoint_rows: Vec::new(),
            follow_ups: Vec::new(),
        };

        // Turn 1 runs and completes, with its first report already sent.
        fixture.feed(
            "PreInvocation",
            serde_json::json!({ "invocationNum": 0 }),
            0,
        );
        fixture.feed(
            "Stop",
            serde_json::json!({ "terminationReason": "STOP", "fullyIdle": true }),
            1,
        );
        let mut settled = fixture.load_run();
        assert_eq!(settled.status, RunStatus::Completed);
        settled.report_message_id = Some(crate::ids::MessageId::new());
        crate::harness::run::create(fixture.store.paths(), &settled).unwrap();
        assert!(!settled.owes_report());

        // Queue and send each follow-up from @coder behind RimZ's bare /compact.
        let card = antigravity_row(&fixture.store, agent_id);
        for text in follow_up_texts {
            let message = MessageRecord::new(
                fixture.store.paths().workspace_id.clone(),
                &card,
                (*text).to_owned(),
                DeliveryGate::Any,
            )
            .with_sender(MessageSender::Agent {
                agent_id: None,
                kind: crate::ids::AgentKind::new_unchecked("codex"),
                name: None,
                profile: None,
                role: Some("coder".to_owned()),
                channel: None,
            });
            fixture.store.queue_message(&message, "hooks-test").unwrap();
            fixture
                .store
                .record_sent_batch(std::slice::from_ref(&message), "hooks-test")
                .unwrap();
            fixture.follow_ups.push(message);
        }

        // Bare /compact opener and its closing Stop, leaving the checkpoint at step 621.
        let mut pre_compact_rows = vec![
            first_turn_row,
            serde_json::json!({
                "step_index": 620,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "created_at": "2026-11-30T11:47:18Z",
                "content": "<USER_REQUEST>\n/compact\n</USER_REQUEST>"
            }),
        ];
        write_antigravity_transcript_rows(fixture.agy_home.path(), agent_id, &pre_compact_rows);
        fixture.feed(
            "PreInvocation",
            serde_json::json!({
                "invocationNum": 0,
                "initialNumSteps": 621,
                "lastUserInput": "/compact"
            }),
            2,
        );
        fixture.feed(
            "Stop",
            serde_json::json!({
                "terminationReason": "TERMINAL_CUSTOM_HOOK",
                "fullyIdle": true,
                "lastUserInput": "/compact"
            }),
            3,
        );
        pre_compact_rows.push(serde_json::json!({
            "step_index": 621,
            "source": "SYSTEM",
            "type": "CHECKPOINT",
            "status": "DONE",
            "created_at": "2026-11-30T11:47:19Z",
            "content": "# Resuming from a compaction\nsummary"
        }));
        fixture.checkpoint_rows = pre_compact_rows;
        fixture
    }

    fn feed(&self, event_name: &str, extra: serde_json::Value, secs: i64) {
        let mut payload = antigravity_payload(self.agent_id);
        payload["transcriptPath"] = serde_json::json!(&self.transcript);
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                payload[k] = v.clone();
            }
        }
        feed_antigravity_in(
            &self.store,
            self.adapter,
            event_name,
            payload,
            &self.env,
            self.t0 + jiff::SignedDuration::from_secs(secs),
        );
    }

    fn write_after_checkpoint(&self, extra_rows: &[serde_json::Value]) {
        let mut rows = self.checkpoint_rows.clone();
        rows.extend(extra_rows.iter().cloned());
        write_antigravity_transcript_rows(self.agy_home.path(), self.agent_id, &rows);
    }

    fn load_run(&self) -> crate::store::run::RunRecord {
        crate::harness::run::load(self.store.paths(), &self.run_id).unwrap()
    }
}

#[test]
fn antigravity_prompt_queued_behind_bare_compact_reopens_terminal_subagent_run() {
    use crate::store::run::RunStatus;

    let follow_up_text = "Continue with the fix.";
    let fixture = AntigravityPostCompactFixture::new("agy-compact-followup", &[follow_up_text]);
    let follow_up_id = fixture.follow_ups[0].message_id.clone();

    // Incident transcript steps 619 to 623: CHECKPOINT at 621, follow-up at 622, tool call at 623.
    fixture.write_after_checkpoint(&[
        serde_json::json!({
            "step_index": 622,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-30T11:47:21Z",
            "content": format!(
                "<USER_REQUEST>\nType: AGENT_MESSAGE\nFrom: @coder\nContent:\n{follow_up_text}\n</USER_REQUEST>"
            )
        }),
        serde_json::json!({
            "step_index": 623,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-30T11:48:00Z",
            "content": "",
            "tool_calls": [{"name": "read_file", "args": {"Path": "/tmp/hooks-test/a.rs"}}]
        }),
    ]);

    // The follow-up's opener sees the CHECKPOINT at 621 and emits no lifecycle observation,
    // PostToolUse reconciles the card to Running without reopening the terminal run, and
    // PostInvocation bound at 622 must report the queued prompt as a real TurnStarted edge.
    fixture.feed(
        "PreInvocation",
        serde_json::json!({
            "invocationNum": 0,
            "initialNumSteps": 622,
            "lastUserInput": "/compact"
        }),
        4,
    );
    fixture.feed(
        "PostToolUse:observed",
        serde_json::json!({ "toolCall": { "name": "read_file" } }),
        5,
    );
    fixture.feed(
        "PostInvocation",
        serde_json::json!({
            "invocationNum": 0,
            "initialNumSteps": 622,
            "lastUserInput": "/compact"
        }),
        6,
    );

    let reopened = fixture.load_run();
    assert_eq!(
        (reopened.status, reopened.follow_ups, reopened.opened_by),
        (RunStatus::Running, 1, vec![follow_up_id.clone()]),
        "PostInvocation behind bare /compact must reopen the terminal subagent run and stamp opened_by"
    );
    assert!(
        fixture.store.list_messages().unwrap().is_empty(),
        "follow-up message leaves the live queue once confirmed delivered"
    );
    assert_eq!(
        delivered_message_ids(&fixture.store),
        vec![follow_up_id.clone()],
        "follow-up message is recorded Delivered"
    );

    // Final Stop completes the reopened turn and marks a second report owed.
    fixture.feed(
        "Stop",
        serde_json::json!({ "terminationReason": "STOP", "fullyIdle": true }),
        7,
    );
    let finished = fixture.load_run();
    assert_eq!(
        (
            finished.status,
            finished.follow_ups,
            finished.opened_by.as_slice(),
            finished.owes_report(),
        ),
        (
            RunStatus::Completed,
            1,
            std::slice::from_ref(&follow_up_id),
            true,
        ),
        "final Stop settles the reopened run with a second report owed"
    );
}

#[test]
fn antigravity_two_followups_queued_behind_bare_compact_both_deliver_on_one_edge() {
    use crate::store::run::RunStatus;

    let fixture = AntigravityPostCompactFixture::new(
        "agy-compact-two-followups",
        &[
            "First follow-up behind compact.",
            "Second follow-up behind compact.",
        ],
    );
    let first_id = fixture.follow_ups[0].message_id.clone();
    let second_id = fixture.follow_ups[1].message_id.clone();

    fixture.write_after_checkpoint(&[
        serde_json::json!({
            "step_index": 622,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-30T11:47:21Z",
            "content": "<USER_REQUEST>\nType: AGENT_MESSAGE\nFrom: @coder\nContent:\nFirst follow-up behind compact.\n</USER_REQUEST>"
        }),
        serde_json::json!({
            "step_index": 623,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-30T11:47:22Z",
            "content": "<USER_REQUEST>\nType: AGENT_MESSAGE\nFrom: @coder\nContent:\nSecond follow-up behind compact.\n</USER_REQUEST>"
        }),
        serde_json::json!({
            "step_index": 624,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-30T11:48:00Z",
            "content": "handled both"
        }),
    ]);

    fixture.feed(
        "PostInvocation",
        serde_json::json!({
            "invocationNum": 0,
            "initialNumSteps": 622,
            "lastUserInput": "/compact"
        }),
        4,
    );

    let reopened = fixture.load_run();
    let live = fixture.store.list_messages().unwrap();
    assert!(
        live.is_empty(),
        "both follow-ups queued behind one compaction must be confirmed Delivered, remaining: {live:?}"
    );
    assert_eq!(
        delivered_message_ids(&fixture.store),
        vec![first_id.clone(), second_id.clone()],
        "each follow-up logs its own message.delivered event"
    );
    assert_eq!(
        (reopened.status, reopened.follow_ups, reopened.opened_by),
        (
            RunStatus::Running,
            1,
            vec![first_id.clone(), second_id.clone()],
        ),
        "the single TurnStarted edge reopens the run and records both follow-ups in opened_by"
    );
    assert_eq!(
        reopened
            .follow_up
            .as_ref()
            .and_then(|turn| turn.prompt.as_deref()),
        Some("First follow-up behind compact.\n\nSecond follow-up behind compact."),
        "both follow-ups confirmed on one edge reach follow_up.prompt joined"
    );
    let entries = crate::transcript::read_all(fixture.store.paths()).unwrap();
    let recorded: Vec<_> = entries
        .iter()
        .filter(|entry| entry.agent_id == fixture.agent_id && entry.message_id.is_some())
        .map(|entry| (entry.text.as_str(), entry.message_id.as_ref()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("First follow-up behind compact.", Some(&first_id)),
            ("Second follow-up behind compact.", Some(&second_id)),
        ],
        "both follow-ups are recorded as separate transcript entries: {entries:?}"
    );
}

#[test]
fn antigravity_requeued_premised_second_followup_behind_bare_compact_delivers_both() {
    use crate::store::message::{
        DeliveryGate, MessageBody, MessageRecord, MessageSender, MessageStatus, Premise,
    };
    use crate::store::run::RunStatus;

    let fixture = AntigravityPostCompactFixture::new(
        "agy-compact-requeued-premised",
        &["First follow-up behind compact."],
    );
    let first_id = fixture.follow_ups[0].message_id.clone();

    // Queue a second follow-up carrying NotPromptedSince against the pre-edge prompt timestamp,
    // send it, and reconcile it past its delivery window so it sits Queued + awaiting_late_ack
    // before the PostInvocation arrives.
    let card = antigravity_row(&fixture.store, fixture.agent_id);
    let mut second = MessageRecord::new(
        fixture.store.paths().workspace_id.clone(),
        &card,
        "Second premised follow-up behind compact.".to_owned(),
        DeliveryGate::Any,
    )
    .with_sender(MessageSender::Agent {
        agent_id: None,
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        name: None,
        profile: None,
        role: Some("coder".to_owned()),
        channel: None,
    });
    second.premises = vec![Premise::NotPromptedSince {
        last_prompt_at: card.last_prompt_at,
    }];
    let second_id = second.message_id.clone();
    fixture.store.queue_message(&second, "hooks-test").unwrap();
    let sent_second = fixture
        .store
        .record_sent_batch(std::slice::from_ref(&second), "hooks-test")
        .unwrap();
    let reconcile_at = sent_second[0].last_sent_at.unwrap() + MessageBody::Prompt.delivery_window();
    let report = fixture
        .store
        .reconcile_stale_messages("hooks-test", reconcile_at, 3)
        .unwrap();
    assert!(report.requeued >= 1, "reconcile requeues the stale send");
    let requeued_second = fixture
        .store
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|record| record.message_id == second_id)
        .expect("second follow-up stays live after reconcile");
    assert_eq!(requeued_second.status, MessageStatus::Queued);
    assert!(
        requeued_second.awaiting_late_ack(),
        "requeued second follow-up awaits late ack"
    );

    // Also queue an unrelated premised record that the prompt does NOT carry: it must still be
    // withdrawn once the edge lands.
    let mut unrelated = MessageRecord::new(
        fixture.store.paths().workspace_id.clone(),
        &card,
        "Unrelated stale nudge.".to_owned(),
        DeliveryGate::Done,
    );
    unrelated.premises = vec![Premise::NotPromptedSince {
        last_prompt_at: card.last_prompt_at,
    }];
    let unrelated_id = unrelated.message_id.clone();
    fixture
        .store
        .queue_message(&unrelated, "hooks-test")
        .unwrap();

    fixture.write_after_checkpoint(&[
        serde_json::json!({
            "step_index": 622,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-30T11:47:21Z",
            "content": "<USER_REQUEST>\nType: AGENT_MESSAGE\nFrom: @coder\nContent:\nFirst follow-up behind compact.\n</USER_REQUEST>"
        }),
        serde_json::json!({
            "step_index": 623,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-30T11:47:22Z",
            "content": "<USER_REQUEST>\nType: AGENT_MESSAGE\nFrom: @coder\nContent:\nSecond premised follow-up behind compact.\n</USER_REQUEST>"
        }),
        serde_json::json!({
            "step_index": 624,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-11-30T11:48:00Z",
            "content": "handled both"
        }),
    ]);

    fixture.feed(
        "PostInvocation",
        serde_json::json!({
            "invocationNum": 0,
            "initialNumSteps": 622,
            "lastUserInput": "/compact"
        }),
        4,
    );

    assert!(
        fixture.store.list_messages().unwrap().is_empty(),
        "both delivered follow-ups and the withdrawn unrelated nudge leave the live queue"
    );
    assert_eq!(
        delivered_message_ids(&fixture.store),
        vec![first_id.clone(), second_id.clone()],
        "both follow-ups behind bare /compact must end Delivered even when the second is Queued with NotPromptedSince"
    );
    let reopened = fixture.load_run();
    assert_eq!(
        (reopened.status, reopened.follow_ups, reopened.opened_by),
        (
            RunStatus::Running,
            1,
            vec![first_id.clone(), second_id.clone()],
        ),
        "requeued premised second follow-up must stay in opened_by"
    );
    assert_eq!(
        reopened
            .follow_up
            .as_ref()
            .and_then(|turn| turn.prompt.as_deref()),
        Some("First follow-up behind compact.\n\nSecond premised follow-up behind compact."),
        "both delivered follow-ups join into follow_up.prompt"
    );
    let canceled_ids: Vec<_> = fixture
        .store
        .read_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.method == "message.canceled")
        .filter_map(|event| match event.kind() {
            crate::store::event::EventKind::Message { payload, .. } => Some(payload.message_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        canceled_ids,
        vec![unrelated_id],
        "only the unrelated queued record is withdrawn, never the prompt's second follow-up"
    );
}

#[test]
fn copilot_child_metadata_reconciles_at_the_parent_checkpoint() {
    let (_store_dir, store) = hooks_test_store();
    let transcript_dir = tempfile::tempdir().unwrap();
    let parent_dir = transcript_dir.path().join("parent-session");
    std::fs::create_dir(&parent_dir).unwrap();
    let transcript = parent_dir.join("events.jsonl");
    let records = include_str!("../../agents/adapters/copilot/tests/fixtures/subagents.jsonl")
        .lines()
        .collect::<Vec<_>>();
    std::fs::write(&transcript, format!("{}\n{}\n", records[0], records[1])).unwrap();
    feed_copilot(
        &store,
        "sessionStart",
        serde_json::json!({
            "sessionId":"parent-session",
            "source":"startup",
            "cwd":"/tmp/hooks-test",
            "transcriptPath":transcript,
        }),
    );
    feed_copilot(
        &store,
        "userPromptSubmitted",
        serde_json::json!({
            "sessionId":"parent-session",
            "cwd":"/tmp/hooks-test",
            "prompt":"delegate this",
            "transcriptPath":transcript,
        }),
    );
    feed_copilot(
        &store,
        "userPromptSubmitted",
        serde_json::json!({
            "sessionId":"toolu_alpha",
            "cwd":"/tmp/hooks-test",
            "prompt":"Trace the retry flow",
            "transcriptPath":"",
        }),
    );
    feed_copilot(
        &store,
        "agentStop",
        serde_json::json!({
            "sessionId":"toolu_alpha",
            "cwd":"/tmp/hooks-test",
            "transcriptPath":"",
        }),
    );

    let child_before_completion = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "toolu_alpha")
        .cloned()
        .unwrap();
    assert_eq!(
        child_before_completion.parent_agent_id.as_deref(),
        Some("parent-session")
    );
    assert_eq!(child_before_completion.name.as_deref(), Some("researcher"));
    assert_eq!(
        child_before_completion.task.as_deref(),
        Some("Inspect auth retry")
    );
    assert_eq!(
        child_before_completion.model.as_deref(),
        Some("claude-haiku-4.5")
    );
    assert_eq!(child_before_completion.usage.total_tokens, None);
    assert_eq!(
        child_before_completion.status,
        crate::agents::AgentStatus::Success
    );

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    use std::io::Write as _;
    writeln!(file, "{}", records[2]).unwrap();
    feed_copilot(
        &store,
        "postToolUse",
        serde_json::json!({
            "sessionId":"parent-session",
            "cwd":"/tmp/hooks-test",
            "transcriptPath":transcript,
            "toolName":"task",
        }),
    );

    let child = store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == "toolu_alpha")
        .cloned()
        .unwrap();
    assert_eq!(child.parent_agent_id.as_deref(), Some("parent-session"));
    assert_eq!(child.name.as_deref(), Some("researcher"));
    assert_eq!(child.task.as_deref(), Some("Inspect auth retry"));
    assert_eq!(child.model.as_deref(), Some("claude-haiku-4.5"));
    assert_eq!(child.usage.run_total_tokens, Some(22_116));
    assert_eq!(child.usage.total_tokens, None);
    assert_eq!(child.status, crate::agents::AgentStatus::Success);

    let reconciliation_count = || {
        store
            .read_events()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    crate::store::event::EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref() == Some("SubagentReconciled")
                )
            })
            .count()
    };
    assert_eq!(reconciliation_count(), 1);
    feed_copilot(
        &store,
        "postToolUse",
        serde_json::json!({
            "sessionId":"parent-session",
            "cwd":"/tmp/hooks-test",
            "transcriptPath":transcript,
        }),
    );
    feed_copilot(
        &store,
        "agentStop",
        serde_json::json!({
            "sessionId":"parent-session",
            "cwd":"/tmp/hooks-test",
            "transcriptPath":transcript,
        }),
    );
    assert_eq!(
        reconciliation_count(),
        1,
        "repeated root checkpoints are idempotent"
    );

    let signals = store
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind() {
            crate::store::event::EventKind::AgentLifecycle(payload)
                if payload.observation.agent_id.as_deref() == Some("toolu_alpha") =>
            {
                Some(payload.observation.signal)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        signals,
        vec![
            LifecycleSignal::SubagentStarted,
            LifecycleSignal::SubagentStopped { errored: false },
            LifecycleSignal::SubagentStopped { errored: false },
        ]
    );
}

#[test]
fn copilot_uuid_child_hooks_join_through_the_start_record_agent_id() {
    let (_store_dir, store) = hooks_test_store();
    let transcript_dir = tempfile::tempdir().unwrap();
    let parent_dir = transcript_dir.path().join("parent-session");
    std::fs::create_dir(&parent_dir).unwrap();
    let transcript = parent_dir.join("events.jsonl");
    std::fs::write(
        &transcript,
        include_str!("../../agents/adapters/copilot/tests/fixtures/subagents-agent-id.jsonl"),
    )
    .unwrap();
    let child_id = "6f1c2e0a-1111-4a5b-9c3d-000000000001";
    let parent = |event: &str, extra: serde_json::Value| {
        let mut payload = serde_json::json!({
            "sessionId":"parent-session",
            "cwd":"/tmp/hooks-test",
            "transcriptPath":transcript,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        feed_copilot(&store, event, payload);
    };
    let child = |event: &str, extra: serde_json::Value| {
        let mut payload = serde_json::json!({
            "sessionId":child_id,
            "cwd":"/tmp/hooks-test",
            "transcriptPath":transcript,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        feed_copilot(&store, event, payload);
    };
    let state = |agent_id: &str| {
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == agent_id)
            .cloned()
    };

    parent("sessionStart", serde_json::json!({"source":"new"}));
    parent(
        "userPromptSubmitted",
        serde_json::json!({"prompt":"delegate"}),
    );
    child(
        "userPromptSubmitted",
        serde_json::json!({"prompt":"View README.md and report its first line"}),
    );
    // Copilot 1.0.83 raises the child's permission prompt on the parent
    // session, narrowing the call's arguments to `toolInput.command`.
    parent(
        "permissionRequest",
        serde_json::json!({"hookName":"permissionRequest","toolName":"bash","toolInput":{"command":"ls"},"permissionSuggestions":[]}),
    );
    assert_eq!(
        state("parent-session").unwrap().status,
        crate::agents::AgentStatus::Waiting
    );
    child(
        "postToolUse",
        serde_json::json!({"toolName":"bash","toolArgs":{"command":"pwd","mode":"sync"}}),
    );
    assert_eq!(
        state("parent-session").unwrap().status,
        crate::agents::AgentStatus::Waiting,
        "a different child call must not clear the parent's ask"
    );
    child(
        "postToolUse",
        serde_json::json!({"toolName":"bash","toolArgs":{"command":"ls","description":"List files","initial_wait":30,"mode":"sync"}}),
    );
    let answered = state("parent-session").unwrap();
    assert_eq!(answered.status, crate::agents::AgentStatus::Running);
    assert!(answered.open_ask.is_none());
    assert!(!answered.is_awaiting_input());
    child("agentStop", serde_json::json!({"stopReason":"end_turn"}));

    let joined = state(child_id).expect("the UUID child joins its parent");
    assert_eq!(joined.parent_agent_id.as_deref(), Some("parent-session"));
    assert_eq!(joined.name.as_deref(), Some("readme-first-line"));
    assert_eq!(joined.model.as_deref(), Some("gpt-5.6-luna"));
    assert_eq!(joined.status, crate::agents::AgentStatus::Success);
    assert!(
        state("call_alpha").is_none(),
        "the task call id must not surface as a phantom child"
    );

    parent("postToolUse", serde_json::json!({"toolName":"task"}));
    let reconciled = state(child_id).unwrap();
    assert_eq!(reconciled.usage.run_total_tokens, Some(11_444));
    assert_eq!(reconciled.usage.total_tokens, None);
    assert!(state("call_alpha").is_none());
    assert_eq!(
        state("parent-session").unwrap().status,
        crate::agents::AgentStatus::Running
    );
}

#[test]
fn pi_bridge_adopts_an_existing_rich_root_with_the_live_signal() {
    let (_dir, store) = hooks_test_store();
    let adapter = hook_definition(Box::leak(Box::new(PiAdoptionTestAdapter {
        pane_id: id("terminal_pi"),
    })));
    feed_pi(
        &store,
        &adapter,
        "session_start",
        pi_session_payload("parent-session"),
    );
    feed_pi(
        &store,
        &adapter,
        "session_start",
        pi_session_payload("child-session"),
    );
    feed_pi(
        &store,
        &adapter,
        "subagent_started",
        pi_bridge_payload("parent-session", "child-session"),
    );

    assert_eq!(
        adoption_signals(&store),
        vec![LifecycleSignal::SubagentStarted]
    );
    let snapshot = store.snapshot_cached().unwrap();
    let child = snapshot
        .agents
        .iter()
        .find(|state| state.agent_id == "child-session")
        .unwrap();
    assert_eq!(child.parent_agent_id.as_deref(), Some("parent-session"));
    assert_eq!(child.status, crate::agents::AgentStatus::Running);
    assert_eq!(child.model.as_deref(), Some("gpt-5.6-sol"));
    assert_eq!(child.effort.as_deref(), Some("xhigh"));
    assert_eq!(
        child
            .context_fill()
            .and_then(crate::agents::context::reading::ContextFill::display_percent),
        Some(12)
    );
    assert_eq!(
        child
            .usage
            .reading()
            .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens),
        Some(24_000)
    );
}

#[test]
fn pi_compaction_failure_without_open_bracket_preserves_the_turn() {
    let (_dir, store) = hooks_test_store();
    let adapter = crate::agents::definition_by_kind("pi").unwrap();
    feed_pi(
        &store,
        adapter,
        "session_start",
        pi_session_payload("compact-session"),
    );
    feed_pi(
        &store,
        adapter,
        "before_agent_start",
        serde_json::json!({
            "session_id": "compact-session", "prompt": "continue"
        }),
    );
    let running = store.snapshot_cached().unwrap();
    let before = running
        .agents
        .iter()
        .find(|state| state.agent_id == "compact-session")
        .unwrap();
    assert_eq!(before.status, crate::agents::AgentStatus::Running);
    assert!(before.turn_started_at.is_some());

    feed_pi(
        &store,
        adapter,
        "session_compact_failed",
        serde_json::json!({
            "session_id": "compact-session", "compaction_reason": "overflow"
        }),
    );
    let failed = store.snapshot_cached().unwrap();
    let after = failed
        .agents
        .iter()
        .find(|state| state.agent_id == "compact-session")
        .unwrap();
    assert_eq!(after.status, crate::agents::AgentStatus::Running);
    assert!(after.compacting_since.is_none());
    assert_eq!(after.compaction_count, 0);
    assert_eq!(after.turn_started_at, before.turn_started_at);
    assert_eq!(after.turn_ended_at, before.turn_ended_at);
}

#[test]
fn pi_compaction_failure_closes_the_active_bracket() {
    let (_dir, store) = hooks_test_store();
    let adapter = crate::agents::definition_by_kind("pi").unwrap();
    feed_pi(
        &store,
        adapter,
        "session_start",
        pi_session_payload("compact-session"),
    );
    feed_pi(
        &store,
        adapter,
        "before_agent_start",
        serde_json::json!({ "session_id": "compact-session", "prompt": "continue" }),
    );
    feed_pi(
        &store,
        adapter,
        "session_before_compact",
        serde_json::json!({ "session_id": "compact-session", "compaction_reason": "manual" }),
    );

    let compacting = store.snapshot_cached().unwrap();
    let agent = compacting
        .agents
        .iter()
        .find(|state| state.agent_id == "compact-session")
        .unwrap();
    assert_eq!(agent.status, crate::agents::AgentStatus::Running);
    assert!(agent.compacting_since.is_some());

    feed_pi(
        &store,
        adapter,
        "session_compact_failed",
        serde_json::json!({
            "session_id": "compact-session",
            "compaction_reason": "manual",
        }),
    );

    let failed = store.snapshot_cached().unwrap();
    let agent = failed
        .agents
        .iter()
        .find(|state| state.agent_id == "compact-session")
        .unwrap();
    assert_eq!(agent.status, crate::agents::AgentStatus::Running);
    assert!(agent.compacting_since.is_none());
    assert_eq!(agent.compaction_count, 0);
}

#[test]
fn pi_bare_session_compact_clears_sidecar_and_durable_readings() {
    let (_dir, store) = hooks_test_store();
    let adapter = crate::agents::definition_by_kind("pi").unwrap();
    feed_pi(
        &store,
        adapter,
        "session_start",
        pi_session_payload("compact-session"),
    );

    let before_sidecar =
        crate::store::agent_context::read_one(store.runtime_paths(), "pi", "compact-session")
            .expect("seeded sidecar");
    assert_eq!(
        before_sidecar
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.occupancy_tokens()),
        Some(24_000)
    );

    feed_pi(
        &store,
        adapter,
        "tool_execution_end",
        serde_json::json!({
            "session_id": "compact-session",
            "tool_name": "bash",
        }),
    );
    let after_tool =
        crate::store::agent_context::read_one(store.runtime_paths(), "pi", "compact-session")
            .expect("sidecar after non-context tool hook");
    assert_eq!(
        after_tool
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading())
            .and_then(|reading| reading.occupancy_tokens()),
        Some(24_000)
    );

    feed_pi(
        &store,
        adapter,
        "session_compact",
        serde_json::json!({ "session_id": "compact-session" }),
    );

    let after_compact =
        crate::store::agent_context::read_one(store.runtime_paths(), "pi", "compact-session")
            .expect("sidecar after bare session_compact");
    let tokens = after_compact
        .context
        .tokens
        .as_ref()
        .expect("sidecar tokens after clear");
    assert_eq!(tokens.reading(), None);
    assert_eq!(tokens.reading_shape(), None);
    assert!(tokens.reading_observed_at().is_some());
    assert_eq!(tokens.context_window_size, Some(200_000));

    let snapshot = store.snapshot_cached().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|state| state.agent_id == "compact-session")
        .unwrap();
    assert_eq!(agent.usage.reading(), None);
    assert_eq!(agent.usage.context_window, Some(200_000));
}

#[test]
fn pi_bridge_adoption_preserves_parented_and_foreign_pane_roots() {
    let parent_adapter = hook_definition(Box::leak(Box::new(PiAdoptionTestAdapter {
        pane_id: id("terminal_parent"),
    })));

    let (_dir, parented_store) = hooks_test_store();
    let mut parented = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parented-child")),
        LifecycleSignal::SubagentStarted,
    );
    parented.parent_agent_id = Some(AgentSessionId::from("original-parent"));
    parented.task = Some("existing child".to_owned());
    parented.pane_id = Some(id("terminal_parent"));
    parented_store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "hooks-test",
            agent_kind: crate::ids::AgentKind::new_unchecked("pi"),
            event_name: "seed-parented",
            observation: &parented,
            spawned_subagents: &[],
        })
        .unwrap();
    feed_pi(
        &parented_store,
        &parent_adapter,
        "subagent_started",
        pi_bridge_payload("new-parent", "parented-child"),
    );
    let snapshot = parented_store.snapshot_cached().unwrap();
    let child = snapshot
        .agents
        .iter()
        .find(|state| state.agent_id == "parented-child")
        .unwrap();
    assert_eq!(child.parent_agent_id.as_deref(), Some("original-parent"));
    assert!(adoption_signals(&parented_store).is_empty());

    let (_dir, foreign_store) = hooks_test_store();
    let foreign_adapter = hook_definition(Box::leak(Box::new(PiAdoptionTestAdapter {
        pane_id: id("terminal_foreign"),
    })));
    feed_pi(
        &foreign_store,
        &parent_adapter,
        "session_start",
        pi_session_payload("parent-session"),
    );
    feed_pi(
        &foreign_store,
        &foreign_adapter,
        "session_start",
        pi_session_payload("foreign-child"),
    );
    feed_pi(
        &foreign_store,
        &parent_adapter,
        "subagent_started",
        pi_bridge_payload("parent-session", "foreign-child"),
    );
    let snapshot = foreign_store.snapshot_cached().unwrap();
    let child = snapshot
        .agents
        .iter()
        .find(|state| state.agent_id == "foreign-child")
        .unwrap();
    assert_eq!(child.parent_agent_id, None);
    assert_eq!(child.model.as_deref(), Some("gpt-5.6-sol"));
    assert!(adoption_signals(&foreign_store).is_empty());
}

#[test]
fn antigravity_parent_stop_adopts_children_after_late_transcript_flush() {
    let (_dir, store) = hooks_test_store();
    let adapter = hook_definition(Box::leak(Box::new(CorrelationTestAdapter::default())));
    let mut root = antigravity_payload("late-root");
    root["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", root.clone());

    let mut clean = antigravity_payload("late-child-clean");
    clean["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", clean.clone());
    clean["fullyIdle"] = serde_json::json!(true);
    clean["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", clean);

    let mut failed = antigravity_payload("late-child-failed");
    failed["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", failed.clone());
    failed["fullyIdle"] = serde_json::json!(true);
    failed["terminationReason"] = serde_json::json!("max_steps_exceeded");
    feed_antigravity(&store, &adapter, "Stop", failed);

    let before = store.snapshot_cached().unwrap().agents;
    let failed = before
        .iter()
        .find(|state| state.agent_id == "late-child-failed")
        .unwrap();
    assert_eq!(failed.parent_agent_id, None);
    assert_ne!(failed.name.as_deref(), Some("failed-name"));

    root["fullyIdle"] = serde_json::json!(true);
    root["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", root.clone());

    let agents = store.snapshot_cached().unwrap().agents;
    let clean = agents
        .iter()
        .find(|state| state.agent_id == "late-child-clean")
        .unwrap();
    assert_eq!(clean.parent_agent_id.as_deref(), Some("late-root"));
    assert_eq!(clean.status, crate::agents::AgentStatus::Success);
    assert_eq!(clean.name.as_deref(), Some("clean-name"));
    assert_eq!(clean.role.as_deref(), Some("clean-role"));
    assert_eq!(clean.task.as_deref(), Some("clean-role"));
    assert_eq!(clean.prompt.as_deref(), Some("clean prompt"));
    let failed = agents
        .iter()
        .find(|state| state.agent_id == "late-child-failed")
        .unwrap();
    assert_eq!(failed.parent_agent_id.as_deref(), Some("late-root"));
    assert_eq!(failed.status, crate::agents::AgentStatus::Failed);
    assert_eq!(failed.name.as_deref(), Some("failed-name"));
    assert_eq!(failed.role.as_deref(), Some("failed-role"));

    let adoption_count = || {
        store
            .read_events()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    crate::store::event::EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref() == Some("SubagentAdopted")
                )
            })
            .count()
    };
    assert_eq!(adoption_count(), 2);
    feed_antigravity(&store, &adapter, "Stop", root);
    assert_eq!(adoption_count(), 2, "a repeated parent Stop is idempotent");
}

#[test]
fn antigravity_parent_stop_rematerializes_a_reaped_child() {
    let (_dir, store) = hooks_test_store();
    let adapter = hook_definition(Box::leak(Box::new(CorrelationTestAdapter::default())));
    let mut root = antigravity_payload("reaped-root");
    root["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", root.clone());

    let mut child = antigravity_payload("late-child-reaped");
    child["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", child.clone());
    child["fullyIdle"] = serde_json::json!(true);
    child["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", child);
    let ended = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("late-child-reaped")),
        LifecycleSignal::Ended,
    );
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "hooks-test",
            agent_kind: crate::ids::AgentKind::new_unchecked("antigravity"),
            event_name: "ReapedSuperseded",
            observation: &ended,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .all(|state| state.agent_id != "late-child-reaped")
    );

    root["fullyIdle"] = serde_json::json!(true);
    root["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(&store, &adapter, "Stop", root);

    let snapshot = store.snapshot_cached().unwrap();
    let child = snapshot
        .agents
        .iter()
        .find(|state| state.agent_id == "late-child-reaped")
        .unwrap();
    assert_eq!(child.parent_agent_id.as_deref(), Some("reaped-root"));
    assert_eq!(child.status, crate::agents::AgentStatus::Success);
    assert_eq!(child.name.as_deref(), Some("reaped-name"));
    assert_eq!(child.role.as_deref(), Some("reaped-role"));
    assert_eq!(child.task.as_deref(), Some("reaped-role"));
}

#[test]
fn antigravity_1_5_unparked_parent_tool_use_adopts_running_child() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};

    const PARENT_ID: &str = "73a69aaa-de21-4e7c-a8e9-001a0bd06bb3";
    const CHILD_ID: &str = "e191dc2b-a952-4c18-84b8-6a7018a60b5b";
    const FIXTURE: &str = include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/subagent_flat_with_background_tool.jsonl"
    );

    let (dir, store) = hooks_test_store();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let agy_home = home.join(".gemini/antigravity-cli");
    let parent_transcript = agy_home
        .join("brain")
        .join(PARENT_ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(parent_transcript.parent().unwrap()).unwrap();
    let home_uri = url::Url::from_directory_path(&agy_home)
        .unwrap()
        .to_string();
    let workspace_uri = url::Url::from_directory_path(&workspace)
        .unwrap()
        .to_string();
    std::fs::write(
        &parent_transcript,
        FIXTURE
            .replace("__HOME_URI__", home_uri.trim_end_matches('/'))
            .replace("__WORKSPACE__", &workspace.display().to_string())
            .replace("__WORKSPACE_URI__", workspace_uri.trim_end_matches('/')),
    )
    .unwrap();
    write_antigravity_transcript(&home, CHILD_ID, "kid-done");

    let pane = PaneId::parse("tmux:%13").unwrap();
    let env = std::collections::BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let feed = |event_name: &str, payload: serde_json::Value| {
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: adapter.spec().kind_id(),
            event: Some(event_name.to_owned()),
            payload: payload.to_string(),
            cwd: workspace.clone(),
            hook_pid: std::process::id(),
            env: env.clone(),
        };
        with_frame_env(&frame, FrameAttempt::First, || {
            let mut decoded = adapter.decode_hook(event_name, &payload, &env).unwrap();
            decoded.update_lifecycle(|obs| {
                obs.pane_id = Some(pane.clone());
            });
            handle_lifecycle_hook(
                &hooks_test_workspace(Some("main")),
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                adapter,
                &mut decoded,
                &payload,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
            )
            .unwrap();
        });
    };

    feed(
        "PreInvocation",
        serde_json::json!({
            "conversationId": PARENT_ID,
            "invocationNum": 0,
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": parent_transcript.display().to_string(),
        }),
    );
    feed(
        "PostToolUse:mutating",
        serde_json::json!({
            "conversationId": PARENT_ID,
            "toolName": "run_command",
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": parent_transcript.display().to_string(),
        }),
    );

    let child = antigravity_row(&store, CHILD_ID);
    assert_eq!(child.parent_agent_id.as_deref(), Some(PARENT_ID));
    assert_eq!(child.status, crate::agents::AgentStatus::Running);
    assert_eq!(child.role.as_deref(), Some("Shell Command Runner"));
    assert_eq!(
        antigravity_row(&store, PARENT_ID).status,
        crate::agents::AgentStatus::Running
    );
}

#[test]
fn antigravity_1_5_retry_after_failed_invoke_subagent_adopts_child_and_keeps_parent_live() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};

    const PARENT_ID: &str = "f723af7d-3444-4539-80da-fc1659ba1328";
    const CHILD_ID: &str = "15de371b-2484-4ab5-ac31-d9f1d4448544";
    const FIXTURE: &str = include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/subagent_flat_retry_after_error.jsonl"
    );

    let (dir, store) = hooks_test_store();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let agy_home = home.join(".gemini/antigravity-cli");
    let parent_transcript = agy_home
        .join("brain")
        .join(PARENT_ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(parent_transcript.parent().unwrap()).unwrap();
    let home_uri = url::Url::from_directory_path(&agy_home)
        .unwrap()
        .to_string();
    let workspace_uri = url::Url::from_directory_path(&workspace)
        .unwrap()
        .to_string();
    std::fs::write(
        &parent_transcript,
        FIXTURE
            .replace("__HOME_URI__", home_uri.trim_end_matches('/'))
            .replace("__WORKSPACE__", &workspace.display().to_string())
            .replace("__WORKSPACE_URI__", workspace_uri.trim_end_matches('/')),
    )
    .unwrap();
    let child_transcript = write_antigravity_transcript(&home, CHILD_ID, "CHILD DONE");

    let pane = PaneId::parse("tmux:%9").unwrap();
    let launch = store
        .begin_agent_launch_batch(
            &[crate::store::writer::AgentLaunchRequest {
                login: crate::store::writer::LaunchLogin::RoomDefault,
                kind: crate::ids::AgentKind::new_unchecked("antigravity"),
                agent_id: AgentSessionId::from("launch_retry_parent"),
                name: crate::store::writer::AgentLaunchName::Explicit("control".into()),
                launch: crate::agents::LaunchParams {
                    profile: Some("control".into()),
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            }],
            crate::store::writer::AgentLaunchScope {
                session_name: "main".into(),
                cwd: workspace.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    store
        .bind_agent_launch(
            launch.single_identity().unwrap(),
            "main",
            &workspace,
            &pane,
            None,
        )
        .unwrap();

    let env = std::collections::BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("RIMZ_AGENT_ID".into(), "launch_retry_parent".into()),
        ("RIMZ_AGENT_NAME".into(), "control".into()),
        ("RIMZ_AGENT_PROFILE".into(), "control".into()),
        ("TMUX_PANE".into(), "%9".into()),
        ("TMUX".into(), "/tmp/tmux-test,1,0".into()),
    ]);
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let feed = |event_name: &str, payload: serde_json::Value| {
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: adapter.spec().kind_id(),
            event: Some(event_name.to_owned()),
            payload: payload.to_string(),
            cwd: workspace.clone(),
            hook_pid: std::process::id(),
            env: env.clone(),
        };
        with_frame_env(&frame, FrameAttempt::First, || {
            let mut decoded = adapter.decode_hook(event_name, &payload, &env).unwrap();
            decoded.update_lifecycle(|obs| {
                obs.pane_id = Some(pane.clone());
            });
            handle_lifecycle_hook(
                &hooks_test_workspace(Some("main")),
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                adapter,
                &mut decoded,
                &payload,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
            )
            .unwrap();
        });
    };

    feed(
        "PreInvocation",
        serde_json::json!({
            "conversationId": PARENT_ID,
            "invocationNum": 0,
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": parent_transcript.display().to_string(),
        }),
    );
    // Child fires PreInvocation with parent's env before parent parks.
    feed(
        "PreInvocation",
        serde_json::json!({
            "conversationId": CHILD_ID,
            "invocationNum": 0,
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": child_transcript.display().to_string(),
        }),
    );
    // Parent parks -> reverse pass must adopt the retried child cleanly.
    feed(
        "Stop",
        serde_json::json!({
            "conversationId": PARENT_ID,
            "fullyIdle": false,
            "terminationReason": "NO_TOOL_CALL",
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": parent_transcript.display().to_string(),
        }),
    );

    let child = antigravity_row(&store, CHILD_ID);
    assert_eq!(child.parent_agent_id.as_deref(), Some(PARENT_ID));
    assert_eq!(child.status, crate::agents::AgentStatus::Running);
    assert_eq!(child.name.as_deref(), Some("rimz-control-e9002e0d677a"));
    assert_eq!(child.role.as_deref(), Some("worker"));
    assert_eq!(child.launch_id, None);
    let parent = antigravity_row(&store, PARENT_ID);
    assert_eq!(parent.name.as_deref(), Some("control"));
    assert_eq!(parent.ended_at, None);
}

#[test]
fn antigravity_1_5_native_child_joins_its_pane_parent_at_its_first_hook() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};

    // Live case-b on agy 1.5.17: an unparked parent spawns one child, and the child's first
    // PreInvocation lands before the parent's acknowledgement row or the child's own
    // transcript is on disk.
    const PARENT_ID: &str = "983360c6-1527-4014-8d1e-339f881f2b0a";
    const CHILD_ID: &str = "f7eabe82-a8b3-4467-b564-728ef297065e";
    const FIXTURE: &str = include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/subagent_flat_unparked_parent.jsonl"
    );
    const CHILD_FIXTURE: &str = include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/subagent_flat_unparked_child.jsonl"
    );
    const PROMPT: &str = "1. Call invoke_subagent once, then run sleep 15 && echo P1.";

    let (dir, store) = hooks_test_store();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let agy_home = home.join(".gemini/antigravity-cli");
    let logs = |id: &str| {
        agy_home
            .join("brain")
            .join(id)
            .join(".system_generated/logs")
    };
    let parent_transcript = logs(PARENT_ID).join("transcript_full.jsonl");
    std::fs::create_dir_all(parent_transcript.parent().unwrap()).unwrap();
    let home_uri = url::Url::from_directory_path(&agy_home)
        .unwrap()
        .to_string();
    let workspace_uri = url::Url::from_directory_path(&workspace)
        .unwrap()
        .to_string();
    let fixture = FIXTURE
        .replace("__HOME_URI__", home_uri.trim_end_matches('/'))
        .replace("__WORKSPACE_URI__", workspace_uri.trim_end_matches('/'));
    let write_parent_steps = |steps: usize| {
        let lines = fixture.lines().take(steps).collect::<Vec<_>>();
        std::fs::write(&parent_transcript, lines.join("\n")).unwrap();
    };
    // At the parent's invoke_subagent PostToolUse only the request is on disk.
    write_parent_steps(2);
    let child_transcript = logs(CHILD_ID).join("transcript_full.jsonl");

    let pane = PaneId::parse("tmux:%11").unwrap();
    let launch = store
        .begin_agent_launch_batch(
            &[crate::store::writer::AgentLaunchRequest {
                login: crate::store::writer::LaunchLogin::RoomDefault,
                kind: crate::ids::AgentKind::new_unchecked("antigravity"),
                agent_id: AgentSessionId::from("launch_case_b_parent"),
                name: crate::store::writer::AgentLaunchName::Explicit("control".into()),
                launch: crate::agents::LaunchParams {
                    profile: Some("control".into()),
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            }],
            crate::store::writer::AgentLaunchScope {
                session_name: "main".into(),
                cwd: workspace.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    store
        .bind_agent_launch(
            launch.single_identity().unwrap(),
            "main",
            &workspace,
            &pane,
            None,
        )
        .unwrap();
    // The child runs in the parent's agy process, so its hooks carry the parent's launch env.
    let env = std::collections::BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("RIMZ_AGENT_ID".into(), "launch_case_b_parent".into()),
        ("RIMZ_AGENT_NAME".into(), "control".into()),
        ("RIMZ_AGENT_PROFILE".into(), "control".into()),
        ("TMUX_PANE".into(), "%11".into()),
        ("TMUX".into(), "/tmp/tmux-test,1,0".into()),
    ]);
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let feed_as = |event_name: &str,
                   id: &str,
                   fields: serde_json::Value,
                   recast: fn(&mut AgentLifecycleObservation)| {
        let (transcript, input) = if id == PARENT_ID {
            (&parent_transcript, PROMPT)
        } else {
            (&child_transcript, "")
        };
        let mut payload = serde_json::json!({
            "conversationId": id,
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": transcript.display().to_string(),
            "lastUserInput": input,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: adapter.spec().kind_id(),
            event: Some(event_name.to_owned()),
            payload: payload.to_string(),
            cwd: workspace.clone(),
            hook_pid: std::process::id(),
            env: env.clone(),
        };
        with_frame_env(&frame, FrameAttempt::First, || {
            let mut decoded = adapter.decode_hook(event_name, &payload, &env).unwrap();
            decoded.update_lifecycle(|obs| {
                obs.pane_id = Some(pane.clone());
                recast(obs);
            });
            handle_lifecycle_hook(
                &hooks_test_workspace(Some("main")),
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                adapter,
                &mut decoded,
                &payload,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
            )
            .unwrap();
        });
    };
    let feed = |event_name: &str, id: &str, fields: serde_json::Value| {
        feed_as(event_name, id, fields, |_| {});
    };
    let reader = crate::address::AddressContext {
        channel: None,
        origin: crate::address::ChannelOrigin::Stamped,
    };
    let assert_parent_live = |step: &str| {
        let rollup = store.snapshot_cached().unwrap();
        let mut pane_ref = crate::pane::PaneRef::from_id(pane.clone());
        pane_ref.command = Some("agy".to_owned());
        pane_ref.cwd = Some(workspace.display().to_string());
        let view = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            store.paths().workspace_id.clone(),
            rollup.agents.as_ref().clone(),
            jiff::Timestamp::now(),
        )
        .with_live_panes(vec![pane_ref], None);
        let addressable = crate::address::addressable_agents(&view)
            .iter()
            .map(|agent| agent.agent_id.to_string())
            .collect::<Vec<_>>();
        let resolved = ["@control", &format!("@{PARENT_ID}")].map(|address| {
            crate::address::resolve_one(&view, address, None, &reader)
                .map(|agent| agent.agent_id.to_string())
                .map_err(|err| format!("{err:?}"))
        });
        let sub_agents = view.rows().find(|row| row.id == PARENT_ID).map(|row| {
            row.sub_agents()
                .iter()
                .map(|child| child.id.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            (addressable, resolved, sub_agents),
            (
                vec![PARENT_ID.to_owned()],
                [Ok(PARENT_ID.to_owned()), Ok(PARENT_ID.to_owned())],
                Some(vec![CHILD_ID.to_owned()]),
            ),
            "{step}"
        );
        let child = antigravity_row(&store, CHILD_ID);
        assert_eq!(
            (
                child.parent_agent_id.as_deref(),
                child.launch_id.as_ref(),
                child.profile.as_deref(),
            ),
            (Some(PARENT_ID), None, None),
            "{step}: the child carries none of the parent's launch identity"
        );
    };
    let adoptions = || {
        store
            .read_events()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    crate::store::event::EventKind::AgentLifecycle(payload)
                        if payload.event_name.as_deref() == Some("SubagentAdopted")
                )
            })
            .count()
    };

    let opener = |steps: u64| serde_json::json!({"invocationNum": 0, "initialNumSteps": steps});
    feed("PreInvocation", PARENT_ID, opener(1));
    let invoke = serde_json::json!({"stepIdx": 1, "toolCall": {"name": "invoke_subagent"}});
    feed("PostToolUse:observed", PARENT_ID, invoke);
    assert_eq!(antigravity_row(&store, PARENT_ID).parent_agent_id, None);

    feed("PreInvocation", CHILD_ID, opener(0));
    assert_parent_live("after the child's first hook");
    let child = antigravity_row(&store, CHILD_ID);
    assert_eq!(child.status, crate::agents::AgentStatus::Running);
    assert_eq!(child.role, None);

    // The acknowledgement lands, and both conversations run on.
    write_parent_steps(6);
    std::fs::create_dir_all(child_transcript.parent().unwrap()).unwrap();
    for name in ["transcript.jsonl", "transcript_full.jsonl"] {
        let child = CHILD_FIXTURE.replace("__HOME_URI__", home_uri.trim_end_matches('/'));
        std::fs::write(logs(CHILD_ID).join(name), child).unwrap();
    }
    let invocation =
        |num: u64, steps: u64| serde_json::json!({"invocationNum": num, "initialNumSteps": steps});
    feed("PostInvocation", PARENT_ID, invocation(0, 1));
    feed("PostInvocation", CHILD_ID, invocation(0, 0));
    let parked = serde_json::json!({"fullyIdle": false, "terminationReason": "NO_TOOL_CALL"});
    feed("Stop", CHILD_ID, parked.clone());
    assert_parent_live("after the child's parked Stop");
    let parked_child = antigravity_row(&store, CHILD_ID);
    assert_eq!(adoptions(), 0);

    // The parent's parked Stop names the child: the reverse pass fills its spawn metadata
    // once and leaves its status and phase alone.
    feed("Stop", PARENT_ID, parked);
    assert_parent_live("after the parent's parked Stop");
    let child = antigravity_row(&store, CHILD_ID);
    assert_eq!(
        (
            child.name.as_deref(),
            child.role.as_deref(),
            child.prompt.is_some(),
            child.status,
            child.phase,
        ),
        (
            Some("rimz-control-e9002e0d677a"),
            Some("worker"),
            true,
            parked_child.status,
            parked_child.phase,
        )
    );
    assert_eq!(adoptions(), 1);

    // The child's later compaction edges and a state snapshot of it stay under its parent:
    // none takes the parent's name or launch identity from the shared process environment.
    let identity = |row: crate::agents::AgentState| {
        (
            row.name,
            row.role,
            row.profile,
            row.launch_id,
            row.parent_agent_id,
        )
    };
    let joined = identity(antigravity_row(&store, CHILD_ID));
    type Recast = fn(&mut AgentLifecycleObservation);
    let recasts: [(&str, Recast); 3] = [
        ("Compacting", |obs| obs.signal = LifecycleSignal::Compacting),
        ("CompactionEnded", |obs| {
            obs.signal = LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            }
        }),
        ("state snapshot", |obs| obs.state_snapshot = Some(true)),
    ];
    for (step, recast) in recasts {
        let tool = serde_json::json!({"stepIdx": 2, "toolCall": {"name": "view_file"}});
        feed_as("PostToolUse:observed", CHILD_ID, tool, recast);
        assert_eq!(
            identity(antigravity_row(&store, CHILD_ID)),
            joined,
            "{step}"
        );
        assert_parent_live(step);
    }

    let run_command = serde_json::json!({"stepIdx": 3, "toolCall": {"name": "run_command"}});
    feed("PostToolUse:mutating", PARENT_ID, run_command);
    assert_eq!(adoptions(), 1, "a later parent hook fills nothing twice");

    // The child resumes from its background task and finishes.
    feed("PreInvocation", CHILD_ID, opener(4));
    assert_parent_live("after the child's resumed opener");
    let idle = serde_json::json!({"fullyIdle": true, "terminationReason": "NO_TOOL_CALL"});
    feed("Stop", CHILD_ID, idle.clone());
    let child = antigravity_row(&store, CHILD_ID);
    assert_eq!(child.status, crate::agents::AgentStatus::Success);
    assert_eq!(child.parent_agent_id.as_deref(), Some(PARENT_ID));
    feed("Stop", PARENT_ID, idle);
    let parent = antigravity_row(&store, PARENT_ID);
    assert_eq!(parent.status, crate::agents::AgentStatus::Success);
    assert_eq!(parent.ended_at, None);
    assert!(
        store.read_events().unwrap().iter().all(|event| !matches!(
            event.kind(),
            crate::store::event::EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("ReapedSuperseded")
        )),
        "no row on the pane is reaped as superseded"
    );
}

#[test]
fn antigravity_native_child_opener_joins_only_one_live_pane_root() {
    let (dir, store) = hooks_test_store();
    let workspace = dir.path().join("workspace");
    let other_workspace = dir.path().join("branch");
    for path in [&workspace, &other_workspace] {
        std::fs::create_dir_all(path).unwrap();
    }
    // Delegates decoding to the Antigravity adapter and joins "child-clean" to "root" by
    // transcript; every other child has no transcript evidence.
    let adapter = hook_definition(Box::leak(Box::new(CorrelationTestAdapter::default())));
    let start_in = |id: &str, steps: u64, input: &str, cwd: &std::path::Path| {
        let mut payload = antigravity_payload(id);
        payload["workspacePaths"] = serde_json::json!([cwd.display().to_string()]);
        payload["invocationNum"] = serde_json::json!(0);
        payload["initialNumSteps"] = serde_json::json!(steps);
        payload["lastUserInput"] = serde_json::json!(input);
        feed_antigravity(&store, &adapter, "PreInvocation", payload);
        let row = antigravity_row(&store, id);
        (row.parent_agent_id.map(|id| id.to_string()), row.name)
    };
    let start = |id: &str, steps: u64, input: &str| start_in(id, steps, input, &workspace);

    // No root on the pane: the child registers as a root, as a missed first hook does.
    let (parent, _) = start("orphan-child", 0, "");
    assert_eq!(parent, None);
    let ended = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("orphan-child")),
        LifecycleSignal::Ended,
    );
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "hooks-test",
            agent_kind: crate::ids::AgentKind::new_unchecked("antigravity"),
            event_name: "ReapedDead",
            observation: &ended,
            spawned_subagents: &[],
        })
        .unwrap();

    // The one live root on the pane parents the opener; a fresh launch's opener and a second
    // top-level conversation's opener on the same pane stay roots.
    let (parent, pane_root) = start("pane-root", 1, "spawn a worker");
    assert_eq!(parent, None);
    assert_eq!(start("pane-child", 0, "").0.as_deref(), Some("pane-root"));
    // An opener in another workspace (a `branch`, `share`, or worktree child) stays a root,
    // as the transcript join keeps it.
    assert_eq!(start_in("branch-child", 0, "", &other_workspace).0, None);
    let (parent, _) = start("root", 1, "/new prompt");
    assert_eq!(parent, None);
    assert_eq!(antigravity_row(&store, "pane-root").name, pane_root);

    // Two live roots on the pane: the opener joins neither, unless a parent's transcript
    // names it.
    assert_eq!(start("ambiguous-child", 0, "").0, None);
    assert_eq!(
        start("child-clean", 0, ""),
        (Some("root".to_owned()), Some("name-child-clean".to_owned()))
    );
}

#[test]
fn antigravity_native_child_opener_joins_its_pane_root_past_the_transcript_candidate_bound() {
    let (dir, store) = hooks_test_store();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let pane = PaneId::parse("tmux:%21").unwrap();
    let append = |id: &str, signal: LifecycleSignal, parent: Option<&str>| {
        let mut observation =
            AgentLifecycleObservation::new(Some(AgentSessionId::from(id)), signal);
        observation.parent_agent_id = parent.map(AgentSessionId::from);
        observation.pane_id = Some(pane.clone());
        observation.worktree_path = Some(workspace.display().to_string());
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "hooks-test",
                agent_kind: crate::ids::AgentKind::new_unchecked("antigravity"),
                event_name: "PreInvocation",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    };
    append(
        "bound-root",
        LifecycleSignal::TurnStarted { turn_id: None },
        None,
    );
    // Earlier native children of the root keep the pane's candidate set past the bound the
    // transcript scan reads.
    for index in 0..64 {
        let id = format!("earlier-child-{index}");
        append(&id, LifecycleSignal::SubagentStarted, Some("bound-root"));
    }

    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    let mut payload = antigravity_payload("late-child");
    payload["workspacePaths"] = serde_json::json!([workspace.display().to_string()]);
    payload["invocationNum"] = serde_json::json!(0);
    payload["initialNumSteps"] = serde_json::json!(0);
    payload["lastUserInput"] = serde_json::json!("");
    let mut decoded = decode_hook(adapter, "PreInvocation", &payload);
    decoded.update_lifecycle(|observation| observation.pane_id = Some(pane.clone()));
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        &store,
        adapter,
        &mut decoded,
        &payload,
        crate::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
    assert_eq!(
        antigravity_row(&store, "late-child")
            .parent_agent_id
            .as_deref(),
        Some("bound-root")
    );
}

#[test]
fn ambiguous_and_cyclic_antigravity_parent_candidates_stay_roots() {
    let (_dir, store) = hooks_test_store();
    let adapter = hook_definition(Box::leak(Box::new(CorrelationTestAdapter::default())));
    for root_id in ["root", "other-root"] {
        let mut payload = antigravity_payload(root_id);
        payload["invocationNum"] = serde_json::json!(0);
        feed_antigravity(&store, &adapter, "PreInvocation", payload);
    }
    seed_subagent_candidate(&store, "ambiguous-parent-a", "root");
    seed_subagent_candidate(&store, "ambiguous-parent-b", "root");
    let mut ambiguous = antigravity_payload("ambiguous-child");
    ambiguous["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", ambiguous);
    assert_eq!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == "ambiguous-child")
            .unwrap()
            .parent_agent_id,
        None
    );

    seed_subagent_candidate(&store, "cycle-parent", "cycle-child");
    let mut cyclic = antigravity_payload("cycle-child");
    cyclic["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &adapter, "PreInvocation", cyclic);
    assert_eq!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|state| state.agent_id == "cycle-child")
            .unwrap()
            .parent_agent_id,
        None
    );
}

#[test]
fn recovered_binding_stamps_full_pane_and_reowns_to_in_pane_agent_process() {
    let mut observation = root_observation();
    let mut pane = candidate("terminal_30", true);
    pane.view_id = Some("tab_4".to_owned());
    pane.cwd = Some("/repo/main".to_owned());
    pane.pane_pid = Some(1234);
    let child_pid = 5678;

    super::super::binding::apply_recovered_pane_binding_with(
        &mut observation,
        "sess-1",
        pane.clone(),
        |root_pid| {
            assert_eq!(root_pid, 1234);
            Some(child_pid)
        },
    );

    assert_eq!(observation.pane_id.as_ref(), Some(&pane.pane_id));
    assert_eq!(observation.pane_stamp.as_ref(), Some(&pane));
    let owner = observation.runtime_owner.as_ref().expect("runtime owner");
    assert_eq!(owner.kind, RuntimeOwnerKind::Agent);
    assert_eq!(owner.pid, child_pid);
}

#[test]
fn recovered_binding_preserves_prior_owner_when_agent_process_is_unknown() {
    let mut observation = root_observation();
    let existing_owner = process_owner(RuntimeOwnerKind::Daemon, "sess-1", std::process::id());
    observation.runtime_owner = Some(existing_owner.clone());
    let mut pane = candidate("terminal_30", true);
    pane.view_id = Some("tab_4".to_owned());
    pane.cwd = Some("/repo/main".to_owned());
    pane.pane_pid = Some(1234);

    super::super::binding::apply_recovered_pane_binding_with(
        &mut observation,
        "sess-1",
        pane.clone(),
        |root_pid| {
            assert_eq!(root_pid, 1234);
            None
        },
    );

    assert_eq!(observation.pane_id.as_ref(), Some(&pane.pane_id));
    assert_eq!(observation.pane_stamp.as_ref(), Some(&pane));
    assert_eq!(observation.runtime_owner.as_ref(), Some(&existing_owner));
}

#[test]
fn ingress_accepts_camelcase_field_and_dispatches_the_canonical_event() {
    let payload = serde_json::json!({
        "hookEventName": "session_start",
        "sessionId": "session-1"
    });
    let classified = decode_hook(
        crate::agents::definition_by_kind("grok").unwrap(),
        "session_start",
        &payload,
    );
    assert_eq!(classified.event_name(), "SessionStart");
    assert_eq!(classified.class(), crate::agents::AgentHookClass::Lifecycle);

    let explicit = decode_hook(
        crate::agents::definition_by_kind("grok").unwrap(),
        "post_tool_use",
        &payload,
    );
    assert_eq!(explicit.event_name(), "PostToolUse");
}

// Capabilities this test double has no behavior for.
impl crate::agents::capabilities::InstallationCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::LaunchCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::SessionCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::TranscriptCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::ContextCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::AccountCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::SpendingCapability for CorrelationTestAdapter {}

impl crate::agents::capabilities::RuntimeControlCapability for CorrelationTestAdapter {}

// Capabilities this test double has no behavior for.
impl crate::agents::capabilities::InstallationCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::LaunchCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::SessionCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::TranscriptCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::ContextCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::AccountCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::SpendingCapability for CopilotCorrelationAdapter {}

impl crate::agents::capabilities::RuntimeControlCapability for CopilotCorrelationAdapter {}

// Capabilities this test double has no behavior for.
impl crate::agents::capabilities::InstallationCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::LaunchCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::SessionCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::TranscriptCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::ContextCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::AccountCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::SpendingCapability for PiAdoptionTestAdapter {}

impl crate::agents::capabilities::RuntimeControlCapability for PiAdoptionTestAdapter {}

#[test]
fn drainer_allowlist_excludes_agent_identity_pane_session_and_provider_home_keys() {
    use std::collections::BTreeSet;

    use crate::agents::hook_types::{HOOK_DRAINER_ENV_NAMES, HOOK_ENV_EXTRA_NAMES, HOOK_ENV_NAMES};

    let unique: BTreeSet<&str> = HOOK_DRAINER_ENV_NAMES.iter().copied().collect();
    assert_eq!(
        unique.len(),
        HOOK_DRAINER_ENV_NAMES.len(),
        "HOOK_DRAINER_ENV_NAMES must not contain duplicates"
    );

    for key in HOOK_ENV_NAMES {
        assert!(
            !unique.contains(key),
            "HOOK_DRAINER_ENV_NAMES must not include HOOK_ENV_NAMES entry {key}"
        );
    }

    for agent in crate::agents::all_definitions() {
        for key in agent
            .config_home_env_keys()
            .iter()
            .copied()
            .chain(agent.shared_login_home_env_key())
            .chain(agent.temp_dir_env_keys().iter().copied())
            .chain(
                agent
                    .hook_env_keys()
                    .iter()
                    .copied()
                    .filter(|key| !HOOK_ENV_EXTRA_NAMES.contains(key)),
            )
        {
            assert!(
                !unique.contains(key),
                "HOOK_DRAINER_ENV_NAMES must not include provider key {key} from {}",
                agent.spec().kind
            );
        }
    }

    for forbidden in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "RIMZ_AGENTS_HOME",
        crate::config::Isolation::ENV,
        crate::config::Isolation::SCOPED_HOST_PATHS_ENV,
        crate::config::Isolation::HOST_MNT_NS_ENV,
        "RIMZ_HOST_RELAY",
        "RIMZ_USER_TMPDIR",
        "RIMZ_TEMP_ROOT_KEYS",
    ] {
        assert!(
            !unique.contains(forbidden),
            "HOOK_DRAINER_ENV_NAMES must not include {forbidden}"
        );
    }
}

#[test]
fn a_stream_reply_line_answers_only_its_own_frame() {
    use super::{Exchange, reply_line};
    use crate::agents::HookReply;

    assert_eq!(
        reply_line(br#"{"ingress":"a"}"#, "a"),
        Exchange::Reply(HookReply::Silent)
    );
    assert_eq!(
        reply_line(br#"{"ingress":"a","reply":null}"#, "a"),
        Exchange::Reply(HookReply::Json(serde_json::Value::Null))
    );
    assert_eq!(
        reply_line(br#"{"ingress":"a","reply":{"x":1},"extra":2}"#, "a"),
        Exchange::Reply(HookReply::Json(serde_json::json!({"x": 1})))
    );
    assert_eq!(reply_line(br#"{"ingress":"b"}"#, "a"), Exchange::Garbled);
    assert_eq!(reply_line(b"not json", "a"), Exchange::Garbled);
}

#[test]
fn an_antigravity_quota_stop_holds_a_detached_run_and_a_403_fails_it_on_apply_and_replay() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};
    use crate::store::run::RunStatus;

    let quota_stop: serde_json::Value = serde_json::from_str(include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/quota_stop.json"
    ))
    .unwrap();
    // A 403 is a failure, whatever quota wording its sentence carries.
    let mut forbidden = quota_stop.clone();
    forbidden["error"] = serde_json::json!(
        "transport error (PermissionDenied, HTTP 403): quota project not configured"
    );
    let agent_id = quota_stop["conversationId"].as_str().unwrap();
    let stop_at: jiff::Timestamp = "2026-11-25T18:22:48.276839Z".parse().unwrap();
    let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
    for (payload, held, replay) in [
        (&quota_stop, true, false),
        (&quota_stop, true, true),
        (&forbidden, false, false),
        (&forbidden, false, true),
    ] {
        let (_dir, store) = hooks_test_store();
        let workspace = hooks_test_workspace(Some("main"));
        // A detached run is outside the limit hold bookkeeping, but the pausing stop holds it.
        let mut run = create_antigravity_child_run(&store, agent_id);
        run.report_to = crate::store::run::ReportTo::Nobody;
        crate::harness::run::create(store.paths(), &run).unwrap();
        let frame = crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: stop_at,
            source: adapter.spec().kind_id(),
            event: Some("Stop".into()),
            payload: payload.to_string(),
            cwd: workspace.project_root.clone(),
            hook_pid: std::process::id(),
            env: std::collections::BTreeMap::from([(
                crate::harness::launch::ENV_RUN_ID.to_owned(),
                run.run_id.to_string(),
            )]),
        };
        let scoped = store.for_hook_ingress(frame.event_id.clone(), frame.ts);
        let mut decoded = adapter.decode_hook("Stop", payload, &frame.env).unwrap();
        if replay {
            // The first attempt appended the lifecycle and died before the run fold.
            scoped
                .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                    session_name: &workspace.session_name,
                    agent_kind: adapter.spec().kind_id(),
                    event_name: "Stop",
                    observation: decoded.lifecycle().unwrap(),
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        let recovered = store.read_events().unwrap();
        let attempt = if replay {
            FrameAttempt::Replay
        } else {
            FrameAttempt::First
        };
        with_frame_env(&frame, attempt, || {
            super::super::lifecycle::handle_lifecycle_frame(
                &workspace,
                &frame.cwd,
                &scoped,
                adapter,
                &mut decoded,
                payload,
                &frame.env,
                crate::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
                &recovered,
            )
        })
        .unwrap();
        let settled = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
        let status = if held {
            RunStatus::Running
        } else {
            RunStatus::Failed
        };
        assert_eq!(
            (
                settled.status,
                settled.completed_at.is_some(),
                settled.limit_failure,
                settled.failure_tail
            ),
            (status, !held, None, None),
            "held={held} replay={replay}"
        );
    }
}

#[test]
fn record_lifecycle_seeds_configured_identity_from_frame_env() {
    use crate::hook_drain::{FrameAttempt, with_frame_env};

    let (dir, store) = hooks_test_store();
    let (ambient, named) = (dir.path().join("ambient"), dir.path().join("named"));
    for (root, model, effort) in [
        (&ambient, "gpt-ambient", "low"),
        (&named, "gpt-named", "xhigh"),
    ] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("model = \"{model}\"\nmodel_reasoning_effort = \"{effort}\"\n"),
        )
        .unwrap();
    }
    #[expect(
        unsafe_code,
        reason = "nextest runs each test in its own process, so process env edits are isolated"
    )]
    unsafe {
        std::env::set_var("CODEX_HOME", &ambient);
        std::env::set_var("RIMZ_CODEX_CONFIG", ambient.join("config.toml"));
    }

    let adapter = crate::agents::definition_by_kind("codex").unwrap();
    let workspace = hooks_test_workspace(Some("main"));
    let payload = serde_json::json!({
        "session_id": "codex-env-seed",
        "source": "startup",
        "cwd": workspace.project_root,
    });
    let frame_env = std::collections::BTreeMap::from([
        ("CODEX_HOME".into(), named.to_string_lossy().into_owned()),
        (
            "RIMZ_CODEX_CONFIG".into(),
            named.join("config.toml").to_string_lossy().into_owned(),
        ),
    ]);
    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: adapter.spec().kind_id(),
        event: Some("SessionStart".into()),
        payload: serde_json::to_string(&payload).unwrap(),
        cwd: workspace.project_root.clone(),
        hook_pid: std::process::id(),
        env: frame_env.clone(),
    };
    with_frame_env(&frame, FrameAttempt::First, || {
        let mut decoded = adapter
            .decode_hook("SessionStart", &payload, &frame_env)
            .unwrap();
        handle_lifecycle_hook(
            &workspace,
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            adapter,
            &mut decoded,
            &payload,
            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
    });

    let snapshot = store.snapshot().unwrap();
    let row = snapshot
        .agents
        .iter()
        .find(|row| row.agent_id.as_str() == "codex-env-seed")
        .expect("registered root row");
    assert_eq!(
        (row.model.as_deref(), row.effort.as_deref()),
        (Some("gpt-named"), Some("xhigh"))
    );
}

#[test]
fn sampled_nested_completions_do_not_build_a_repeated_tool_run() {
    let (_dir, store) = hooks_test_store();
    let workspace = hooks_test_workspace(Some("main"));
    let adapter = crate::agents::definition_by_kind("claude").unwrap();
    let apply = |session: &str, tool_use_id: &str| {
        let payload = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "session_id": session,
            "tool_name": "Read",
            "tool_use_id": tool_use_id,
            "tool_input": {"file_path": "/repo/src/lib.rs"},
            "tool_response": {},
        });
        let mut decoded = decode_hook(adapter, "PostToolUse", &payload);
        handle_lifecycle_hook(
            &workspace,
            &store,
            adapter,
            &mut decoded,
            &payload,
            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
    };

    apply("nested-sess", "repl_1");
    apply("nested-sess", "repl_2");
    apply("direct-sess", "toolu_1");
    apply("direct-sess", "toolu_2");

    let mut activity = crate::agent_activity::read_for_keys(
        store.runtime_paths(),
        [("claude", "nested-sess"), ("claude", "direct-sess")],
    );
    activity.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    assert_eq!(activity.len(), 2);
    assert_eq!(activity[0].agent_id.as_str(), "direct-sess");
    assert_eq!(
        activity[0]
            .repeat
            .as_ref()
            .map(|r| (r.tool.as_str(), r.count)),
        Some(("Read", 2))
    );
    assert_eq!(activity[1].agent_id.as_str(), "nested-sess");
    assert_eq!(
        activity[1].repeat, None,
        "sampled nested completions must reset rather than build a repeated-call run"
    );
}

#[test]
fn descriptor_handoff_round_trips_byte_and_cloexec_fds() {
    use std::io::{Read as _, Seek as _, Write as _};
    use std::os::fd::AsFd;

    let (sender, receiver) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut first = tempfile::tempfile().unwrap();
    let mut second = tempfile::tempfile().unwrap();
    first.write_all(b"lock").unwrap();
    second.write_all(b"stream").unwrap();

    super::send_descriptors(&sender, b'\n', &[first.as_fd(), second.as_fd()]).unwrap();
    let (byte, received) = super::receive_descriptors_from(&receiver).unwrap();

    assert_eq!(byte, b'\n');
    assert_eq!(received.len(), 2);
    for fd in &received {
        let flags = rustix::io::fcntl_getfd(fd).unwrap();
        assert!(
            flags.contains(rustix::io::FdFlags::CLOEXEC),
            "received descriptor must be CLOEXEC"
        );
    }
    let contents: Vec<Vec<u8>> = received
        .into_iter()
        .map(|fd| {
            let mut file = std::fs::File::from(fd);
            file.rewind().unwrap();
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).unwrap();
            buf
        })
        .collect();
    assert_eq!(
        contents,
        vec![b"lock".to_vec(), b"stream".to_vec()],
        "received descriptors must preserve send order (lock, then stream)"
    );
}

#[test]
fn stream_reply_writer_and_reader_round_trip() {
    let ingress = crate::ids::EventId::new();

    let mut silent_buf = Vec::new();
    super::write_stream_reply(&mut silent_buf, &ingress, crate::agents::HookReply::Silent).unwrap();
    assert_eq!(silent_buf.last(), Some(&b'\n'));
    assert_eq!(
        super::reply_line(&silent_buf[..silent_buf.len() - 1], ingress.as_str()),
        super::Exchange::Reply(crate::agents::HookReply::Silent)
    );

    let payload = serde_json::json!({"continue": true, "reason": "ok"});
    let mut json_buf = Vec::new();
    super::write_stream_reply(
        &mut json_buf,
        &ingress,
        crate::agents::HookReply::Json(payload.clone()),
    )
    .unwrap();
    assert_eq!(json_buf.last(), Some(&b'\n'));
    assert_eq!(
        super::reply_line(&json_buf[..json_buf.len() - 1], ingress.as_str()),
        super::Exchange::Reply(crate::agents::HookReply::Json(payload))
    );

    assert_eq!(
        super::reply_line(&json_buf[..json_buf.len() - 1], "evt_wrong_id"),
        super::Exchange::Garbled
    );
    assert_eq!(
        super::reply_line(b"not-json", ingress.as_str()),
        super::Exchange::Garbled
    );
}

#[test]
fn child_frame_absolutizes_relative_payload_paths_and_preserves_absolute_and_empty() {
    let (_dir, store) = hooks_test_store();
    let frame_cwd = store.paths().root.join("repo");
    std::fs::create_dir_all(&frame_cwd).unwrap();

    let frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: crate::ids::AgentKind::new_unchecked("claude"),
        event: Some("SessionStart".into()),
        payload: serde_json::json!({
            "cwd": ".",
            "worktree_path": "sub/tree",
            "transcript_path": "./logs/t.jsonl",
            "agent_transcript_path": "",
            "transcriptPath": "/already/abs/t.jsonl",
            "workspace_paths": ["pkg/a", "/abs/b", "  "],
            "workspacePaths": ["./pkg/c"],
            "prompt": "relative/not-a-path-key",
        })
        .to_string(),
        cwd: frame_cwd.clone(),
        hook_pid: std::process::id(),
        env: std::collections::BTreeMap::new(),
    };

    let mapped = super::child_frame(&store, &frame).unwrap();
    let payload: serde_json::Value = serde_json::from_str(&mapped.payload).unwrap();
    assert_eq!(payload["cwd"], frame_cwd.display().to_string());
    assert_eq!(
        payload["worktree_path"],
        frame_cwd.join("sub/tree").display().to_string()
    );
    assert_eq!(
        payload["transcript_path"],
        frame_cwd.join("logs/t.jsonl").display().to_string()
    );
    assert_eq!(payload["agent_transcript_path"], "");
    assert_eq!(payload["transcriptPath"], "/already/abs/t.jsonl");
    assert_eq!(
        payload["workspace_paths"],
        serde_json::json!([
            frame_cwd.join("pkg/a").display().to_string(),
            "/abs/b",
            "  "
        ])
    );
    assert_eq!(
        payload["workspacePaths"],
        serde_json::json!([frame_cwd.join("pkg/c").display().to_string()])
    );
    assert_eq!(payload["prompt"], "relative/not-a-path-key");

    let mut abs_frame = frame;
    abs_frame.payload = serde_json::json!({
        "cwd": "/already/cwd",
        "transcript_path": "/already/t.jsonl",
    })
    .to_string();
    let mapped_abs = super::child_frame(&store, &abs_frame).unwrap();
    assert_eq!(mapped_abs.payload, abs_frame.payload);
}

#[test]
fn child_frame_absolutizes_relative_payload_paths_against_fallback_and_mapped_sandbox_cwd() {
    let (_dir, store) = hooks_test_store();
    let project_root = store.paths().root.join("project-root");
    std::fs::create_dir_all(&project_root).unwrap();

    let removed_frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: crate::ids::AgentKind::new_unchecked("claude"),
        event: Some("Stop".into()),
        payload: serde_json::json!({"transcript_path": "logs/t.jsonl"}).to_string(),
        cwd: store.paths().root.join("deleted-worktree"),
        hook_pid: std::process::id(),
        env: std::collections::BTreeMap::from([(
            crate::workspace::ENV_PROJECT_ROOT.to_owned(),
            project_root.display().to_string(),
        )]),
    };
    let mapped_removed = super::child_frame(&store, &removed_frame).unwrap();
    assert_eq!(mapped_removed.cwd, project_root);
    let payload: serde_json::Value = serde_json::from_str(&mapped_removed.payload).unwrap();
    assert_eq!(
        payload["transcript_path"],
        project_root.join("logs/t.jsonl").display().to_string()
    );

    let unit = store.paths().temp_unit_dir(Some("scout"));
    let host_work = unit.join("work");
    std::fs::create_dir_all(&host_work).unwrap();
    let sandbox_frame = crate::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: crate::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: crate::ids::AgentKind::new_unchecked("claude"),
        event: Some("Stop".into()),
        payload: serde_json::json!({
            "cwd": "nested",
            "transcript_path": "tail.jsonl",
            "agent_transcript_path": "/var/tmp/other.jsonl",
        })
        .to_string(),
        cwd: std::path::PathBuf::from("/tmp/work"),
        hook_pid: std::process::id(),
        env: std::collections::BTreeMap::from([
            ("RIMZ_ISOLATION".to_owned(), "scoped".to_owned()),
            ("RIMZ_AGENT_NAME".to_owned(), "scout".to_owned()),
            (
                crate::config::Isolation::SCOPED_HOST_PATHS_ENV.to_owned(),
                "[]".to_owned(),
            ),
        ]),
    };
    let mapped_sandbox = super::child_frame(&store, &sandbox_frame).unwrap();
    assert_eq!(mapped_sandbox.cwd, host_work);
    let payload: serde_json::Value = serde_json::from_str(&mapped_sandbox.payload).unwrap();
    assert_eq!(
        payload["cwd"],
        host_work.join("nested").display().to_string()
    );
    assert_eq!(
        payload["transcript_path"],
        host_work.join("tail.jsonl").display().to_string()
    );
    assert_eq!(
        payload["agent_transcript_path"],
        unit.join("other.jsonl").display().to_string()
    );
}

#[test]
fn frame_root_requires_verified_workspace_pins() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("room");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let root = root.canonicalize().unwrap();
    let other = other.canonicalize().unwrap();
    let root_id = crate::ids::WorkspaceId::from_project_root(&root);
    let other_id = crate::ids::WorkspaceId::from_project_root(&other);

    let frame =
        |env: std::collections::BTreeMap<String, String>| crate::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: crate::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: crate::ids::AgentKind::new_unchecked("claude"),
            event: Some("Stop".into()),
            payload: "{}".into(),
            cwd: root.clone(),
            hook_pid: std::process::id(),
            env,
        };

    let absent_err = super::frame_root(&frame(std::collections::BTreeMap::new()))
        .expect_err("absent pin keys must fail");
    assert_eq!(
        absent_err.to_string(),
        "hook apply requires verified workspace pins"
    );

    let mismatched_err = super::frame_root(&frame(std::collections::BTreeMap::from([
        (
            crate::workspace::ENV_WORKSPACE_ID.to_owned(),
            other_id.to_string(),
        ),
        (
            crate::workspace::ENV_PROJECT_ROOT.to_owned(),
            root.display().to_string(),
        ),
    ])))
    .expect_err("mismatched pin must fail");
    assert_eq!(
        mismatched_err.to_string(),
        "hook apply requires verified workspace pins"
    );

    let verified = super::frame_root(&frame(std::collections::BTreeMap::from([
        (
            crate::workspace::ENV_WORKSPACE_ID.to_owned(),
            root_id.to_string(),
        ),
        (
            crate::workspace::ENV_PROJECT_ROOT.to_owned(),
            root.display().to_string(),
        ),
    ])))
    .expect("matching pin must verify");
    assert_eq!(verified, root);
}
