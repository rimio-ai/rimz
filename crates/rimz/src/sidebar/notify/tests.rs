use std::time::{Duration, Instant};

use jiff::Timestamp;

use super::*;
use crate::agents::{AgentState, AskKind, OpenAsk};
use crate::ids::{AskId, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::sidebar::unread::{OpenedUnread, opened_unread};

fn workspace() -> WorkspaceId {
    WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-notify"))
}

fn prefs() -> NotificationsPrefs {
    NotificationsPrefs {
        coalesce_ms: 0,
        ..NotificationsPrefs::default()
    }
}

#[test]
fn self_raised_attention_opens_after_a_receipt_during_its_armed_turn() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::sidebar::read_marks::ReadMarks;
    use crate::sidebar::unread::UnreadEpisodes;
    let opened_at = Timestamp::now();
    let raised_at = opened_at - Duration::from_secs(2);
    let receipt_at = opened_at - Duration::from_secs(1);
    let mut raised = agent("raised", AgentStatus::Success, false);
    raised.last_activity = raised_at;
    raised.raised_ask = Some(RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at,
        basis_at: raised_at,
        opened_at: Some(opened_at),
        raised_by: None,
        text: Some("Ship it?".into()),
        brief: None,
    });
    let mut snapshot = snapshot(vec![raised]);
    snapshot.panes_produced_at_ms = Some(opened_at.as_millisecond() as u64);
    let mut episodes = UnreadEpisodes::default();
    let marks = ReadMarks::from_entries([("raised".into(), receipt_at.as_millisecond())]);
    let opened = episodes.reconcile(&mut snapshot, &marks, false).opened;
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].episode_ms, opened_at.as_millisecond());
}

#[test]
fn a_refused_wake_opens_no_unread_episode_and_notifies_nobody() {
    use crate::sidebar::read_marks::ReadMarks;
    use crate::sidebar::unread::UnreadEpisodes;
    for status in [AgentStatus::Idle, AgentStatus::Success] {
        let mut resting = agent("resting", status, false);
        resting.hibernation = Some(crate::agents::state::Hibernation {
            since: resting.last_activity,
            reclaimed_bytes: 0,
            wake_error: None,
            next_wake_at: None,
        });
        let read = ReadMarks::from_entries([(
            "resting".into(),
            (resting.last_activity + Duration::from_secs(1)).as_millisecond(),
        )]);
        let mut episodes = UnreadEpisodes::default();
        let mut notifications = NotificationState::default();
        let mut observe = |state: &AgentState, now_ms: u64| {
            let mut snapshot = snapshot(vec![state.clone()]);
            let opened = episodes.reconcile(&mut snapshot, &read, false).opened;
            let sent = notifications.evaluate(&snapshot, &opened, &prefs(), now_ms);
            let row = &snapshot.worktree_groups[0].rows[0];
            (
                opened.len(),
                sent.len(),
                row.unread,
                row.as_agent().unwrap().wake_error.clone(),
            )
        };
        assert_eq!(observe(&resting, 1_000_000), (0, 0, false, None));
        resting.hibernation.as_mut().unwrap().wake_error = Some("login expired".to_owned());
        assert_eq!(
            observe(&resting, 2_000_000),
            (0, 0, false, Some("login expired".to_owned())),
            "{status:?}"
        );
    }
}

#[test]
fn deferred_raised_attention_notifies_after_a_read_before_clean_rest() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::sidebar::read_marks::ReadMarks;
    use crate::sidebar::unread::UnreadEpisodes;
    let at = Timestamp::from_second(1_000).unwrap();
    let raised_at = at - Duration::from_secs(3);
    let receipt_at = at - Duration::from_secs(2);
    for (status, phase) in [
        (AgentStatus::Running, crate::agents::TurnPhase::Reasoning),
        (AgentStatus::Failed, crate::agents::TurnPhase::Idle),
        (AgentStatus::Paused, crate::agents::TurnPhase::Idle),
        (AgentStatus::Sleeping, crate::agents::TurnPhase::Idle),
        (AgentStatus::Success, crate::agents::TurnPhase::Parked),
    ] {
        let mut raised = agent("raised", status, false);
        raised.phase = phase;
        raised.last_activity = raised_at - Duration::from_secs(1);
        raised.turn_started_at = Some(raised.last_activity);
        raised.turn_ended_at = Some(raised.last_activity);
        raised.raised_ask = Some(RaisedAsk {
            ask_id: AskId::new(),
            state: RaisedAskState::Open,
            raised_at,
            basis_at: raised_at,
            opened_at: Some(raised_at),
            raised_by: None,
            text: Some("Ship it?".into()),
            brief: None,
        });
        let build = |raised: AgentState| {
            let panes = raised.pane.iter().cloned().collect();
            let mut snapshot = SidebarSnapshot::build_with_agents(workspace(), vec![raised], at)
                .with_live_panes(panes, None);
            snapshot.panes_produced_at_ms = Some(at.as_millisecond() as u64);
            snapshot
        };
        let before = build(raised.clone());
        assert_eq!(
            before
                .worktree_groups
                .iter()
                .map(|group| group.rows.len())
                .sum::<usize>(),
            1
        );
        assert!(
            before
                .worktree_groups
                .iter()
                .flat_map(|group| group.rows.iter())
                .all(|row| row
                    .as_agent()
                    .is_none_or(|card| card.overlay_raised_at.is_none()))
        );
        raised.status = AgentStatus::Success;
        raised.phase = crate::agents::TurnPhase::Idle;
        raised.turn_ended_at = Some(at);
        raised.last_activity = at;
        let mut snapshot = build(raised);
        assert_eq!(
            snapshot.worktree_groups[0].rows[0].status(),
            Some(AgentStatus::Waiting)
        );
        let mut episodes = UnreadEpisodes::default();
        let marks = ReadMarks::from_entries([("raised".into(), receipt_at.as_millisecond())]);
        let opened = episodes.reconcile(&mut snapshot, &marks, false).opened;
        assert_eq!(
            opened.len(),
            1,
            "{status:?}/{phase:?}: a read before rest cannot absorb the question"
        );
        assert_eq!(opened[0].episode_ms, at.as_millisecond());
        let mut notifications = NotificationState::default();
        assert_eq!(
            notifications
                .evaluate(&snapshot, &opened, &prefs(), 1_000_000)
                .len(),
            1
        );
        let opened = episodes.reconcile(&mut snapshot, &marks, false).opened;
        assert!(opened.is_empty());
        assert!(
            notifications
                .evaluate(&snapshot, &opened, &prefs(), 1_000_001)
                .is_empty()
        );
    }
}

