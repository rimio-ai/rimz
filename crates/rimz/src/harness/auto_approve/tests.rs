use std::sync::{Arc, Mutex};

use super::*;
use crate::agents::state::{Hibernation, RaisedAsk, RaisedAskState};
use crate::agents::{AskKind, OpenAsk, PermissionMode};
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::store::auto_approve::{AutoApproveClaim, claim};
use crate::store::snapshot::PaneAgent;

fn ask_id(hex16: &str) -> AskId {
    AskId::parse(&format!("ask_{hex16}")).expect("ask id")
}

fn claude_with_permission_ask(
    id: &str,
    ask_hex: &str,
    since: Timestamp,
    mode: Option<PermissionMode>,
) -> AgentState {
    let mut agent = crate::testkit::agent_state("claude", id, since);
    agent.status = crate::agents::AgentStatus::Waiting;
    agent.waiting_since = Some(since);
    agent.mode = mode;
    agent.open_ask = Some(OpenAsk {
        id: ask_id(ask_hex),
        kind: AskKind::Permission,
        extra_questions: 0,
        detail: Some("Bash: ls".to_owned()),
        since,
        native_key: None,
        granted_mode: Some(PermissionMode::Auto),
    });
    agent
}

fn snapshot_with(
    dir: &std::path::Path,
    agents: Vec<AgentState>,
    bound_ids: &[&str],
    now: Timestamp,
) -> (SidebarSnapshot, StatePaths, RuntimePaths) {
    let workspace = WorkspaceId::from_project_root(dir);
    let state = StatePaths::under(workspace.clone(), &dir.join("state")).expect("state");
    let runtime = RuntimePaths::under(workspace.clone(), &dir.join("runtime")).expect("runtime");
    runtime.ensure_dirs().expect("dirs");
    let mut snapshot = SidebarSnapshot::build_with_agents(workspace, agents.clone(), now);
    for (idx, agent) in agents.iter().enumerate() {
        if !bound_ids.contains(&agent.agent_id.as_str()) {
            continue;
        }
        Arc::make_mut(&mut snapshot.agent_panes).push(PaneAgent {
            checkout: None,
            root_lane: false,
            lane: None,
            kind: agent.kind.clone(),
            kind_ordinal: None,
            name: agent.name.clone(),
            name_explicit: false,
            profile: None,
            role: None,
            channel: None,
            agent_id: Some(agent.agent_id.clone()),
            pane_id: PaneId::from_parts(MuxName::Tmux, format!("%{}", idx + 1)),
            pane_pid: None,
            worktree_path: None,
            worktree_branch: None,
        });
    }
    (snapshot, state, runtime)
}

#[test]
fn due_permission_ask_selects_only_eligible_auto_approve_native_permission_past_delay() {
    let since = Timestamp::from_second(1_700_000_000).expect("ts");
    let before = since + Duration::from_secs(5 * 60 - 1);
    let due = since + Duration::from_secs(5 * 60);

    let good = claude_with_permission_ask(
        "sess-ok",
        "0000000000000001",
        since,
        Some(PermissionMode::AutoApprove),
    );
    assert_eq!(due_permission_ask(&good, before), None);
    assert_eq!(
        due_permission_ask(&good, due).map(|a| &a.id),
        Some(&ask_id("0000000000000001"))
    );

    // Wrong ask kinds are never eligible.
    for kind in [AskKind::Question, AskKind::PlanApproval] {
        let mut wrong = good.clone();
        wrong.open_ask.as_mut().expect("ask").kind = kind;
        assert_eq!(due_permission_ask(&wrong, due), None, "{kind:?}");
    }

    // Prompts not raised in granted Auto mode (Manual fallback, absent, or
    // other modes) are never eligible.
    for granted in [
        None,
        Some(PermissionMode::Ask),
        Some(PermissionMode::Plan),
        Some(PermissionMode::Yolo),
    ] {
        let mut wrong = good.clone();
        wrong.open_ask.as_mut().expect("ask").granted_mode = granted;
        assert_eq!(due_permission_ask(&wrong, due), None, "{granted:?}");
    }

    // Raised asks (only raised_ask set, no open_ask) are never eligible.
    let mut raised = good.clone();
    raised.open_ask = None;
    raised.raised_ask = Some(RaisedAsk {
        ask_id: ask_id("0000000000000099"),
        state: RaisedAskState::Open,
        raised_at: since,
        basis_at: since,
        opened_at: Some(since),
        raised_by: None,
        text: None,
        brief: Some("confirm?".to_owned()),
    });
    assert_eq!(due_permission_ask(&raised, due), None);

    // Non-AutoApprove modes are never eligible.
    for mode in [
        None,
        Some(PermissionMode::Plan),
        Some(PermissionMode::Ask),
        Some(PermissionMode::Auto),
        Some(PermissionMode::Yolo),
    ] {
        let mut wrong = good.clone();
        wrong.mode = mode;
        assert_eq!(due_permission_ask(&wrong, due), None, "{mode:?}");
    }

    // Ineligible adapter (Codex) is never selected even if stamped AutoApprove.
    let mut codex = good.clone();
    codex.kind = AgentKind::new_unchecked("codex");
    assert_eq!(due_permission_ask(&codex, due), None);

    // Ended, hibernated, or provider subagent rows are never selected.
    let mut ended = good.clone();
    ended.ended_at = Some(due);
    assert_eq!(due_permission_ask(&ended, due), None);

    let mut hibernated = good.clone();
    hibernated.hibernation = Some(Hibernation {
        frozen_at: due,
        reclaimed_bytes: 0,
        step: 0,
        wake_error: None,
        unloaded_at: Some(due),
    });
    assert_eq!(due_permission_ask(&hibernated, due), None);

    let mut provider_child = good.clone();
    provider_child.parent_agent_id = Some("parent-1".into());
    assert_eq!(due_permission_ask(&provider_child, due), None);
}

