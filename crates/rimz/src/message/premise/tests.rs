use super::*;
use crate::agents::AgentStatus;
use crate::ids::WorkspaceId;
use crate::store::message::DeliveryGate;

/// The head check reads the card's row only for a record that carries a premise: with the
/// event log unreadable, a plain record still passes and a premised one fails the read.
#[test]
fn head_check_reads_no_row_for_a_record_without_premises() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    std::fs::create_dir_all(&store.paths().events_log).unwrap();
    let receiver = AgentState::stub("claude", "receiver", AgentStatus::Idle);
    let plain = MessageRecord::new(
        workspace_id,
        &receiver,
        "hello".to_owned(),
        DeliveryGate::Done,
    );
    let mut idle = plain.clone();
    idle.idle_since = Some(Timestamp::now());

    assert!(!withdraw_before_candidacy(&workspace, &store, &plain).unwrap());
    assert!(withdraw_before_candidacy(&workspace, &store, &idle).is_err());
}

/// A continue finds its untyped command in history however many records ended after it.
#[test]
fn a_continue_finds_its_untyped_command_past_the_newest_history() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let receiver = AgentState::stub("claude", "receiver", AgentStatus::Idle);
    let record = |text: &str| {
        MessageRecord::new(
            workspace_id.clone(),
            &receiver,
            text.to_owned(),
            DeliveryGate::Done,
        )
    };
    let command = record("/compact");
    store.queue_message(&command, "room").unwrap();
    let later: Vec<_> = (0..500).map(|_| record("later")).collect();
    for message in &later {
        store.queue_message(message, "room").unwrap();
    }
    store
        .withdraw_messages("room", |live| {
            (live.message_id == command.message_id).then(|| "canceled".to_owned())
        })
        .unwrap();
    store
        .withdraw_messages("room", |_| Some("canceled".to_owned()))
        .unwrap();
    let mut follow = record("continue");
    follow.follows_command = Some(command.message_id.clone());

    assert_eq!(
        unsent_command(&store, &follow).unwrap(),
        Some(format!(
            "compaction {} canceled before it was typed",
            command.message_id
        ))
    );
}

/// A result-file run's reminder notice holds only while that run's reminder is unspent and
/// still names it.
#[test]
fn a_result_reminder_notice_is_withdrawn_once_its_reminder_is_spent_or_replaced() {
    use crate::store::run::{ParkCause, ResultReminder, RunRecord, RunStatus};

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let receiver = AgentState::stub("claude", "child", AgentStatus::Idle);
    let mut run = RunRecord::new(
        workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        dir.path().to_path_buf(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.parked_at = Some(Timestamp::now());
    run.parked_on = Some(ParkCause::Message);
    run.result_file = Some(dir.path().join("child.output"));
    let notice = MessageRecord::new(
        workspace_id,
        &receiver,
        "remind".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::System)
    .with_about_run(Some(run.run_id.clone()));
    let judge = |reminder: Option<ResultReminder>| {
        let mut run = run.clone();
        run.result_reminder = reminder;
        crate::harness::run::create(store.paths(), &run).unwrap();
        ended_run(&store, &notice)
    };
    let reminder = |message_id: &crate::ids::MessageId, spent| ResultReminder {
        message_id: message_id.clone(),
        spent,
    };
    assert_eq!(judge(Some(reminder(&notice.message_id, false))), None);
    let spent = Some("result reminder spent before delivery".to_owned());
    assert_eq!(judge(Some(reminder(&notice.message_id, true))), spent);
    assert_eq!(
        judge(Some(reminder(&crate::ids::MessageId::new(), false))),
        spent
    );
    assert_eq!(judge(None), spent);
}

/// A continue parked on the agent's provider limit reads the park under its holder's own kind
/// and session, which a molt to another kind moved.
#[test]
fn a_continue_reads_the_park_of_its_holder_across_a_molt() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let parked_since = Timestamp::now();
    let old = AgentState::stub("claude", "sess-old", AgentStatus::Idle);
    let holder = AgentState::stub("codex", "sess-new", AgentStatus::Idle);
    crate::harness::auto_continue::arm_test_park(
        store.runtime_paths(),
        &holder.kind,
        &holder.agent_id,
        parked_since,
    );
    let mut resume = MessageRecord::new(
        workspace_id,
        &old,
        "continue".to_owned(),
        DeliveryGate::Done,
    );
    resume.premises.push(Premise::ProviderPark { parked_since });
    assert_eq!(ended_park(&store, &resume, Some(&holder)), None);
    assert!(ended_park(&store, &resume, None).is_some());
}

#[test]
fn an_unparseable_park_record_holds_provider_park_premise() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let parked_since = Timestamp::now();
    let holder = AgentState::stub("codex", "sess-new", AgentStatus::Idle);
    crate::harness::auto_continue::arm_test_park(
        store.runtime_paths(),
        &holder.kind,
        &holder.agent_id,
        parked_since,
    );
    let path = store.runtime_paths().lane_path(format!(
        "auto-continue.{}.json",
        crate::store::sidecar::digest(holder.kind.as_str(), holder.agent_id.as_str())
    ));
    assert!(path.exists());
    std::fs::write(&path, b"{not json").unwrap();
    let mut resume = MessageRecord::new(
        workspace_id,
        &holder,
        "continue".to_owned(),
        DeliveryGate::Done,
    );
    resume.premises.push(Premise::ProviderPark { parked_since });
    assert_eq!(ended_park(&store, &resume, Some(&holder)), None);
}