#[test]
fn deferred_raised_attention_uses_a_provider_settle_when_no_stop_arrived() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    let at = Timestamp::from_second(1_000).unwrap();
    let raised_at = at - Duration::from_secs(3);
    let mut raised = agent("raised", AgentStatus::Running, false);
    raised.last_activity = raised_at - Duration::from_secs(1);
    raised.turn_ended_at = None;
    raised.raised_ask = Some(RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at,
        basis_at: raised_at,
        opened_at: Some(raised_at),
        raised_by: None,
        text: Some("Ship it?".into()),
        brief: None,
    });
    raised.context = Some(crate::agents::AgentContext {
        settle: Some(crate::agents::context::TurnSettle {
            at,
            outcome: crate::agents::TurnSettleOutcome::Complete,
        }),
        ..Default::default()
    });
    let panes = raised.pane.iter().cloned().collect();
    let snapshot = SidebarSnapshot::build_with_agents(workspace(), vec![raised], at)
        .with_live_panes(panes, None);
    let row = &snapshot.worktree_groups[0].rows[0];
    assert_eq!(row.status(), Some(AgentStatus::Waiting));
    assert_eq!(
        row.as_agent().unwrap().overlay_raised_at,
        Some(at),
        "the display's clean-rest verdict owns the attention clock, not just Stop"
    );
}

fn snapshot(agents: Vec<AgentState>) -> SidebarSnapshot {
    snapshot_with(agents)
}

fn snapshot_with(agents: Vec<AgentState>) -> SidebarSnapshot {
    let panes = agents
        .iter()
        .filter_map(|agent| agent.pane.clone())
        .collect::<Vec<_>>();
    SidebarSnapshot::build_with_agents(workspace(), agents, Timestamp::now())
        .with_live_panes(panes, None)
}

fn evaluate_opened(
    state: &mut NotificationState,
    snapshot: SidebarSnapshot,
    opened_ids: &[&str],
    prefs: &NotificationsPrefs,
    now_ms: u64,
) -> Vec<Notification> {
    evaluate_with_unread(state, snapshot, opened_ids, &[], prefs, now_ms)
}

fn evaluate_with_unread(
    state: &mut NotificationState,
    mut snapshot: SidebarSnapshot,
    opened_ids: &[&str],
    unread_ids: &[&str],
    prefs: &NotificationsPrefs,
    now_ms: u64,
) -> Vec<Notification> {
    mark_unread_rows(&mut snapshot, unread_ids);
    let opened = opened_rows(&mut snapshot, opened_ids);
    state.evaluate(&snapshot, &opened, prefs, now_ms)
}

fn evaluate_no_open(
    state: &mut NotificationState,
    snapshot: SidebarSnapshot,
    prefs: &NotificationsPrefs,
    now_ms: u64,
) -> Vec<Notification> {
    state.evaluate(&snapshot, &[], prefs, now_ms)
}

fn mark_unread_rows(snapshot: &mut SidebarSnapshot, ids: &[&str]) {
    for row in std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
    {
        if ids.iter().any(|id| *id == row.id) {
            row.unread = true;
        }
    }
}

fn opened_rows(snapshot: &mut SidebarSnapshot, ids: &[&str]) -> Vec<OpenedUnread> {
    let mut opened = Vec::new();
    let viewed = snapshot.viewed_panes.clone();
    for row in std::sync::Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| std::sync::Arc::make_mut(&mut group.rows).iter_mut())
    {
        if ids.iter().any(|id| *id == row.id) {
            row.unread = true;
            let mut unread = opened_unread(row, row.last_activity.as_millisecond(), false);
            unread.focused = unread
                .pane_id
                .as_ref()
                .is_some_and(|pane| viewed.contains(pane));
            opened.push(unread);
        }
    }
    opened
}

fn link_snapshot(tier: LinkTier, freshness: SidebarLinkFreshness) -> SidebarSnapshot {
    let mut snapshot = snapshot(Vec::new());
    snapshot.link = Some(SidebarLinkHealth {
        rtt_ms: Some(match tier {
            LinkTier::Good => 42,
            LinkTier::Degraded => 230,
            LinkTier::Bad => 800,
        }),
        miss_pct: match tier {
            LinkTier::Good => 0,
            LinkTier::Degraded => 4,
            LinkTier::Bad => 40,
        },
        tier,
        freshness,
        sampled_at_ms: 1,
    });
    snapshot
}

fn agent(id: &str, status: AgentStatus, _focused: bool) -> AgentState {
    let now = Timestamp::now();
    AgentState {
        status,
        pane: Some(PaneRef {
            pane_id: PaneId::from_parts(MuxName::Tmux, format!("%{id}")),
            session_name: "rimz-test".to_owned(),
            view_id: Some("view-1".to_owned()),
            view_kind: None,
            view_name: None,
            title: None,
            is_floating: false,
            command: Some("claude".to_owned()),
            foreground_cmdline: None,
            spawn_command: None,
            cwd: Some("/tmp/rimz-notify".to_owned()),
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        }),
        ..crate::testkit::agent_state("claude", id, now)
    }
}

fn agent_with_context(
    id: &str,
    status: AgentStatus,
    role: &str,
    worktree_branch: &str,
    task: &str,
) -> AgentState {
    AgentState {
        role: Some(role.to_owned()),
        worktree_branch: Some(worktree_branch.to_owned()),
        task: Some(task.to_owned()),
        ..agent(id, status, false)
    }
}

