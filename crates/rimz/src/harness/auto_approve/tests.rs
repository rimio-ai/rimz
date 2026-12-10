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
    assert_eq!(due_permission_ask(&good, None, before), None);
    assert_eq!(
        due_permission_ask(&good, None, due).map(|a| &a.id),
        Some(&ask_id("0000000000000001"))
    );
    // A clock floor later than `ask.since` delays due time to `floor + 5m`;
    // a floor earlier than `ask.since` leaves due time at `ask.since + 5m`.
    let later_floor = since + Duration::from_secs(120);
    assert_eq!(
        due_permission_ask(&good, Some(since - Duration::from_secs(60)), due).map(|a| &a.id),
        Some(&ask_id("0000000000000001"))
    );
    assert_eq!(due_permission_ask(&good, Some(later_floor), due), None);
    assert_eq!(
        due_permission_ask(
            &good,
            Some(later_floor),
            later_floor + Duration::from_secs(5 * 60 - 1)
        ),
        None
    );
    assert_eq!(
        due_permission_ask(&good, Some(later_floor), later_floor + AUTO_APPROVE_DELAY)
            .map(|a| &a.id),
        Some(&ask_id("0000000000000001"))
    );

    // Wrong ask kinds are never eligible.
    for kind in [
        AskKind::DiffReview,
        AskKind::Question,
        AskKind::PlanApproval,
    ] {
        let mut wrong = good.clone();
        wrong.open_ask.as_mut().expect("ask").kind = kind;
        assert_eq!(due_permission_ask(&wrong, None, due), None, "{kind:?}");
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
        assert_eq!(due_permission_ask(&wrong, None, due), None, "{granted:?}");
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
    assert_eq!(due_permission_ask(&raised, None, due), None);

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
        assert_eq!(due_permission_ask(&wrong, None, due), None, "{mode:?}");
    }

    // Eligible Antigravity ask with granted Auto mode is selected past the delay;
    // without Auto proof it stays manual.
    let mut agy = good.clone();
    agy.kind = AgentKind::new_unchecked("antigravity");
    agy.open_ask.as_mut().expect("ask").detail = None;
    assert_eq!(due_permission_ask(&agy, None, before), None);
    assert_eq!(
        due_permission_ask(&agy, None, due).map(|a| &a.id),
        Some(&ask_id("0000000000000001"))
    );
    let mut agy_manual = agy.clone();
    agy_manual.open_ask.as_mut().expect("ask").granted_mode = None;
    assert_eq!(due_permission_ask(&agy_manual, None, due), None);

    // Ineligible adapter (Codex) is never selected even if stamped AutoApprove.
    let mut codex = good.clone();
    codex.kind = AgentKind::new_unchecked("codex");
    assert_eq!(due_permission_ask(&codex, None, due), None);

    // Ended, hibernated, or provider subagent rows are never selected.
    let mut ended = good.clone();
    ended.ended_at = Some(due);
    assert_eq!(due_permission_ask(&ended, None, due), None);

    let mut hibernated = good.clone();
    hibernated.hibernation = Some(Hibernation {
        frozen_at: due,
        reclaimed_bytes: 0,
        step: 0,
        wake_error: None,
        unloaded_at: Some(due),
    });
    assert_eq!(due_permission_ask(&hibernated, None, due), None);

    let mut provider_child = good.clone();
    provider_child.parent_agent_id = Some("parent-1".into());
    assert_eq!(due_permission_ask(&provider_child, None, due), None);
}

fn recording(observed_since: Timestamp) -> (AutoApprover, Arc<Mutex<Vec<AutoApproveRequest>>>) {
    recording_with_focus_restart(observed_since, true)
}

fn recording_with_focus_restart(
    observed_since: Timestamp,
    focus_restarts_clock: bool,
) -> (AutoApprover, Arc<Mutex<Vec<AutoApproveRequest>>>) {
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&spawned);
    let mut approver = AutoApprover::with_spawner(observed_since, move |request| {
        sink.lock().expect("spawned").push(request.clone());
        true
    });
    approver.set_focus_restarts_clock(focus_restarts_clock);
    (approver, spawned)
}