/// The head check judges a premised record on its agent's holder, never on the session a
/// swap replaced.
#[test]
fn head_check_judges_a_premise_on_the_holder_not_the_replaced_session() {
    use crate::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope};
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let request = |id: &str, name| AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: kind.clone(),
        agent_id: crate::ids::AgentSessionId::from(id),
        name,
        launch: Default::default(),
        run_id: None,
        prompt: None,
    };
    let scope = AgentLaunchScope {
        session_name: "room".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let pane = |raw| crate::ids::PaneId::parse(raw).unwrap();
    let row = |key: &str| {
        store
            .audit_rows()
            .unwrap()
            .iter()
            .find(|agent| agent.agent_id == key)
            .cloned()
            .unwrap()
    };
    let first = store
        .begin_agent_launch_batch(
            &[request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "room",
            dir.path(),
            &pane("tmux:%1"),
            None,
        )
        .unwrap();
    let queued_at = Timestamp::now() - std::time::Duration::from_secs(60);
    let mut premised = MessageRecord::new(
        workspace_id,
        &row("launch_a"),
        "still relevant".to_owned(),
        DeliveryGate::Done,
    );
    premised.premises.push(Premise::NotPromptedSince {
        last_prompt_at: Some(queued_at),
    });
    store.queue_message(&premised, "room").unwrap();
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "fixture",
            observation: &crate::agents::AgentLifecycleObservation::new(
                Some("launch_a".into()),
                crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
            ),
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(row("launch_a").last_prompt_at > Some(queued_at));
    let swap = store
        .begin_agent_swap(
            &row("launch_a"),
            &request("launch_b", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    store
        .bind_agent_launch(
            swap.single_identity().unwrap(),
            "room",
            dir.path(),
            &pane("tmux:%2"),
            None,
        )
        .unwrap();

    assert!(!withdraw_before_candidacy(&workspace, &store, &premised).unwrap());
}

/// The head check's hand-off cache check reads both the activity heartbeat (`last_tool_at`)
/// and the published accounts cache (`sign_in`): a tool-bearing Claude turn and a Codex
/// subscription receiver resting past 30m hold while warm and withdraw once cold, and an
/// Antigravity receiver, which declares no lifetime, holds past an hour.
#[test]
fn head_check_hand_off_judges_warmth_from_the_heartbeat_and_sign_in() {
    use crate::agents::account::{AccountsCache, ProviderRecord, RecordedLogin};
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::{
        AgentAccount, AgentContext, AgentLifecycleObservation, AgentTokenUsage, LifecycleSignal,
    };
    use crate::ids::{AgentKind, LoginKey};
    use crate::store::event::EventEnvelope;
    use std::collections::BTreeMap;
    use std::time::Duration;

    let now = Timestamp::now();
    let cold_reason = "agent's prompt cache went cold before the compaction was typed";

    let run = |kind: &str,
               turn_start: Timestamp,
               tool_at: Option<Timestamp>,
               stop_at: Timestamp,
               metered: Option<bool>| {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
        let workspace = ResolvedWorkspace {
            workspace_id: workspace_id.clone(),
            project_root: dir.path().into(),
            cwd_project_root: None,
            root_class: crate::workspace::RootClass::Directory,
            worktree_root: dir.path().into(),
            worktree_branch: None,
            session_name: "room".into(),
            mux_hint: None,
        };
        let store = Store::open(
            crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
            crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        )
        .unwrap();
        let append = |signal: LifecycleSignal, at: Timestamp| {
            let mut event = EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "room",
                kind,
                "test",
                &AgentLifecycleObservation::new(Some("sess".into()), signal),
            );
            event.timestamp = at;
            store.append_event(&event).unwrap();
        };
        append(LifecycleSignal::Registered, turn_start);
        append(LifecycleSignal::TurnStarted { turn_id: None }, turn_start);
        if let Some(tool_at) = tool_at {
            crate::agent_activity::touch(
                store.runtime_paths(),
                kind,
                "sess",
                crate::agent_activity::ToolRun::Reset,
                true,
                tool_at,
            )
            .unwrap();
        }
        append(
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            stop_at,
        );
        if tool_at.is_some() {
            crate::agent_activity::touch(
                store.runtime_paths(),
                kind,
                "sess",
                crate::agent_activity::ToolRun::Reset,
                false,
                stop_at,
            )
            .unwrap();
        }
        let mut context = AgentContext::new(kind, now);
        context.tokens = Some(
            AgentTokenUsage::from_call_split(Some(150_000), None, None, None)
                .with_context_window(Some(200_000)),
        );
        let record = AgentContextRecord::new(kind, "sess", context);
        crate::store::agent_context::write_record(store.runtime_paths(), &record).unwrap();
        if let Some(metered) = metered {
            let mut logins = BTreeMap::new();
            logins.insert(
                LoginKey::default_for(AgentKind::new_unchecked(kind)),
                ProviderRecord {
                    login: Some(RecordedLogin::LoggedIn),
                    probed_at_ms: crate::utils::time::unix_now_ms(),
                    ok: true,
                    account: Some(AgentAccount {
                        metered: Some(metered),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
            crate::disk::atomic::write_temp_then_rename_cache(
                &store.runtime_paths().shared_accounts_path(),
                &AccountsCache { logins },
            )
            .unwrap();
        }
        let row = store.audit_rows().unwrap().iter().next().unwrap().clone();
        let mut compact = MessageRecord::new(
            workspace_id,
            &row,
            "/compact".to_owned(),
            DeliveryGate::Done,
        )
        .with_body(crate::store::message::MessageBody::Command);
        compact
            .premises
            .push(Premise::OverHandOffLimit { threshold: 100_000 });
        store.queue_message(&compact, "room").unwrap();

        let withdrawn = withdraw_before_candidacy(&workspace, &store, &compact).unwrap();
        let error = store
            .list_message_history()
            .unwrap()
            .into_iter()
            .find(|record| record.message_id == compact.message_id)
            .and_then(|record| record.last_error);
        (withdrawn, error)
    };

    let warm_start = now - Duration::from_secs(63 * 60 + 30);
    let cold_start = now - Duration::from_secs(65 * 60);
    let rest_45m = now - Duration::from_secs(45 * 60);
    let rest_12h5m = now - Duration::from_secs(12 * 3600 + 5 * 60);
    let results = vec![
        (
            "claude-warm",
            run(
                "claude",
                warm_start,
                Some(warm_start + Duration::from_secs(4 * 60)),
                warm_start + Duration::from_secs(4 * 60 + 10),
                None,
            ),
        ),
        (
            "claude-cold",
            run(
                "claude",
                cold_start,
                Some(cold_start + Duration::from_secs(4 * 60)),
                cold_start + Duration::from_secs(4 * 60 + 10),
                None,
            ),
        ),
        (
            "antigravity-past-an-hour",
            run(
                "antigravity",
                cold_start,
                Some(cold_start + Duration::from_secs(4 * 60)),
                cold_start + Duration::from_secs(4 * 60 + 10),
                None,
            ),
        ),
        (
            "amp-past-an-hour",
            run(
                "amp",
                cold_start,
                Some(cold_start + Duration::from_secs(4 * 60)),
                cold_start + Duration::from_secs(4 * 60 + 10),
                None,
            ),
        ),
        (
            "codex-sub-warm-45m",
            run("codex", rest_45m, None, rest_45m, Some(true)),
        ),
        (
            "codex-sub-cold-12h5m",
            run("codex", rest_12h5m, None, rest_12h5m, Some(true)),
        ),
        (
            "codex-api-cold-45m",
            run("codex", rest_45m, None, rest_45m, Some(false)),
        ),
    ];
    assert_eq!(
        results,
        vec![
            ("claude-warm", (false, None)),
            ("claude-cold", (true, Some(cold_reason.to_owned()))),
            ("antigravity-past-an-hour", (false, None)),
            ("amp-past-an-hour", (false, None)),
            ("codex-sub-warm-45m", (false, None)),
            ("codex-sub-cold-12h5m", (true, Some(cold_reason.to_owned()))),
            ("codex-api-cold-45m", (true, Some(cold_reason.to_owned()))),
        ]
    );
}

#[test]
fn head_check_hand_off_withdraws_cold_compaction_on_budget_parked_running_row() {
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::{
        AgentContext, AgentLifecycleObservation, AgentTokenUsage, BudgetWindow, LifecycleSignal,
        TurnSettle, TurnSettleOutcome,
    };
    use crate::harness::budget::{
        BudgetLedger, BudgetParkStamp, BudgetSpec, project_parks, write_ledger,
    };
    use crate::ids::{AgentKind, AgentSessionId};
    use crate::store::event::EventEnvelope;
    use std::time::Duration;

    let now = Timestamp::now();
    let turn_start = now - Duration::from_secs(70 * 60);
    let settle_at = turn_start + Duration::from_secs(60);
    let touch_at = settle_at + Duration::from_secs(1);
    let cold_reason = "agent's prompt cache went cold before the compaction was typed";

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let append = |signal: LifecycleSignal, at: Timestamp| {
        let mut event = EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "room",
            "claude",
            "test",
            &AgentLifecycleObservation::new(Some("sess".into()), signal),
        );
        event.timestamp = at;
        store.append_event(&event).unwrap();
    };
    append(LifecycleSignal::Registered, turn_start);
    append(LifecycleSignal::TurnStarted { turn_id: None }, turn_start);

    let mut context = AgentContext::new("claude", now);
    context.tokens = Some(
        AgentTokenUsage::from_call_split(Some(150_000), None, None, None)
            .with_context_window(Some(200_000)),
    );
    context.settle = Some(TurnSettle {
        outcome: TurnSettleOutcome::Interrupted,
        at: settle_at,
    });
    context.recorded_request_at = Some(touch_at);
    let record = AgentContextRecord::new("claude", "sess", context);
    crate::store::agent_context::write_record(store.runtime_paths(), &record).unwrap();

    crate::agent_activity::touch(
        store.runtime_paths(),
        "claude",
        "sess",
        crate::agent_activity::ToolRun::Reset,
        true,
        touch_at,
    )
    .unwrap();

    let mut ledger = BudgetLedger::new(BudgetSpec {
        cap_usd: 1.0,
        window: BudgetWindow::Session,
    });
    ledger.parked = Some(BudgetParkStamp {
        at_cost: 2.0,
        at: settle_at,
    });
    ledger.last_interrupt_at = Some(settle_at);
    write_ledger(
        store.runtime_paths(),
        &AgentKind::new_unchecked("claude"),
        &AgentSessionId::from("sess"),
        &ledger,
    )
    .unwrap();

    // Confirm the sidebar's fold parks this exact Running row and reads it at rest.
    let mut sidebar_snapshot = store.snapshot_cached().unwrap();
    sidebar_snapshot.now = now;
    sidebar_snapshot = sidebar_snapshot.with_agent_activity(&crate::agent_activity::read_for_keys(
        store.runtime_paths(),
        [("claude", "sess")],
    ));
    project_parks(
        |_| false,
        &mut sidebar_snapshot,
        store.runtime_paths(),
        Some(store.paths()),
        &crate::config::MachineConfig::default(),
    );
    assert!(
        sidebar_snapshot.agents[0].budget_park.is_some(),
        "sidebar fold must park the row"
    );
    assert!(
        !sidebar_snapshot.agents[0].holds_open_turn(),
        "sidebar fold must read the parked row as at rest"
    );

    let row = store.audit_rows().unwrap().iter().next().unwrap().clone();
    let mut compact = MessageRecord::new(
        workspace_id,
        &row,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(crate::store::message::MessageBody::Command);
    compact
        .premises
        .push(Premise::OverHandOffLimit { threshold: 100_000 });
    store.queue_message(&compact, "room").unwrap();

    // Confirm the sidebar's own row withdraws the cold hand-off compaction, while an infinite
    // lifetime holds it past expiry.
    assert_eq!(
        compact
            .lapsed_hand_off(
                &sidebar_snapshot.agents[0],
                |row| crate::config::MachineConfig::default()
                    .harness
                    .prompt_cache_lifetime(row),
                now,
            )
            .as_deref(),
        Some(cold_reason),
        "sidebar fold row must withdraw the cold hand-off compaction"
    );
    let infinite: crate::config::HarnessConfig =
        toml::from_str("[prompt_cache_ttl]\nclaude = 'infinite'").unwrap();
    assert_eq!(
        compact.lapsed_hand_off(
            &sidebar_snapshot.agents[0],
            |row| infinite.prompt_cache_lifetime(row),
            now,
        ),
        None,
        "an infinite lifetime must hold a hand-off compaction past expiry"
    );

    let withdrawn = withdraw_before_candidacy(&workspace, &store, &compact).unwrap();
    let history = store
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|record| record.message_id == compact.message_id);
    assert!(
        withdrawn,
        "head check must withdraw the cold hand-off compaction on a budget-parked Running row"
    );
    assert_eq!(
        history
            .as_ref()
            .and_then(|record| record.last_error.as_deref()),
        Some(cold_reason),
        "{history:?}"
    );
}

/// Missing or corrupt sidecars, out-of-catalog logins, older/newer touches, and TTL precedence all
/// follow the sidebar's rules without failing delivery.
#[test]
fn delivery_row_handles_missing_inputs_and_precedence() {
    use crate::agents::account::{AccountsCache, ProviderRecord, RecordedLogin};
    use crate::agents::context::{CacheWriteRetention, SignIn};
    use crate::agents::{AgentAccount, AgentContext};
    use crate::config::HarnessConfig;
    use crate::ids::{AgentKind, LoginKey, LoginName};
    use std::collections::BTreeMap;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let workspace = ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id, dir.path()).unwrap(),
    )
    .unwrap();
    let base_at = Timestamp::from_second(1_700_000_500).unwrap();
    let mut base = AgentState::stub("codex", "sess", AgentStatus::Idle);
    base.last_activity = base_at;

    // 1. Missing heartbeat, missing accounts cache, missing budget ledger, and absent
    // workspace_record leave the row untouched.
    let missing = super::super::delivery_row(&workspace, &store, base.clone(), base_at);
    assert_eq!(missing.last_activity, base_at);
    assert_eq!(missing.last_tool_at, None);
    assert_eq!(missing.tool_repeat, None);
    assert_eq!(missing.sign_in, None);
    assert_eq!(missing.budget_park, None);

    // 2. A touch older than `last_activity` sets `last_tool_at` and leaves `last_activity` and
    // `tool_repeat` untouched; a newer touch advances all three.
    let older = base_at - Duration::from_secs(60);
    crate::agent_activity::touch(
        store.runtime_paths(),
        "codex",
        "sess",
        crate::agent_activity::ToolRun::Call {
            tool: "Bash",
            digest: "d1",
        },
        true,
        older,
    )
    .unwrap();
    let with_older = super::super::delivery_row(&workspace, &store, base.clone(), base_at);
    assert_eq!(with_older.last_tool_at, Some(older));
    assert_eq!(with_older.last_activity, base_at);
    assert_eq!(with_older.tool_repeat, None);

    let newer = base_at + Duration::from_secs(60);
    crate::agent_activity::touch(
        store.runtime_paths(),
        "codex",
        "sess",
        crate::agent_activity::ToolRun::Call {
            tool: "Bash",
            digest: "d1",
        },
        true,
        newer,
    )
    .unwrap();
    let with_newer = super::super::delivery_row(&workspace, &store, base.clone(), base_at);
    assert_eq!(with_newer.last_tool_at, Some(newer));
    assert_eq!(with_newer.last_activity, newer);
    assert_eq!(
        with_newer.tool_repeat.as_ref().map(|repeat| (
            repeat.tool.as_str(),
            repeat.digest.as_str(),
            repeat.count
        )),
        Some(("Bash", "d1", 2))
    );

    // 3. A named login outside the room's resolved catalog leaves `sign_in` unset even when
    // `accounts.json` holds an entry for it, while the room's default login resolves to
    // `SignIn::Subscription`.
    let mut logins = BTreeMap::new();
    let record = ProviderRecord {
        login: Some(RecordedLogin::LoggedIn),
        probed_at_ms: crate::utils::time::unix_now_ms(),
        ok: true,
        account: Some(AgentAccount {
            metered: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    logins.insert(
        LoginKey::default_for(AgentKind::new_unchecked("codex")),
        record.clone(),
    );
    logins.insert(
        LoginKey::new(
            AgentKind::new_unchecked("codex"),
            "work".parse::<LoginName>().unwrap(),
        ),
        record,
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &store.runtime_paths().shared_accounts_path(),
        &AccountsCache { logins },
    )
    .unwrap();

    let mut uncataloged = base.clone();
    uncataloged.login = Some("work".parse::<LoginName>().unwrap());
    let uncataloged = super::super::delivery_row(&workspace, &store, uncataloged, base_at);
    assert_eq!(uncataloged.sign_in, None);

    let default_sub = super::super::delivery_row(&workspace, &store, base.clone(), base_at);
    assert_eq!(default_sub.sign_in, Some(SignIn::Subscription));
    assert_eq!(
        HarnessConfig::default().prompt_cache_lifetime(&default_sub),
        Some(Duration::from_secs(12 * 3600))
    );

    // 4. Plain `prompt_cache_ttl.codex` and an observed split cache write still win over `sign_in`.
    let plain_cfg: HarnessConfig = toml::from_str("[prompt_cache_ttl]\ncodex = '15m'").unwrap();
    assert_eq!(
        plain_cfg.prompt_cache_lifetime(&default_sub),
        Some(Duration::from_secs(15 * 60))
    );
    let mut with_split = default_sub;
    with_split.context = Some(AgentContext {
        last_cache_write: Some(CacheWriteRetention::FiveMinutes),
        ..AgentContext::default()
    });
    assert_eq!(
        plain_cfg.prompt_cache_lifetime(&with_split),
        Some(Duration::from_secs(5 * 60))
    );
}

#[test]
fn unsent_command_keeps_queued_missing_and_typed_unconfirmed_commands() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_000000000000000000000000").unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let receiver = AgentState::stub("claude", "receiver", AgentStatus::Idle);
    let follow_for = |command_id: crate::ids::MessageId| {
        let mut follow = MessageRecord::new(
            workspace_id.clone(),
            &receiver,
            "continue".to_owned(),
            DeliveryGate::Done,
        );
        follow.follows_command = Some(command_id);
        follow
    };

    let queued = MessageRecord::new(
        workspace_id.clone(),
        &receiver,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(crate::store::message::MessageBody::Command);
    store.queue_message(&queued, "room").unwrap();
    assert_eq!(
        unsent_command(&store, &follow_for(queued.message_id)).unwrap(),
        None
    );

    let missing = crate::ids::MessageId::new();
    assert_eq!(unsent_command(&store, &follow_for(missing)).unwrap(), None);

    let typed = MessageRecord::new(
        workspace_id.clone(),
        &receiver,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(crate::store::message::MessageBody::Command);
    store.queue_message(&typed, "room").unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&typed), "room")
        .unwrap();
    store
        .reconcile_stale_messages(
            "room",
            Timestamp::now() + jiff::SignedDuration::from_hours(1),
            3,
        )
        .unwrap();
    let settled = crate::store::message::read_record(store.paths(), &typed.message_id)
        .unwrap()
        .expect("timed-out command in history");
    assert_eq!(settled.status, MessageStatus::TimedOut);
    assert!(settled.last_sent_at.is_some());
    assert_eq!(settled.delivered_at, None);
    assert_eq!(
        unsent_command(&store, &follow_for(typed.message_id)).unwrap(),
        None
    );
}