#[test]
fn raised_notifications_use_the_ask_line_and_id_and_alerts_need_you() {
    use crate::agents::state::{CardAlert, RaisedAsk, RaisedAskState};
    let mut raised = agent("raised", AgentStatus::Success, false);
    let id = AskId::new();
    raised.raised_ask = Some(RaisedAsk {
        ask_id: id.clone(),
        state: RaisedAskState::Open,
        raised_at: Timestamp::now(),
        basis_at: Timestamp::now(),
        opened_at: None,
        raised_by: Some("@lead".into()),
        text: Some("Ready. Which one?".into()),
        brief: None,
    });
    let mut state = NotificationState::default();
    let notifications = evaluate_opened(
        &mut state,
        snapshot(vec![raised.clone()]),
        &["raised"],
        &prefs(),
        100,
    );
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].body, "Which one?");
    assert_eq!(notify_ask_env(&notifications[0]), id.to_string());
    raised.raised_ask.as_mut().unwrap().ask_id = AskId::new();
    raised.raised_ask.as_mut().unwrap().text = Some("Again. Ship now?".into());
    let notifications = evaluate_opened(
        &mut state,
        snapshot(vec![raised]),
        &["raised"],
        &prefs(),
        101,
    );
    assert_eq!(
        notifications.len(),
        1,
        "a new raise is not a duplicate notification"
    );
    assert_eq!(notifications[0].body, "Ship now?");
    // A launched child promoted to its own row notifies its raised ask as a root does.
    let mut child = agent("child", AgentStatus::Success, false);
    child.parent_agent_id = Some("parent-gone".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);
    child.raised_ask = Some(RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at: Timestamp::now(),
        basis_at: Timestamp::now(),
        opened_at: None,
        raised_by: None,
        text: None,
        brief: Some("Ship now?".into()),
    });
    let notifications =
        evaluate_opened(&mut state, snapshot(vec![child]), &["child"], &prefs(), 150);
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].body, "Ship now?");
    let mut alerted = agent("alerted", AgentStatus::Running, false);
    alerted.alert = Some(CardAlert {
        text: "Check this result".into(),
        raised_at: Timestamp::now(),
        raised_by: None,
    });
    let notifications = evaluate_opened(
        &mut state,
        snapshot(vec![alerted]),
        &["alerted"],
        &prefs(),
        200,
    );
    assert_eq!(notifications.len(), 1);
    assert!(notifications[0].title.ends_with("needs you"));
    assert_eq!(notifications[0].body, "Check this result");
}

#[test]
fn a_no_request_alert_over_an_undisplayed_raised_ask_pushes_the_waiting_copy() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    let held = || {
        let mut held = agent("held", AgentStatus::Running, false);
        let opened = held.last_activity - Duration::from_secs(61);
        held.last_activity = opened;
        held.turn_started_at = Some(opened);
        let mut context = crate::agents::AgentContext::new("claude", opened);
        context.agent_version = Some("2.1.300".to_owned());
        held.context = Some(context);
        held
    };
    let plain = evaluate_opened(
        &mut NotificationState::default(),
        snapshot(vec![held()]),
        &["held"],
        &prefs(),
        100,
    );
    let mut raised = held();
    raised.raised_ask = Some(RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at: raised.last_activity,
        basis_at: raised.last_activity,
        opened_at: None,
        raised_by: Some("@lead".into()),
        text: Some("Ready. Which one?".into()),
        brief: None,
    });
    let raised = snapshot(vec![raised]);
    let row = &raised.worktree_groups[0].rows[0];
    assert_eq!(
        (row.status(), row.as_agent().unwrap().ask_detail.as_deref()),
        (Some(AgentStatus::Waiting), None),
        "the running card projects the no-request rung, not the raised ask"
    );
    let notifications = evaluate_opened(
        &mut NotificationState::default(),
        raised,
        &["held"],
        &prefs(),
        100,
    );
    assert_eq!((plain.len(), notifications.len()), (1, 1));
    assert_eq!(notifications[0].body, plain[0].body);
    assert_eq!(notify_ask_env(&notifications[0]), "");
}

#[test]
fn delegated_park_opens_one_unread_episode_and_parent_notification() {
    use crate::sidebar::read_marks::ReadMarks;
    use crate::sidebar::unread::UnreadEpisodes;

    let now = Timestamp::from_second(1_000).unwrap();
    let mut parent = agent("parent", AgentStatus::Running, false);
    parent.name = Some("parent".to_owned());
    parent.name_explicit = true;
    parent.last_activity = now;
    let mut child = agent("child", AgentStatus::Running, false);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.name = Some("child".to_owned());
    child.last_activity = now - jiff::SignedDuration::from_secs(1);
    let mut context = crate::agents::AgentContext::new("claude", now);
    context.turn_error = Some(crate::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: crate::agents::TurnErrorClass::PausedRateLimit,
        at: now,
        label: Some("usage limit reached".to_owned()),
        refill_at: None,
    });
    child.context = Some(context);
    let frame = |children: Vec<AgentState>| {
        let mut snapshot = SidebarSnapshot::build_with_agents(
            workspace(),
            [vec![parent.clone()], children].concat(),
            now,
        )
        .with_live_panes(vec![parent.pane.clone().unwrap()], None);
        snapshot.panes_produced_at_ms = Some(1);
        snapshot
    };
    let marks = ReadMarks::default();
    let mut episodes = UnreadEpisodes::default();
    let mut state = NotificationState::default();
    let prefs = NotificationsPrefs {
        triggers: vec![crate::config::NotificationTrigger::Paused],
        ..prefs()
    };
    let mut first = frame(vec![child.clone()]);
    let opened = episodes.reconcile(&mut first, &marks, false);
    assert_eq!(opened.opened.len(), 1);
    assert_eq!(opened.opened[0].status, AgentStatus::Paused);
    assert_eq!(opened.opened[0].handle, "parent");
    let notifications = state.evaluate(&first, &opened.opened, &prefs, 1);
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].notification_kind, NotificationKind::Paused);
    assert_eq!(notifications[0].agents[0].handle, "parent");
    assert!(
        notifications[0]
            .body
            .ends_with(" is parked on a provider limit.")
    );
    let mut second_child = child.clone();
    second_child.agent_id = "second".into();
    let mut second = frame(vec![child.clone(), second_child]);
    let opened = episodes.reconcile(&mut second, &marks, false);
    assert!(opened.opened.is_empty());
    assert!(
        state
            .evaluate(&second, &opened.opened, &prefs, 2)
            .is_empty()
    );
    child.last_activity = now + jiff::SignedDuration::from_secs(1);
    let mut resumed = frame(vec![child]);
    let outcome = episodes.reconcile(&mut resumed, &marks, false);
    assert!(outcome.opened.is_empty());
    assert!(outcome.cleared.is_empty());
    let row = &resumed.worktree_groups[0].rows[0];
    assert_eq!(row.status(), Some(AgentStatus::Running));
    assert!(row.unread);
}