fn take(spawned: &Mutex<Vec<AutoApproveRequest>>) -> Vec<AskId> {
    std::mem::take(&mut *spawned.lock().expect("spawned"))
        .into_iter()
        .map(|request| request.ask_id)
        .collect()
}

fn take_with_reason(spawned: &Mutex<Vec<AutoApproveRequest>>) -> Vec<(AskId, AutoApproveReason)> {
    std::mem::take(&mut *spawned.lock().expect("spawned"))
        .into_iter()
        .map(|request| (request.ask_id, request.reason))
        .collect()
}

#[test]
fn approver_restarts_delay_on_client_focus_at_or_after_open_and_yields_no_claim() {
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

    // Focus that ended before the ask opened does not move the clock.
    approver.saw(&pane, opened_ms - 1);
    approver.run(&snapshot, &state, &runtime, young);
    assert_eq!(
        take(&spawned),
        [],
        "young ask focused only before open waits"
    );

    // Focus at or after open yields no request/claim and restarts the 5m clock from focus.
    let focus1 = since + Duration::from_secs(90);
    approver.saw(&pane, focus1.as_millisecond() as u64);
    approver.run(&snapshot, &state, &runtime, young);
    assert_eq!(take(&spawned), [], "focus yields no immediate Seen claim");
    assert!(
        !state.auto_approve_claims.exists(),
        "focus must not create a claim record"
    );

    // Original open + 5m is no longer due; focus1 + 5m - 1s is not yet due.
    approver.run(&snapshot, &state, &runtime, since + AUTO_APPROVE_DELAY);
    assert_eq!(take(&spawned), [], "open + 5m must wait for focus1 + 5m");
    approver.run(
        &snapshot,
        &state,
        &runtime,
        focus1 + AUTO_APPROVE_DELAY - Duration::from_secs(1),
    );
    assert_eq!(take(&spawned), [], "1s before focus1 + 5m must wait");

    // A later focus restarts the clock again.
    let focus2 = focus1 + Duration::from_secs(120);
    approver.saw(&pane, focus2.as_millisecond() as u64);
    approver.run(&snapshot, &state, &runtime, focus1 + AUTO_APPROVE_DELAY);
    assert_eq!(
        take(&spawned),
        [],
        "a later focus restarts the 5m clock past focus1 + 5m"
    );
    approver.run(
        &snapshot,
        &state,
        &runtime,
        focus2 + AUTO_APPROVE_DELAY - Duration::from_secs(1),
    );
    assert_eq!(take(&spawned), [], "1s before focus2 + 5m must wait");

    // Once focus2 + 5m elapses, the ask becomes due.
    approver.run(&snapshot, &state, &runtime, focus2 + AUTO_APPROVE_DELAY);
    assert_eq!(
        take_with_reason(&spawned),
        [(ask_id("0000000000000002"), AutoApproveReason::Due)],
        "ask becomes due 5 minutes after the latest focus"
    );
}

