use super::*;

#[test]
fn exec_wrapper_argv_names_rimz_by_any_path() {
    let argv = |program: &str| -> Vec<String> {
        [program, "agents", "exec", "--", "claude"]
            .map(String::from)
            .to_vec()
    };
    for program in [
        "rimz",
        "/usr/local/bin/rimz",
        "./target/debug/rimz",
        "target/debug/rimz",
    ] {
        assert!(is_rimz_exec_argv(&argv(program)), "{program}");
    }
    assert!(!is_rimz_exec_argv(&argv("./target/debug/rimz-dev")));
}

#[test]
fn an_automatic_hibernations_assist_is_claimed_once() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id, dir.path()).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-1");
    assert!(
        claim_hibernate_assist(&runtime, &kind, &agent_id, 500).is_none(),
        "a manual hibernation records no claim"
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &pending_assist_path(&runtime, &kind, &agent_id),
        &PendingHibernateAssist {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            label: "@worker".into(),
            idle_secs: 60,
            prior_reclaimed: 200,
        },
    )
    .unwrap();
    let assist = claim_hibernate_assist(&runtime, &kind, &agent_id, 500).expect("first claim");
    assert!(matches!(
        assist.assist,
        Assist::Hibernate {
            hibernated: true,
            reclaimed_bytes: Some(300),
            ..
        }
    ));
    assert!(
        claim_hibernate_assist(&runtime, &kind, &agent_id, 500).is_none(),
        "the wrapper and the helper never both count one hibernation"
    );
}

#[test]
fn current_focus_intent_holds_before_the_published_frame_catches_up() {
    use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id.clone(), dir.path()).unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let now = crate::utils::time::unix_now_ms();
    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id,
        vec![],
        jiff::Timestamp::now(),
    );
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "room".into(),
        pane_id: pane.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: now,
        applied_at_ms: None,
        state: FocusIntentState::Requested,
        pre_action: vec![],
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&runtime, &anchor).unwrap();
    assert!(
        pane_focused_in(&runtime, None, &snapshot, &pane),
        "locked decision must see focus intent absent from the raw store snapshot"
    );
}

#[test]
fn foreign_session_focus_anchor_does_not_hold_pane() {
    use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id.clone(), dir.path()).unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let now = crate::utils::time::unix_now_ms();
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id,
        vec![],
        jiff::Timestamp::now(),
    );
    snapshot.pane_session_name = Some("room".into());
    let foreign = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "other-room".into(),
        pane_id: pane.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: now,
        applied_at_ms: None,
        state: FocusIntentState::Requested,
        pre_action: vec![],
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&runtime, &foreign).unwrap();
    assert!(!pane_focused_in(&runtime, None, &snapshot, &pane));

    let same_session = FocusAnchor {
        session_name: "room".into(),
        ..foreign
    };
    crate::mux::focus_anchor::store(&runtime, &same_session).unwrap();
    assert!(pane_focused_in(&runtime, None, &snapshot, &pane));
}

fn fixture() -> (
    tempfile::TempDir,
    crate::RuntimePaths,
    HibernateHelperRequest,
) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("runtime")).unwrap();
    let request = HibernateHelperRequest {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "session".into(),
        pane_id: "tmux:%3".parse().unwrap(),
        root_pid: 10,
        planned_past: None,
    };
    (dir, runtime, request)
}

#[test]
fn assists_for_holds_are_paced_by_changes_in_reason() {
    let (_dir, runtime, request) = fixture();
    let now = jiff::Timestamp::from_second(1_000).unwrap();
    let id = StructuralIdentity {
        pane_id: request.pane_id.clone(),
        pane_pid: request.root_pid,
        epoch: 0,
        owner_pid: None,
        owner_process_start: None,
        pane_process_start: None,
        build_id: Some("b1".into()),
    };
    let hibernate_nowrapper = || VerdictInput::Structural(id.clone());
    let hibernate_reason = Hold::NoWrapper.reason();
    assert!(record_verdict(
        &runtime,
        &request.kind,
        &request.agent_id,
        &hibernate_reason,
        hibernate_nowrapper(),
        now,
    ));
    assert!(!record_verdict(
        &runtime,
        &request.kind,
        &request.agent_id,
        &hibernate_reason,
        hibernate_nowrapper(),
        now,
    ));
    assert!(record_verdict(
        &runtime,
        &request.kind,
        &request.agent_id,
        "WrapperNudgeFailed",
        VerdictInput::Transient {
            agent_rested_at: None,
        },
        now,
    ));
    assert!(!record_verdict(
        &runtime,
        &request.kind,
        &request.agent_id,
        "WrapperNudgeFailed",
        VerdictInput::Transient {
            agent_rested_at: None,
        },
        now,
    ));
    assert!(record_verdict(
        &runtime,
        &request.kind,
        &request.agent_id,
        &hibernate_reason,
        hibernate_nowrapper(),
        now,
    ));
}