#[test]
fn delegated_wait_notifies_naming_subagent_and_honors_answering_pane_focus() {
    use crate::sidebar::read_marks::ReadMarks;
    use crate::sidebar::unread::UnreadEpisodes;

    let t0 = Timestamp::from_second(1_000).unwrap();
    let t1 = Timestamp::from_second(1_010).unwrap();
    let t2 = Timestamp::from_second(1_015).unwrap();
    let t3 = Timestamp::from_second(1_020).unwrap();

    let mut parent = agent("parent", AgentStatus::Success, false);
    parent.name = Some("parent".to_owned());
    parent.name_explicit = true;
    parent.last_activity = t0;
    let parent_pane = parent.pane.clone().unwrap();

    let mut scout = agent("scout", AgentStatus::Waiting, false);
    scout.parent_agent_id = Some(parent.agent_id.clone());
    scout.parent_agent_kind = Some(parent.kind.clone());
    scout.launch_depth = Some(1);
    scout.name = Some("scout".to_owned());
    scout.registered_at = Some(t0);
    scout.waiting_since = Some(t1);
    scout.last_activity = t1;
    let child_pane = scout.pane.clone().unwrap();

    let mut ranger = agent("ranger", AgentStatus::Waiting, false);
    ranger.parent_agent_id = Some(parent.agent_id.clone());
    ranger.parent_agent_kind = Some(parent.kind.clone());
    ranger.launch_depth = Some(1);
    ranger.name = Some("ranger".to_owned());
    ranger.registered_at = Some(t1);
    ranger.waiting_since = Some(t1);
    ranger.last_activity = t1;
    let second_pane = ranger.pane.clone().unwrap();

    let frame = |agents: Vec<AgentState>,
                 panes: Vec<crate::pane::PaneRef>,
                 viewed: Vec<PaneId>,
                 now: Timestamp| {
        let mut snapshot = SidebarSnapshot::build_with_agents(workspace(), agents, now)
            .with_live_panes(panes, None);
        snapshot.panes_produced_at_ms = Some(1);
        snapshot.viewed_panes = viewed;
        snapshot
    };

    let marks = ReadMarks::default();
    let mut episodes = UnreadEpisodes::default();
    let mut state = NotificationState::default();
    let prefs = NotificationsPrefs {
        suppress_focused: true,
        debounce_ms: 30_000,
        ..prefs()
    };

    // Parent already has an open unread episode from its own finished turn.
    let mut initial = frame(
        vec![parent.clone()],
        vec![parent_pane.clone()],
        Vec::new(),
        t0,
    );
    let outcome = episodes.reconcile(&mut initial, &marks, false);
    assert_eq!(outcome.opened.len(), 1);
    assert!(
        state
            .evaluate(&initial, &outcome.opened, &prefs, 1_000)
            .is_empty()
    );

    // Child starts waiting while the user is focused on the PARENT pane (not the child pane):
    // must reopen the parent's episode and fire 1 notification naming @scout on the parent pane.
    let mut with_scout = frame(
        vec![parent.clone(), scout.clone(), ranger.clone()],
        vec![parent_pane.clone(), child_pane.clone(), second_pane.clone()],
        vec![parent_pane.pane_id.clone()],
        t1,
    );
    let outcome = episodes.reconcile(&mut with_scout, &marks, false);
    assert_eq!(outcome.opened.len(), 1);
    assert!(!outcome.opened[0].focused);
    assert_eq!(outcome.opened[0].pane_id, Some(parent_pane.pane_id.clone()));
    let notes = state.evaluate(&with_scout, &outcome.opened, &prefs, 10_000);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].notification_kind, NotificationKind::Waiting);
    assert!(notes[0].title.ends_with("needs you"), "{}", notes[0].title);
    assert!(notes[0].body.contains("@scout"), "{}", notes[0].body);
    assert_eq!(notes[0].agents[0].handle, "parent");
    assert_eq!(
        notes[0].agents[0].pane_id,
        Some(parent_pane.pane_id.clone())
    );

    // Repeat frame for same child/same wait: no second episode or notification.
    let mut repeat = frame(
        vec![parent.clone(), scout.clone(), ranger.clone()],
        vec![parent_pane.clone(), child_pane.clone(), second_pane.clone()],
        vec![parent_pane.pane_id.clone()],
        t2,
    );
    let outcome = episodes.reconcile(&mut repeat, &marks, false);
    assert!(outcome.opened.is_empty());

    // First waiting child stops; second waiting child (@ranger) takes the mark within debounce:
    // opens a new episode and fires a new notification naming @ranger.
    scout.status = AgentStatus::Running;
    scout.waiting_since = None;
    scout.last_activity = t2;
    let mut handover = frame(
        vec![parent.clone(), scout.clone(), ranger.clone()],
        vec![parent_pane.clone(), child_pane.clone(), second_pane.clone()],
        vec![parent_pane.pane_id.clone()],
        t2,
    );
    let outcome = episodes.reconcile(&mut handover, &marks, false);
    assert_eq!(outcome.opened.len(), 1);
    let notes = state.evaluate(&handover, &outcome.opened, &prefs, 15_000);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].body.contains("@ranger"), "{}", notes[0].body);

    // Focus suppression when the answering child's pane IS focused.
    let mut fresh_episodes = UnreadEpisodes::default();
    let mut fresh_state = NotificationState::default();
    let mut focused_child = frame(
        vec![parent.clone(), ranger.clone()],
        vec![parent_pane.clone(), second_pane.clone()],
        vec![second_pane.pane_id.clone()],
        t2,
    );
    let outcome = fresh_episodes.reconcile(&mut focused_child, &marks, false);
    assert_eq!(outcome.opened.len(), 1);
    assert!(outcome.opened[0].focused);
    assert!(
        fresh_state
            .evaluate(&focused_child, &outcome.opened, &prefs, 15_000)
            .is_empty(),
        "focusing the waiting child's pane suppresses the notification"
    );

    // A launched child resting on a raised ask notifies through its parent as a wait does.
    let mut asker = agent("asker", AgentStatus::Success, false);
    asker.parent_agent_id = Some(parent.agent_id.clone());
    asker.parent_agent_kind = Some(parent.kind.clone());
    asker.launch_depth = Some(1);
    asker.name = Some("asker".to_owned());
    asker.registered_at = Some(t0);
    asker.last_activity = t1;
    asker.raised_ask = Some(crate::agents::state::RaisedAsk {
        ask_id: AskId::new(),
        state: crate::agents::state::RaisedAskState::Open,
        raised_at: t1,
        basis_at: t1,
        opened_at: Some(t1),
        raised_by: None,
        text: None,
        brief: Some("Ship now?".into()),
    });
    let asker_pane = asker.pane.clone().unwrap();
    let mut ask_episodes = UnreadEpisodes::default();
    let mut ask_state = NotificationState::default();
    let mut asked = frame(
        vec![parent.clone(), asker],
        vec![parent_pane.clone(), asker_pane],
        Vec::new(),
        t1,
    );
    let outcome = ask_episodes.reconcile(&mut asked, &marks, false);
    assert_eq!(outcome.opened.len(), 1);
    let notes = ask_state.evaluate(&asked, &outcome.opened, &prefs, 10_000);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].body.contains("@asker"), "{}", notes[0].body);

    // Refreshed Antigravity NativeWait (settle.at advances on every push): notifies once.
    let mut native_wait_child = agent("agy", AgentStatus::Running, false);
    native_wait_child.parent_agent_id = Some(parent.agent_id.clone());
    native_wait_child.parent_agent_kind = Some(parent.kind.clone());
    native_wait_child.launch_depth = Some(1);
    native_wait_child.name = Some("agy".to_owned());
    native_wait_child.pane = Some(child_pane.clone());
    native_wait_child.registered_at = Some(t0);
    native_wait_child.last_activity = t0;
    let mut ctx = crate::agents::AgentContext::new("antigravity", t1);
    ctx.settle = Some(crate::agents::TurnSettle::new(
        t1,
        crate::agents::TurnSettleOutcome::NativeWait,
    ));
    native_wait_child.context = Some(ctx);

    let mut agy_episodes = UnreadEpisodes::default();
    let mut agy_state = NotificationState::default();
    let mut push1 = frame(
        vec![parent.clone(), native_wait_child.clone()],
        vec![parent_pane.clone(), child_pane.clone()],
        Vec::new(),
        t1,
    );
    let out1 = agy_episodes.reconcile(&mut push1, &marks, false);
    assert_eq!(out1.opened.len(), 1);
    let n1 = agy_state.evaluate(&push1, &out1.opened, &prefs, 10_000);
    assert_eq!(n1.len(), 1);
    assert!(n1[0].body.contains("@agy"), "{}", n1[0].body);

    // Provider refreshes settle.at to t3 while same prompt stands: opens nothing more.
    native_wait_child
        .context
        .as_mut()
        .unwrap()
        .settle
        .as_mut()
        .unwrap()
        .at = t3;
    let mut push2 = frame(
        vec![parent, native_wait_child],
        vec![parent_pane, child_pane],
        Vec::new(),
        t3,
    );
    let out2 = agy_episodes.reconcile(&mut push2, &marks, false);
    assert!(out2.opened.is_empty());
    assert!(
        agy_state
            .evaluate(&push2, &out2.opened, &prefs, 20_000)
            .is_empty()
    );
}