#[test]
fn approver_hands_over_with_seen_immediately_on_focus_when_input_does_not_outlive_viewer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pre_existing_since = Timestamp::from_millisecond(1_700_000_000_000).expect("ts");
    let observed_since = pre_existing_since + Duration::from_secs(60);
    let opened_since = observed_since + Duration::from_secs(10);
    let young = opened_since + Duration::from_secs(60);

    let pre_existing = claude_with_permission_ask(
        "sess-pre-non-tty",
        "0000000000000050",
        pre_existing_since,
        Some(PermissionMode::AutoApprove),
    );
    let focused = claude_with_permission_ask(
        "sess-seen-non-tty",
        "0000000000000051",
        opened_since,
        Some(PermissionMode::AutoApprove),
    );
    let (snapshot, state, runtime) = snapshot_with(
        dir.path(),
        vec![pre_existing, focused],
        &["sess-pre-non-tty", "sess-seen-non-tty"],
        young,
    );
    let focused_pane = snapshot
        .live_agent_pane(
            &AgentKind::new_unchecked("claude"),
            &"sess-seen-non-tty".into(),
        )
        .expect("bound pane");
    let (mut approver, spawned) = recording_with_focus_restart(observed_since, false);

    // Focus that ended before the ask opened does not hand over; pre-existing
    // ask opened before observation does NOT yield Seen either (AC9).
    approver.saw(&focused_pane, opened_since.as_millisecond() as u64 - 1);
    approver.run(&snapshot, &state, &runtime, young);
    assert_eq!(
        take_with_reason(&spawned),
        [],
        "focus before open and pre-observation asks must not yield Seen"
    );

    // Focus at or after open yields a Seen request immediately while the ask
    // is still young (no 5-minute wait).
    approver.saw(&focused_pane, opened_since.as_millisecond() as u64);
    approver.run(&snapshot, &state, &runtime, young);
    assert_eq!(
        take_with_reason(&spawned),
        [(ask_id("0000000000000051"), AutoApproveReason::Seen)],
        "focus at or after open off Linux must yield Seen immediately"
    );

    // Settling that Seen claim keeps the focused ask quiet while the
    // pre-observation ask stays on its observation + 5m Due clock.
    claim(
        &state,
        AutoApproveClaim {
            ask_id: ask_id("0000000000000051"),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-seen-non-tty".into(),
            claimed_at: young,
            keys_sent: false,
            provisional: false,
        },
    )
    .expect("settle seen claim");
    approver.run(
        &snapshot,
        &state,
        &runtime,
        observed_since + AUTO_APPROVE_DELAY - Duration::from_secs(1),
    );
    assert_eq!(
        take_with_reason(&spawned),
        [],
        "pre-observation ask still waits until observed_since + 5m off Linux"
    );
    approver.run(
        &snapshot,
        &state,
        &runtime,
        observed_since + AUTO_APPROVE_DELAY,
    );
    assert_eq!(
        take_with_reason(&spawned),
        [(ask_id("0000000000000050"), AutoApproveReason::Due)],
        "pre-observation ask becomes Due at observed_since + 5m off Linux"
    );
}