fn recording(observed_since: Timestamp) -> (AutoApprover, Arc<Mutex<Vec<AutoApproveRequest>>>) {
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&spawned);
    let approver = AutoApprover::with_spawner(observed_since, move |request| {
        sink.lock().expect("spawned").push(request.clone());
        true
    });
    (approver, spawned)
}

fn take(spawned: &Mutex<Vec<AutoApproveRequest>>) -> Vec<(AskId, AutoApproveReason)> {
    std::mem::take(&mut *spawned.lock().expect("spawned"))
        .into_iter()
        .map(|request| (request.ask_id, request.reason))
        .collect()
}

#[test]
fn approver_holds_at_any_age_an_ask_whose_pane_a_client_focused_while_it_was_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let since = Timestamp::from_millisecond(1_700_000_000_250).expect("ts");
    let agent = claude_with_permission_ask(
        "sess-seen",
        "0000000000000002",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let young = since + Duration::from_secs(60);
    let (snapshot, state, runtime) = snapshot_with(dir.path(), vec![agent], &["sess-seen"], young);
    let pane = snapshot
        .live_agent_pane(&AgentKind::new_unchecked("claude"), &"sess-seen".into())
        .expect("bound pane");
    let opened_ms = since.as_millisecond() as u64;
    let (mut approver, spawned) = recording(since);

    // Focus that ended before the ask opened leaves it to the delay.
    approver.saw(&pane, opened_ms - 1);
    approver.run(&snapshot, &state, &runtime, young);
    assert_eq!(
        take(&spawned),
        [],
        "a young ask focused only before it opened"
    );

    // A client focusing the pane at or after the ask opened takes it, at any age.
    approver.saw(&pane, opened_ms);
    approver.run(&snapshot, &state, &runtime, young);
    assert_eq!(
        take(&spawned),
        [(ask_id("0000000000000002"), AutoApproveReason::Seen)]
    );
}