#[test]
fn configured_unread_episode_triggers_fire() {
    let mut state = NotificationState::default();
    let prefs = NotificationsPrefs {
        triggers: vec![crate::config::NotificationTrigger::Failed],
        ..prefs()
    };
    assert!(
        evaluate_no_open(
            &mut state,
            snapshot(vec![agent("a1", AgentStatus::Running, false)]),
            &prefs,
            1,
        )
        .is_empty()
    );

    let waiting = evaluate_opened(
        &mut state,
        snapshot(vec![agent("a1", AgentStatus::Waiting, false)]),
        &["a1"],
        &prefs,
        2,
    );
    assert!(waiting.is_empty(), "waiting is not configured");

    let failed = evaluate_opened(
        &mut state,
        snapshot(vec![agent("a1", AgentStatus::Failed, false)]),
        &["a1"],
        &prefs,
        3,
    );
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].notification_kind, NotificationKind::Failed);
}

#[test]
fn projected_ask_rows_notify_as_waiting() {
    let mut state = NotificationState::default();
    let prefs = prefs();

    let mut agent = agent("a1", AgentStatus::Waiting, false);
    agent.waiting_since = Some(agent.last_activity);
    agent.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Question,
        detail: Some("Choose?".to_owned()),
        native_key: None,
        since: agent.last_activity,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let next = snapshot_with(vec![agent]);
    assert_eq!(
        next.worktree_groups[0].rows[0].status(),
        Some(AgentStatus::Waiting),
        "the row carries the displayed status the sidebar paints",
    );

    let out = evaluate_opened(&mut state, next, &["a1"], &prefs, 100);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].notification_kind, NotificationKind::Waiting);
    assert_eq!(out[0].agents[0].agent_id, AgentSessionId::from("a1"));
    assert_eq!(
        out[0].agents[0].ask_id.as_ref().map(AskId::as_str),
        Some("ask_0123456789abcdef")
    );
}

#[test]
fn same_agent_is_debounced_within_window() {
    let mut state = NotificationState::default();
    let prefs = NotificationsPrefs {
        debounce_ms: 1_000,
        ..prefs()
    };
    assert_eq!(
        evaluate_opened(
            &mut state,
            snapshot(vec![agent("a1", AgentStatus::Waiting, false)]),
            &["a1"],
            &prefs,
            100,
        )
        .len(),
        1
    );
    evaluate_no_open(
        &mut state,
        snapshot(vec![agent("a1", AgentStatus::Running, false)]),
        &prefs,
        200,
    );

    let debounced = evaluate_opened(
        &mut state,
        snapshot(vec![agent("a1", AgentStatus::Waiting, false)]),
        &["a1"],
        &prefs,
        500,
    );
    assert!(debounced.is_empty());
}