#[test]
fn repeated_transient_refusal_within_one_rest_raises_attempts_and_retry_at() {
    let (_dir, runtime, request) = fixture();
    let rested = jiff::Timestamp::from_second(1_000).unwrap();
    let mut now = jiff::Timestamp::from_second(2_000).unwrap();
    let mut assists = Vec::new();
    let mut observed = Vec::new();
    let expected = [
        (1_u32, 60_i64),
        (2, 120),
        (3, 240),
        (4, 480),
        (5, 900),
        (6, 900),
    ];
    let mut verdicts = read_verdicts(&runtime);
    for &(_, delay) in &expected {
        let settled = now + std::time::Duration::from_secs(30);
        settle_batch_agent(
            &runtime,
            &mut verdicts,
            None,
            &request,
            now,
            settled,
            BatchAgentOutcome::Attempted(Box::new(AttemptedOutcome {
                label: "@coder".into(),
                idle_secs: 1_000,
                disposition: Disposition::Refused {
                    reason: "WrapperNudgeFailed".into(),
                    class: VerdictInput::Transient {
                        agent_rested_at: Some(rested),
                    },
                    assist: RefusalAssist::Hold,
                },
            })),
            &mut |record| assists.push(record),
        );
        let verdict = read_verdicts(&runtime)
            .get(&request.kind, &request.agent_id)
            .cloned();
        let Some(StageVerdict {
            recorded_at,
            class: VerdictClass::Transient { attempts, retry_at },
            ..
        }) = verdict
        else {
            panic!("expected transient verdict, got {verdict:?}");
        };
        assert_eq!(
            recorded_at, now,
            "recorded_at must keep the pre-attempt sample"
        );
        observed.push((attempts, retry_at.duration_since(settled).as_secs()));
        now = settled + std::time::Duration::from_secs(delay as u64);
    }
    assert_eq!(observed, expected);
    assert_eq!(
        assists.len(),
        1,
        "repeated transient refusal with unchanged reason appends one assist: {assists:?}"
    );
    let next_rest = now + std::time::Duration::from_secs(1);
    let next_now = next_rest + std::time::Duration::from_secs(600);
    let next_settled = next_now + std::time::Duration::from_secs(45);
    settle_batch_agent(
        &runtime,
        &mut verdicts,
        None,
        &request,
        next_now,
        next_settled,
        BatchAgentOutcome::Attempted(Box::new(AttemptedOutcome {
            label: "@coder".into(),
            idle_secs: 600,
            disposition: Disposition::Refused {
                reason: "WrapperNudgeFailed".into(),
                class: VerdictInput::Transient {
                    agent_rested_at: Some(next_rest),
                },
                assist: RefusalAssist::Hold,
            },
        })),
        &mut |record| assists.push(record),
    );
    let reset = read_verdicts(&runtime)
        .get(&request.kind, &request.agent_id)
        .cloned();
    assert!(
        matches!(
            reset,
            Some(StageVerdict {
                recorded_at,
                class: VerdictClass::Transient { attempts: 1, retry_at },
                ..
            }) if recorded_at == next_now && retry_at == next_settled + std::time::Duration::from_secs(60)
        ),
        "new rest resets settled transient attempts to 1 at 60s from settlement: {reset:?}"
    );
}

#[test]
fn only_a_readable_record_without_the_entry_says_the_pane_is_closing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        WorkspaceId::from_project_root(dir.path()),
        &dir.path().join("state"),
    )
    .unwrap();
    let ordered = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "session".into(),
        pane_id: "tmux:%3".parse().unwrap(),
        since: jiff::Timestamp::UNIX_EPOCH,
        reclaimed_bytes: 0,
        wake_error: None,
        wake_retry: None,
        restart: Some(crate::agents::state::RestartOrder {
            ordered_at: jiff::Timestamp::from_second(1).unwrap(),
            tried: false,
            account: None,
            continue_session: true,
            no_continue: false,
            run: None,
            abandons_run: None,
            unbriefed: false,
        }),
        stage: Stage::Stopping,
        wrapper_pid: None,
        wrapper_start: None,
    };
    let resting = Entry {
        restart: None,
        stage: Stage::Hibernating,
        ..ordered.clone()
    };
    assert_eq!(
        publish_hibernating_if_stopping(&paths, resting.clone()).unwrap(),
        None
    );
    crate::store::hibernate::record(&paths, ordered.clone()).unwrap();
    let published = Entry {
        stage: Stage::Hibernating,
        ..ordered
    };
    assert_eq!(
        publish_hibernating_if_stopping(&paths, resting.clone()).unwrap(),
        Some(published.clone())
    );
    assert_eq!(crate::store::hibernate::read(&paths), [published]);
    std::fs::write(&paths.hibernation, "broken").unwrap();
    let error = publish_hibernating_if_stopping(&paths, resting).unwrap_err();
    assert!(error.to_string().contains("cannot be read"), "{error}");
}