#[test]
fn host_pass_spawns_only_unclaimed_bound_due_asks_respects_throttle_and_fails_closed() {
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
    let focused = claude_with_permission_ask(
        "sess-focused",
        "0000000000000014",
        since,
        Some(PermissionMode::AutoApprove),
    );
    let (snapshot, state, runtime) = snapshot_with(
        dir.path(),
        vec![ready.clone(), unbound, claimed, focused],
        &["sess-ready", "sess-claimed", "sess-focused"],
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
    let focused_pane = snapshot
        .live_agent_pane(&AgentKind::new_unchecked("claude"), &"sess-focused".into())
        .expect("bound pane");
    approver.saw(&focused_pane, since.as_millisecond() as u64 + 10_000);

    approver.run(&snapshot, &state, &runtime, now);
    assert_eq!(
        take(&spawned),
        [ask_id("0000000000000010")],
        "only bound unclaimed asks past their clock spawn; focused ask waits for focus + 5m"
    );

    // Immediate repeat for the same ask is throttled.
    approver.run(&snapshot, &state, &runtime, now + Duration::from_secs(2));
    assert_eq!(take(&spawned), [], "same ask throttled within 5s");

    // After the throttle expires (a helper released its claim on a transient hold), it retries.
    approver.run(&snapshot, &state, &runtime, now + Duration::from_secs(6));
    assert_eq!(
        take(&spawned),
        [ask_id("0000000000000010")],
        "retries ready ask after throttle while focused ask still waits"
    );

    // Once focus + 5m arrives, the focused ask becomes due too.
    approver.run(&snapshot, &state, &runtime, now + Duration::from_secs(12));
    assert_eq!(
        take(&spawned),
        [ask_id("0000000000000010"), ask_id("0000000000000014"),],
        "focused ask spawns once 5 minutes pass from its focus sighting"
    );

    // A brand-new ask on the same agent is NOT throttled by the earlier ask's stamp.
    let mut next_ask = ready;
    next_ask.open_ask.as_mut().expect("ask").id = ask_id("0000000000000013");
    let (next_snapshot, _, _) = snapshot_with(
        dir.path(),
        vec![next_ask],
        &["sess-ready"],
        now + Duration::from_secs(13),
    );
    approver.run(
        &next_snapshot,
        &state,
        &runtime,
        now + Duration::from_secs(13),
    );
    assert_eq!(
        take(&spawned),
        [ask_id("0000000000000013")],
        "new ask id bypasses previous ask throttle"
    );

    // Corrupt claims file fails closed (spawns nothing).
    std::fs::write(&state.auto_approve_claims, b"{corrupt").expect("corrupt");
    approver.run(
        &next_snapshot,
        &state,
        &runtime,
        now + Duration::from_secs(25),
    );
    assert_eq!(take(&spawned), [], "corrupt claim store fails closed");
}

#[test]
fn approver_starts_clock_at_observation_for_ask_opened_before_observation_began() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pre_existing_since = Timestamp::from_second(1_700_000_000).expect("ts");
    let observed_since = pre_existing_since + Duration::from_secs(60);
    let post_start_since = observed_since + Duration::from_secs(30);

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
        observed_since + AUTO_APPROVE_DELAY,
    );
    let (mut approver, spawned) = recording(observed_since);

    // Past pre_existing's own 5m age, but still before observed_since + 5m: spawns nothing.
    approver.run(
        &snapshot,
        &state,
        &runtime,
        pre_existing_since + AUTO_APPROVE_DELAY,
    );
    assert_eq!(
        take(&spawned),
        [],
        "ask opened before observation must not spawn at open + 5m"
    );
    approver.run(
        &snapshot,
        &state,
        &runtime,
        observed_since + AUTO_APPROVE_DELAY - Duration::from_secs(1),
    );
    assert_eq!(
        take(&spawned),
        [],
        "1s before observed_since + 5m must still wait"
    );

    // At observed_since + 5m, the pre-existing ask becomes due (post-start still waits 30s).
    approver.run(
        &snapshot,
        &state,
        &runtime,
        observed_since + AUTO_APPROVE_DELAY,
    );
    assert_eq!(
        take(&spawned),
        [ask_id("0000000000000020")],
        "ask opened before observation becomes due at observed_since + 5m"
    );

    // At post_start_since + 5m, the post-start ask becomes due too.
    approver.run(
        &snapshot,
        &state,
        &runtime,
        post_start_since + AUTO_APPROVE_DELAY,
    );
    assert!(
        take(&spawned).contains(&ask_id("0000000000000021")),
        "ask opened after observation becomes due at its own open + 5m"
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
        assert_eq!(due_permission_ask(row, None, due), None, "{}", row.agent_id);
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
        [ask_id("0000000000000040")],
        "closing the ask prunes the cached claim id"
    );

    // A provisional reservation (in-flight helper, including after `mark_sent`
    // before the post-lock re-sample commits) is NOT cached, so releasing or
    // turning it into a focus restart leaves the ask reachable by the same host.
    let (mut prov_approver, prov_spawned) = recording(since);
    let target_ask = ask_id("0000000000000040");
    claim(
        &state,
        AutoApproveClaim {
            ask_id: target_ask.clone(),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "sess-cached".into(),
            claimed_at: due + Duration::from_secs(20),
            keys_sent: false,
            provisional: true,
        },
    )
    .expect("provisional claim");
    assert!(crate::store::auto_approve::mark_sent(&state, &target_ask).expect("mark_sent"));
    prov_approver.run(&snapshot, &state, &runtime, due + Duration::from_secs(20));
    assert_eq!(take(&prov_spawned), []);

    let restarted_at = due + Duration::from_secs(21);
    assert!(
        crate::store::auto_approve::release(&state, &target_ask, Some(restarted_at))
            .expect("release with restart")
    );
    // Past the 5s throttle, the helper-recorded restart floor suppresses respawn for 5m.
    prov_approver.run(
        &snapshot,
        &state,
        &runtime,
        restarted_at + Duration::from_secs(6),
    );
    assert_eq!(
        take(&prov_spawned),
        [],
        "helper-recorded restart floor must suppress 5s respawn loop"
    );
    prov_approver.run(
        &snapshot,
        &state,
        &runtime,
        restarted_at + AUTO_APPROVE_DELAY - Duration::from_secs(1),
    );
    assert_eq!(take(&prov_spawned), [], "1s before restart + 5m must wait");
    // At restarted_at + 5m, the SAME host reaches the ask again (not stranded).
    prov_approver.run(
        &snapshot,
        &state,
        &runtime,
        restarted_at + AUTO_APPROVE_DELAY,
    );
    assert_eq!(
        take(&prov_spawned),
        [target_ask],
        "post-mark_sent focus restart must remain reachable by the same host after 5m"
    );
}