#[test]
fn focused_agent_is_suppressed() {
    let mut state = NotificationState::default();
    let focused = agent("a1", AgentStatus::Waiting, true);
    let pane_id = focused.pane.as_ref().expect("agent pane").pane_id.clone();
    let mut snapshot = snapshot(vec![focused]);
    snapshot.focused_pane = Some(pane_id.clone());
    snapshot.viewed_panes = vec![pane_id];

    let out = evaluate_opened(&mut state, snapshot, &["a1"], &prefs(), 100);
    assert!(out.is_empty());
}

#[test]
fn global_title_body_templates_reskin_agent_notifications() {
    let mut state = NotificationState::default();
    let prefs = NotificationsPrefs {
        title: Some("RimZ: {{agent}} {{status}} in {{worktree}}".to_owned()),
        body: Some("{{handle}}: {{task}} ({{count}})".to_owned()),
        ..prefs()
    };

    let out = evaluate_opened(
        &mut state,
        snapshot(vec![agent_with_context(
            "a1",
            AgentStatus::Waiting,
            "planner",
            "feat/ntfy",
            "wire ntfy",
        )]),
        &["a1"],
        &prefs,
        100,
    );

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "RimZ: planner waiting in feat/ntfy");
    assert_eq!(out[0].body, "planner: wire ntfy (1)");
    assert_eq!(out[0].agents[0].worktree.as_deref(), Some("feat/ntfy"));
    assert_eq!(out[0].agents[0].task.as_deref(), Some("wire ntfy"));
    assert_eq!(out[0].agents[0].handle, "planner");
}

#[test]
fn default_title_body_stay_when_templates_are_unset() {
    let mut state = NotificationState::default();

    let out = evaluate_opened(
        &mut state,
        snapshot(vec![agent("a1", AgentStatus::Failed, false)]),
        &["a1"],
        &prefs(),
        100,
    );

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "RimZ: claude a1 failed");
    assert_eq!(out[0].body, "claude a1 needs a look.");
}

#[test]
fn burst_coalesces_after_window() {
    let mut state = NotificationState::default();
    let prefs = NotificationsPrefs {
        coalesce_ms: 1_000,
        ..NotificationsPrefs::default()
    };
    assert!(
        evaluate_opened(
            &mut state,
            snapshot(vec![
                agent("a1", AgentStatus::Waiting, false),
                agent("a2", AgentStatus::Running, false),
            ]),
            &["a1"],
            &prefs,
            100,
        )
        .is_empty(),
        "the first edge waits for the coalesce window"
    );
    assert_eq!(state.next_due_ms(&prefs), Some(1_100));
    assert!(
        evaluate_with_unread(
            &mut state,
            snapshot(vec![
                agent("a1", AgentStatus::Waiting, false),
                agent("a2", AgentStatus::Failed, false),
            ]),
            &["a2"],
            &["a1"],
            &prefs,
            500,
        )
        .is_empty(),
        "the second edge joins the same burst"
    );

    let out = evaluate_with_unread(
        &mut state,
        snapshot(vec![
            agent("a1", AgentStatus::Waiting, false),
            agent("a2", AgentStatus::Failed, false),
        ]),
        &[],
        &["a1", "a2"],
        &prefs,
        1_100,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].notification_kind, NotificationKind::Coalesced);
    assert_eq!(out[0].agents.len(), 2);
    assert_eq!(state.next_due_ms(&prefs), None);
}

#[test]
fn notified_agents_are_pruned_when_they_disappear() {
    let mut state = NotificationState::default();

    let out = evaluate_opened(
        &mut state,
        snapshot(vec![agent("a1", AgentStatus::Waiting, false)]),
        &["a1"],
        &prefs(),
        100,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(state.last_notified_at_ms.len(), 1);

    evaluate_no_open(&mut state, snapshot(Vec::new()), &prefs(), 200);
    assert!(state.last_notified_at_ms.is_empty());
}

#[test]
fn link_degraded_opens_diagnostic_after_hysteresis() {
    let mut state = LinkNotificationState::default();
    state.evaluate(
        &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Fresh),
        0,
    );

    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Fresh),
                9_999,
            )
            .is_none(),
        "degraded must hold for the full window"
    );
    let alert = state.evaluate(
        &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Fresh),
        10_000,
    );

    assert_eq!(
        alert,
        Some(LinkAlert {
            tier: LinkTier::Degraded,
            rtt_ms: Some(230),
            miss_pct: 4,
            since_ms: 0,
            recovered_after_ms: None,
        })
    );
}

#[test]
fn stale_link_stats_pause_hysteresis() {
    // Degraded direction: a stale span pauses the degrade hold, and the stale
    // span is not counted toward it.
    let mut state = LinkNotificationState::default();
    state.evaluate(
        &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Fresh),
        0,
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Stale),
                9_000,
            )
            .is_none()
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Fresh),
                20_000,
            )
            .is_none(),
        "the stale span is not counted toward the hold"
    );

    let alert = state.evaluate(
        &link_snapshot(LinkTier::Degraded, SidebarLinkFreshness::Fresh),
        21_000,
    );
    assert_eq!(
        alert,
        Some(LinkAlert {
            tier: LinkTier::Degraded,
            rtt_ms: Some(230),
            miss_pct: 4,
            since_ms: 11_000,
            recovered_after_ms: None,
        })
    );

    // Recovery direction: from an active degraded episode the first good sample
    // starts the recovery clock, a stale span pauses it, and the stale span is
    // not counted toward recovery either.
    let mut state = LinkNotificationState::default();
    state.evaluate(
        &link_snapshot(LinkTier::Bad, SidebarLinkFreshness::Fresh),
        0,
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Bad, SidebarLinkFreshness::Fresh),
                10_000,
            )
            .is_some(),
        "the link first enters an active degraded episode"
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Fresh),
                10_000,
            )
            .is_none(),
        "the first good sample starts the recovery clock"
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Stale),
                39_000,
            )
            .is_none()
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Fresh),
                50_000,
            )
            .is_none(),
        "the stale span is not counted toward recovery"
    );

    let alert = state.evaluate(
        &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Fresh),
        51_000,
    );
    assert_eq!(
        alert,
        Some(LinkAlert {
            tier: LinkTier::Good,
            rtt_ms: Some(42),
            miss_pct: 0,
            since_ms: 11_000,
            recovered_after_ms: Some(40_000),
        })
    );
}