#[test]
fn host_pass_spawns_only_unclaimed_bound_seen_or_due_asks_respects_throttle_and_fails_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let since = Timestamp::from_second(1_700_000_000).expect("ts");
    let now = since + Duration::from_secs(5 * 60);
    let ready = claude_with_permission_ask(
        "sess-ready",
        "0000000000000010",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let unbound = claude_with_permission_ask(
        "sess-unbound",
        "0000000000000011",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let claimed = claude_with_permission_ask(
        "sess-claimed",
        "0000000000000012",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let seen = claude_with_permission_ask(
        "sess-seen",
        "0000000000000014",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let (snapshot, state, runtime) = snapshot_with(
        dir.path(),
        vec![ready.clone(), unbound, claimed, seen],
        &["sess-ready", "sess-claimed", "sess-seen"],
        now,
    );
    claim(
        &state,
        AutoApproveClaim {
            ask_id: ask_id("0000000000000012"),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-claimed".into(),
            claimed_at: now,
            keys_sent: false,
            provisional: false,
        },
    )
    .expect("claim");
    let (mut approver, spawned) = recording(since);
    let seen_pane = snapshot
        .live_agent_pane(&AgentKind::new_unchecked("claude"), &"sess-seen".into())
        .expect("bound pane");
    approver.saw(&seen_pane, since.as_millisecond() as u64 + 1_000);

    approver.run(&snapshot, &state, &runtime, now);
    assert_eq!(
        take(&spawned),
        [
            (ask_id("0000000000000010"), AutoApproveReason::Due),
            (ask_id("0000000000000014"), AutoApproveReason::Seen),
        ],
        "only bound unclaimed asks spawn, a seen one to be held"
    );

    // Immediate repeat for the same ask is throttled.
    approver.run(&snapshot, &state, &runtime, now + Duration::from_secs(2));
    assert_eq!(take(&spawned), [], "same ask throttled within 5s");

    // After the throttle expires (a helper released its claim on a transient hold), it retries.
    approver.run(&snapshot, &state, &runtime, now + Duration::from_secs(6));
    assert_eq!(take(&spawned).len(), 2, "retries after throttle");

    // A brand-new ask on the same agent is NOT throttled by the earlier ask's stamp.
    let mut next_ask = ready;
    next_ask.open_ask.as_mut().expect("ask").id = ask_id("0000000000000013");
    let (next_snapshot, _, _) = snapshot_with(
        dir.path(),
        vec![next_ask],
        &["sess-ready"],
        now + Duration::from_secs(7),
    );
    approver.run(
        &next_snapshot,
        &state,
        &runtime,
        now + Duration::from_secs(7),
    );
    assert_eq!(
        take(&spawned),
        [(ask_id("0000000000000013"), AutoApproveReason::Due)],
        "new ask id bypasses previous ask throttle"
    );

    // Corrupt claims file fails closed (spawns nothing).
    std::fs::write(&state.auto_approve_claims, b"{corrupt").expect("corrupt");
    approver.run(
        &next_snapshot,
        &state,
        &runtime,
        now + Duration::from_secs(20),
    );
    assert_eq!(take(&spawned), [], "corrupt claim store fails closed");
}

#[test]
fn approver_never_sends_due_for_ask_opened_before_observation_began() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pre_existing_since = Timestamp::from_second(1_700_000_000).expect("ts");
    let observed_since = pre_existing_since + Duration::from_secs(1);
    let post_start_since = observed_since + Duration::from_secs(5);
    let due_now = post_start_since + AUTO_APPROVE_DELAY;

    let pre_existing = claude_with_permission_ask(
        "sess-pre",
        "0000000000000020",
        pre_existing_since,
        Some(PermissionMode::AutoApprove),
    );
    let post_start = claude_with_permission_ask(
        "sess-post",
        "0000000000000021",
        post_start_since,
        Some(PermissionMode::AutoApprove),
    );
    let (snapshot, state, runtime) = snapshot_with(
        dir.path(),
        vec![pre_existing, post_start],
        &["sess-pre", "sess-post"],
        due_now,
    );
    let (mut approver, spawned) = recording(observed_since);

    approver.run(&snapshot, &state, &runtime, due_now);
    assert_eq!(
        take(&spawned),
        [
            (ask_id("0000000000000020"), AutoApproveReason::Seen),
            (ask_id("0000000000000021"), AutoApproveReason::Due),
        ],
        "an ask opened before observation began must be left to the user, never sent Due"
    );
}

#[test]
fn waiting_auto_approve_row_whose_turn_ended_spawns_nothing() {
    use crate::agents::context::{AgentContext, AgentTurnError, TurnSettle, TurnSettleOutcome};

    let dir = tempfile::tempdir().expect("tempdir");
    let since = Timestamp::from_second(1_700_000_000).expect("ts");
    let due = since + AUTO_APPROVE_DELAY;

    let mut error_ended = claude_with_permission_ask(
        "sess-err",
        "0000000000000030",
        since,
        Some(PermissionMode::AutoApprove),
    );
    error_ended.context = Some(AgentContext {
        turn_error: Some(AgentTurnError {
            ended_turn: true,
            at: since + Duration::from_secs(1),
            ..Default::default()
        }),
        ..Default::default()
    });

    let mut interrupted = claude_with_permission_ask(
        "sess-int",
        "0000000000000031",
        since,
        Some(PermissionMode::AutoApprove),
    );
    interrupted.context = Some(AgentContext {
        settle: Some(TurnSettle::new(
            since + Duration::from_secs(1),
            TurnSettleOutcome::Interrupted,
        )),
        ..Default::default()
    });

    let mut newer_activity = claude_with_permission_ask(
        "sess-act",
        "0000000000000032",
        since,
        Some(PermissionMode::AutoApprove),
    );
    newer_activity.last_activity = since + Duration::from_secs(1);

    let mut idle_with_stale_ask = claude_with_permission_ask(
        "sess-idle",
        "0000000000000033",
        since,
        Some(PermissionMode::AutoApprove),
    );
    idle_with_stale_ask.status = crate::agents::AgentStatus::Idle;

    for row in [
        &error_ended,
        &interrupted,
        &newer_activity,
        &idle_with_stale_ask,
    ] {
        assert_eq!(row.actionable_blocking_ask(), None, "{}", row.agent_id);
        assert_eq!(eligible_permission_ask(row), None, "{}", row.agent_id);
        assert_eq!(due_permission_ask(row, due), None, "{}", row.agent_id);
    }

    let (snapshot, state, runtime) = snapshot_with(
        dir.path(),
        vec![
            error_ended,
            interrupted,
            newer_activity,
            idle_with_stale_ask,
        ],
        &["sess-err", "sess-int", "sess-act", "sess-idle"],
        due,
    );
    let (mut approver, spawned) = recording(since);
    approver.run(&snapshot, &state, &runtime, due);
    assert_eq!(
        take(&spawned),
        [],
        "Waiting rows whose turn ended or ask settled must spawn nothing"
    );
}

#[test]
fn approver_caches_settled_claims_without_rereading_and_prunes_on_close() {
    let dir = tempfile::tempdir().expect("tempdir");
    let since = Timestamp::from_second(1_700_000_000).expect("ts");
    let due = since + AUTO_APPROVE_DELAY;
    let agent = claude_with_permission_ask(
        "sess-cached",
        "0000000000000040",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let (snapshot, state, runtime) = snapshot_with(dir.path(), vec![agent], &["sess-cached"], due);
    claim(
        &state,
        AutoApproveClaim {
            ask_id: ask_id("0000000000000040"),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-cached".into(),
            claimed_at: due,
            keys_sent: false,
            provisional: false,
        },
    )
    .expect("claim");
    let (mut approver, spawned) = recording(since);

    // First pass reads records/auto-approve.json and caches the settled claim.
    approver.run(&snapshot, &state, &runtime, due);
    assert_eq!(take(&spawned), []);

    // Removing the claim file proves subsequent passes while the ask stays
    // open do not re-read records/auto-approve.json.
    std::fs::remove_file(&state.auto_approve_claims).expect("remove claims");
    approver.run(&snapshot, &state, &runtime, due + Duration::from_secs(10));
    assert_eq!(
        take(&spawned),
        [],
        "a settled open claim stays cached across folds without re-reading disk"
    );

    // Once the ask closes, the cached id is pruned; a subsequent snapshot
    // with no disk claim spawns again.
    let (empty, _, _) = snapshot_with(dir.path(), vec![], &[], due + Duration::from_secs(11));
    approver.run(&empty, &state, &runtime, due + Duration::from_secs(11));
    approver.run(&snapshot, &state, &runtime, due + Duration::from_secs(12));
    assert_eq!(
        take(&spawned),
        [(ask_id("0000000000000040"), AutoApproveReason::Due)],
        "closing the ask prunes the cached claim id"
    );

    // A provisional reservation (in-flight `Due` helper) is NOT cached, so
    // if the helper releases it on a transient decline, the next pass retries.
    let (mut prov_approver, prov_spawned) = recording(since);
    claim(
        &state,
        AutoApproveClaim {
            ask_id: ask_id("0000000000000040"),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-cached".into(),
            claimed_at: due + Duration::from_secs(20),
            keys_sent: false,
            provisional: true,
        },
    )
    .expect("provisional claim");
    prov_approver.run(&snapshot, &state, &runtime, due + Duration::from_secs(20));
    assert_eq!(take(&prov_spawned), []);
    crate::store::auto_approve::release(&state, &ask_id("0000000000000040")).expect("release");
    prov_approver.run(&snapshot, &state, &runtime, due + Duration::from_secs(26));
    assert_eq!(
        take(&prov_spawned),
        [(ask_id("0000000000000040"), AutoApproveReason::Due)],
        "releasing a provisional claim allows a retry on the next pass"
    );
}