#[test]
fn link_recovery_closes_diagnostic_after_good_hysteresis() {
    let mut state = LinkNotificationState::default();
    state.evaluate(
        &link_snapshot(LinkTier::Bad, SidebarLinkFreshness::Fresh),
        0,
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Bad, SidebarLinkFreshness::Fresh),
                10_000,
            )
            .is_some(),
        "the link first enters an active degraded episode"
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Fresh),
                10_000,
            )
            .is_none(),
        "the first good sample starts the recovery clock"
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Fresh),
                39_999,
            )
            .is_none(),
        "good health must hold before recovery"
    );
    let alert = state.evaluate(
        &link_snapshot(LinkTier::Good, SidebarLinkFreshness::Fresh),
        40_000,
    );

    assert_eq!(
        alert,
        Some(LinkAlert {
            tier: LinkTier::Good,
            rtt_ms: Some(42),
            miss_pct: 0,
            since_ms: 0,
            recovered_after_ms: Some(40_000),
        })
    );
}

#[test]
fn disappearing_active_link_closes_diagnostic_episode() {
    let mut state = LinkNotificationState::default();
    state.evaluate(
        &link_snapshot(LinkTier::Bad, SidebarLinkFreshness::Fresh),
        0,
    );
    assert!(
        state
            .evaluate(
                &link_snapshot(LinkTier::Bad, SidebarLinkFreshness::Fresh),
                10_000,
            )
            .is_some(),
        "the link first enters an active degraded episode"
    );

    let alert = state.evaluate(&snapshot(Vec::new()), 15_000);

    assert_eq!(
        alert,
        Some(LinkAlert {
            tier: LinkTier::Good,
            rtt_ms: None,
            miss_pct: 0,
            since_ms: 0,
            recovered_after_ms: Some(15_000),
        })
    );
    assert!(
        state.evaluate(&snapshot(Vec::new()), 16_000).is_none(),
        "the expiry close is emitted once"
    );
}

#[test]
fn command_spawn_receives_notification_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("env.txt");
    let command = format!(
        "printf '%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n' \"$RIMZ_NOTIFY_TITLE\" \"$RIMZ_NOTIFY_BODY\" \"$RIMZ_NOTIFY_AGENT\" \"$RIMZ_NOTIFY_KIND\" \"${{RIMZ_NOTIFY_UNREAD-unset}}\" \"$RIMZ_NOTIFY_PANE\" \"$RIMZ_NOTIFY_ROOT\" \"$RIMZ_NOTIFY_ASK\" > {}",
        sh_quote(&out)
    );
    let notification = Notification {
        agents: vec![NotificationAgent {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("sess-1"),
            label: "claude sess-1".to_owned(),
            handle: "claude sess-1".to_owned(),
            worktree: None,
            task: None,
            pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%9")),
            root: Some("/repo".to_owned()),
            ask_id: Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap()),
            new_status: Some(AgentStatus::Waiting),
        }],
        notification_kind: NotificationKind::Waiting,
        title: "RimZ: claude needs you".to_owned(),
        body: "claude sess-1 is waiting for input.".to_owned(),
        unread_count: None,
    };

    let prefs = NotificationsPrefs {
        command: Some(command),
        ..NotificationsPrefs::default()
    };
    assert_eq!(spawn_notify_handlers(&prefs, &notification), 1);

    let expected = "RimZ: claude needs you\nclaude sess-1 is waiting for input.\nclaude sess-1\nwaiting\nunset\ntmux:%9\n/repo\nask_0123456789abcdef\n";
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut text = String::new();
    while Instant::now() < deadline {
        if let Ok(current) = std::fs::read_to_string(&out) {
            text = current;
            if text == expected {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if text.is_empty() {
        text = std::fs::read_to_string(&out).expect("command wrote env file");
    }
    assert_eq!(text, expected);
}

#[test]
fn disabled_notifications_spawn_no_loop_disabled_handlers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("disabled.txt");
    let prefs = NotificationsPrefs {
        enabled: false,
        handler: vec![crate::config::NotifyHandler {
            command: format!("printf fired > {}", sh_quote(&out)),
            when: crate::config::NotifyCondition {
                kind: vec![NotificationKind::LoopDisabled],
                ..crate::config::NotifyCondition::default()
            },
            ..crate::config::NotifyHandler::default()
        }],
        ..NotificationsPrefs::default()
    };
    let notification = Notification {
        agents: Vec::new(),
        notification_kind: NotificationKind::LoopDisabled,
        title: "RimZ: loop disabled".to_owned(),
        body: "Three failed fires.".to_owned(),
        unread_count: None,
    };

    assert_eq!(spawn_notify_handlers(&prefs, &notification), 0);
    assert!(!out.exists());
}

#[test]
fn handlers_spawn_only_matching_conditions_and_shell_quote_templates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("matched.txt");
    let miss = dir.path().join("miss.txt");
    let prefs = NotificationsPrefs {
        handler: vec![
            crate::config::NotifyHandler {
                command: format!("printf nope > {}", sh_quote(&miss)),
                when: crate::config::NotifyCondition {
                    kind: vec![NotificationKind::Failed],
                    ..crate::config::NotifyCondition::default()
                },
                ..crate::config::NotifyHandler::default()
            },
            crate::config::NotifyHandler {
                command: format!(
                    "printf '%s\\n%s\\n%s\\n' {{{{agent}}}} {{{{handle}}}} {{{{task}}}} > {}",
                    sh_quote(&out)
                ),
                when: crate::config::NotifyCondition {
                    kind: vec![NotificationKind::Waiting],
                    worktree: vec!["feat/*".to_owned()],
                    handle: vec!["@planner".to_owned()],
                },
                ..crate::config::NotifyHandler::default()
            },
        ],
        ..NotificationsPrefs::default()
    };
    let notification = Notification {
        agents: vec![NotificationAgent {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("sess-1"),
            label: "danger task".to_owned(),
            handle: "planner".to_owned(),
            worktree: Some("feat/ntfy".to_owned()),
            task: Some("\"; rm -rf /".to_owned()),
            pane_id: None,
            root: None,
            ask_id: None,
            new_status: Some(AgentStatus::Waiting),
        }],
        notification_kind: NotificationKind::Waiting,
        title: "RimZ: danger".to_owned(),
        body: "body".to_owned(),
        unread_count: None,
    };

    assert_eq!(spawn_notify_handlers(&prefs, &notification), 1);
    assert_eq!(wait_for_text(&out), "planner\nplanner\n\"; rm -rf /\n");
    assert!(!miss.exists());
}

#[test]
fn command_spawn_receives_unread_env_for_reminders() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("env.txt");
    let command = format!(
        "printf '%s\\n%s\\n%s\\n%s\\n%s\\n' \"$RIMZ_NOTIFY_TITLE\" \"$RIMZ_NOTIFY_BODY\" \"$RIMZ_NOTIFY_AGENT\" \"$RIMZ_NOTIFY_KIND\" \"$RIMZ_NOTIFY_UNREAD\" > {}",
        sh_quote(&out)
    );
    let notification = Notification {
        agents: Vec::new(),
        notification_kind: NotificationKind::Reminder,
        title: "RimZ: 2 unread need you".to_owned(),
        body: "2 unread rows still need you.".to_owned(),
        unread_count: Some(2),
    };

    let prefs = NotificationsPrefs {
        command: Some(command),
        ..NotificationsPrefs::default()
    };
    assert_eq!(spawn_notify_handlers(&prefs, &notification), 1);

    let expected = "RimZ: 2 unread need you\n2 unread rows still need you.\n\nreminder\n2\n";
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut text = String::new();
    while Instant::now() < deadline {
        if let Ok(current) = std::fs::read_to_string(&out) {
            text = current;
            if text == expected {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if text.is_empty() {
        text = std::fs::read_to_string(&out).expect("command wrote env file");
    }
    assert_eq!(text, expected);
}

#[test]
fn raised_ask_after_left_model_delegated_park_reports_raised_needs_you_and_base_notify() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::agents::{
        AgentContext, AgentTurnError, AskKind, ParkDemotion, ProviderCapacity, TurnErrorClass,
    };
    use crate::sidebar::read_marks::ReadMarks;
    use crate::sidebar::unread::UnreadEpisodes;
    use crate::store::snapshot::{NeedsYouAsk, WaitClock, needs_you};

    let t0 = Timestamp::from_second(1_000).unwrap();
    let t1 = Timestamp::from_second(1_010).unwrap();
    let now = Timestamp::from_second(1_020).unwrap();

    let mut parent = agent("parent", AgentStatus::Success, false);
    parent.name = Some("parent".to_owned());
    parent.name_explicit = true;
    parent.last_activity = t0;
    parent.raised_ask = Some(RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at: t1,
        basis_at: t0,
        opened_at: Some(t1),
        raised_by: None,
        text: Some("Which option?".into()),
        brief: None,
    });
    let parent_pane = parent.pane.clone().unwrap();

    let mut child = agent("child", AgentStatus::Running, false);
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.name = Some("child".to_owned());
    child.registered_at = Some(t0);
    child.last_activity = t0;
    child.model = Some("model-b".to_owned());
    let mut ctx = AgentContext::new("claude", t1);
    ctx.turn_error = Some(AgentTurnError {
        model: Some("model-a".to_owned()),
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: t1,
        label: Some("rate limit on model-a".to_owned()),
        refill_at: None,
    });
    child.context = Some(ctx);
    let child_pane = child.pane.clone().unwrap();

    let capacities = BTreeMap::from([(
        child.login_key(),
        ProviderCapacity::default().with_refusal("model-a", t1, "model-a refused"),
    )]);
    let demotion = ParkDemotion::new(&capacities, Default::default(), now);
    assert!(demotion.left_model(&child, now));

    let mut snap = SidebarSnapshot::build_with_agents(workspace(), vec![parent, child], now)
        .with_live_panes_and_provider_capacities(vec![parent_pane, child_pane], None, &capacities);
    snap.panes_produced_at_ms = Some(now.as_millisecond() as u64);

    let parent_row = snap
        .rows()
        .find(|row| row.id == "parent")
        .expect("parent row");
    let parent_card = parent_row.as_agent().expect("parent card");
    assert_eq!(parent_card.status, AgentStatus::Waiting);
    assert_eq!(parent_card.overlay_raised_at, Some(t1));
    assert_eq!(parent_card.ask_detail.as_deref(), Some("Which option?"));
    assert_eq!(
        parent_card.turn_error_label.as_deref(),
        Some("@child: rate limit on model-a")
    );

    let parent_state = find_agent(
        &snap.agents,
        &AgentKind::new_unchecked("claude"),
        &AgentSessionId::from("parent"),
    )
    .expect("parent state");
    let attention =
        needs_you(parent_state, Some(parent_row), None, &demotion, now).expect("parent needs you");
    assert_eq!(attention.status, AgentStatus::Waiting);
    assert_eq!(attention.reason.as_deref(), Some("Which option?"));
    assert_eq!(attention.since, t1);
    assert_eq!(attention.clock, WaitClock::Raised);
    assert_eq!(attention.ask, Some(NeedsYouAsk::Kind(AskKind::Question)));

    let mut episodes = UnreadEpisodes::default();
    let mut notify_state = NotificationState::default();
    let opened = episodes
        .reconcile(&mut snap, &ReadMarks::default(), false)
        .opened;
    assert_eq!(opened.len(), 1);
    let notes = notify_state.evaluate(&snap, &opened, &prefs(), now.as_millisecond() as u64);
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].title,
        format!("RimZ: {} needs you", opened[0].label)
    );
    assert_eq!(
        notes[0].body,
        format!("{} is waiting for input.", opened[0].label)
    );
    assert_eq!(notes[0].agents[0].ask_id, None);
}

fn sh_quote(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn wait_for_text(path: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::read_to_string(path).expect("command wrote file")
}
