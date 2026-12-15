use super::*;
use crate::agents::state::{CardAlert, RaisedAsk, RaisedAskState};

fn raised() -> RaisedAsk {
    RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ago(1),
        basis_at: ago(2),
        opened_at: Some(ago(1)),
        text: Some("The implementation is ready. Which option?\nMore context.".into()),
        raised_by: Some("@lead".into()),
        brief: None,
    }
}

#[test]
fn raised_asks_lift_only_clean_rest_without_changing_native_input_ownership() {
    for status in [
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Running,
        AgentStatus::Failed,
        AgentStatus::Paused,
        AgentStatus::Sleeping,
    ] {
        let mut state = agent("claude", "raised", status, 0).worktree("/repo/main");
        state.raised_ask = Some(raised());
        assert!(!state.is_awaiting_input());
        let snapshot = room_with_agent_panes(vec![state]);
        let row = row(&snapshot, "raised");
        let clean = matches!(status, AgentStatus::Idle | AgentStatus::Success);
        assert_eq!(
            row.status(),
            Some(if clean { AgentStatus::Waiting } else { status }),
            "{status:?}"
        );
        if clean {
            assert_eq!(
                row.as_agent().unwrap().ask_detail.as_deref(),
                Some("Which option?")
            );
            assert_eq!(row.attention_status(), Some(AgentStatus::Waiting));
        }
    }
    let mut state = agent("claude", "parked", AgentStatus::Success, 0).worktree("/repo/main");
    state.phase = TurnPhase::Parked;
    state.raised_ask = Some(raised());
    let snapshot = room_with_agent_panes(vec![state]);
    assert_ne!(
        row(&snapshot, "parked").status(),
        Some(AgentStatus::Waiting)
    );
}

#[test]
fn alerts_override_work_and_results_but_native_waiting_wins() {
    for status in [
        AgentStatus::Running,
        AgentStatus::Success,
        AgentStatus::Waiting,
    ] {
        let mut state = agent("claude", "alerted", status, 0).worktree("/repo/main");
        state.raised_ask = Some(raised());
        state.alert = Some(CardAlert {
            text: "Please check the result".into(),
            raised_at: ago(1),
            raised_by: None,
        });
        let snapshot = room_with_agent_panes(vec![state]);
        let row = row(&snapshot, "alerted");
        if status == AgentStatus::Waiting {
            assert_eq!(row.status(), Some(AgentStatus::Waiting));
            assert_ne!(row.turn_error_label(), Some("Please check the result"));
        } else {
            assert_eq!(row.status(), Some(AgentStatus::Failed));
            assert_eq!(row.turn_error_label(), Some("Please check the result"));
        }
    }
}

#[test]
fn native_wait_marker_wins_before_the_alert_overlay_writes_anything() {
    // A permission under automatic review seeds the card `running`, so the
    // row's own native-wait rung, not a held wait, decides it.
    let mut state = agent("codex", "alerted", AgentStatus::Waiting, 0)
        .worktree("/repo/main")
        .active_ago(50)
        .settle(10, TurnSettleOutcome::NativeWait);
    state.mode = Some(crate::agents::PermissionMode::Auto);
    state.open_ask = Some(crate::agents::OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: crate::agents::AskKind::Permission,
        detail: None,
        native_key: None,
        since: ago(50),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    state.alert = Some(CardAlert {
        text: "Please check the result".into(),
        raised_at: ago(1),
        raised_by: None,
    });
    let seed = crate::store::snapshot::AgentCard::from_agent(&state, epoch());
    assert_eq!(
        (seed.status, seed.phase),
        (AgentStatus::Running, TurnPhase::Reasoning)
    );
    let snapshot = room_with_agent_panes(vec![state]);
    let row = row(&snapshot, "alerted");
    assert_eq!(row.status(), Some(AgentStatus::Waiting));
    assert_eq!(row.phase(), TurnPhase::Idle);
    let card = row.as_agent().unwrap();
    assert_eq!(card.turn_error_label, seed.turn_error_label);
    assert_eq!(card.overlay_raised_at, None);
}

#[test]
fn raised_attention_clock_is_the_later_of_the_ask_and_the_rest() {
    // (status, opened_at, raised_at, turn_ended_at, completion marker, expected)
    for (status, opened, raised_at, ended, marker, expected) in [
        (AgentStatus::Idle, Some(20), 10, None, None, 20),
        (AgentStatus::Idle, None, 10, None, None, 10),
        (AgentStatus::Idle, Some(20), 10, Some(5), None, 5),
        (AgentStatus::Idle, Some(20), 10, Some(30), None, 20),
        (AgentStatus::Idle, Some(5), 1, Some(5), None, 5),
        (AgentStatus::Running, Some(20), 10, None, Some(5), 5),
        (AgentStatus::Running, Some(20), 10, Some(8), Some(5), 5),
        (AgentStatus::Running, Some(20), 10, Some(3), Some(5), 3),
    ] {
        let mut state = agent("claude", "raised", status, 0)
            .worktree("/repo/main")
            .active_ago(100);
        if let Some(marker) = marker {
            state = state.settle(marker, TurnSettleOutcome::Complete);
        }
        state.turn_ended_at = ended.map(ago);
        state.raised_ask = Some(RaisedAsk {
            opened_at: opened.map(ago),
            raised_at: ago(raised_at),
            ..raised()
        });
        let snapshot = room_with_agent_panes(vec![state]);
        let row = row(&snapshot, "raised");
        let case = format!("{status:?} opened {opened:?} ended {ended:?} marker {marker:?}");
        assert_eq!(row.status(), Some(AgentStatus::Waiting), "{case}");
        assert_eq!(
            row.as_agent().unwrap().overlay_raised_at,
            Some(ago(expected)),
            "{case}"
        );
    }
}

#[test]
fn an_old_raised_row_stays_actionable_instead_of_sinking() {
    let mut state = agent("claude", "old", AgentStatus::Idle, 0)
        .worktree("/repo/main")
        .active_ago(7200);
    state.raised_ask = Some(raised());
    let snapshot = room_with_agent_panes(vec![state]);
    let row = row(&snapshot, "old");
    assert_eq!(row.attention_status(), Some(AgentStatus::Waiting));
    assert!(!row.inactive && !row.archived);
}

#[test]
fn needs_you_uses_the_displayed_raised_question_and_its_attention_clock() {
    let mut state = agent("claude", "raised", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(100);
    state.description = Some("old task".into());
    state.raised_ask = Some(raised());
    let snapshot = room_with_agent_panes(vec![state.clone()]);
    let row = row(&snapshot, "raised");
    let attention = crate::store::snapshot::needs_you(
        &state,
        Some(row),
        None,
        &Default::default(),
        snapshot.now,
    )
    .unwrap();
    assert_eq!(attention.reason.as_deref(), Some("Which option?"));
    assert_eq!(
        attention.since,
        row.as_agent().unwrap().overlay_raised_at.unwrap()
    );
}

#[test]
fn needs_you_uses_raised_question_and_clock_for_a_rowless_launched_child() {
    let parent = agent("claude", "root", AgentStatus::Idle, 0).worktree("/repo/main");
    let mut child = child_state("root", "child", AgentStatus::Success, 0)
        .worktree("/repo/main")
        .active_ago(100);
    child.launch_depth = Some(1);
    child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child.subagent_description = Some("ask deadline check".into());
    child.description = Some("ask deadline check".into());
    child.turn_ended_at = Some(ago(5));
    child.raised_ask = Some(RaisedAsk {
        text: Some("Hold for user decision?".into()),
        opened_at: Some(ago(20)),
        raised_at: ago(25),
        ..raised()
    });
    let snapshot = room_with_agent_panes(vec![parent, child]);
    let root = row(&snapshot, "root");
    let nested = &root.sub_agents()[0];
    assert_eq!(nested.status, AgentStatus::Waiting);
    let child_state = rollup_agent(&snapshot, "child");
    let attention = crate::store::snapshot::needs_you(
        child_state,
        None,
        Some(nested),
        &Default::default(),
        snapshot.now,
    )
    .expect("waiting launched child needs you");
    assert_eq!(attention.status, AgentStatus::Waiting);
    assert_eq!(attention.reason.as_deref(), Some("Hold for user decision?"));
    assert_eq!(
        attention.since,
        ago(5),
        "clock matches the later of ask open and turn rest"
    );

    let mut no_request_nested = nested.clone();
    no_request_nested.turn_error_label = Some("no request yet".into());
    let no_request_attention = crate::store::snapshot::needs_you(
        child_state,
        None,
        Some(&no_request_nested),
        &Default::default(),
        snapshot.now,
    )
    .expect("no-request child still needs you");
    assert_eq!(
        no_request_attention.reason.as_deref(),
        Some("no request yet"),
        "a nested no-request label still outranks a raised ask"
    );
}

#[test]
fn raised_card_lines_show_the_brief_whole_collapsed_and_capped() {
    for (brief, expected) in [
        (
            "Ship it?  Or wait\n for the review?".to_owned(),
            "Ship it? Or wait for the review?".to_owned(),
        ),
        ("界".repeat(200), "界".repeat(160)),
    ] {
        let mut state = agent("claude", "raised", AgentStatus::Success, 0).worktree("/repo/main");
        state.raised_ask = Some(RaisedAsk {
            brief: Some(brief),
            ..raised()
        });
        let snapshot = room_with_agent_panes(vec![state]);
        assert_eq!(
            row(&snapshot, "raised")
                .as_agent()
                .unwrap()
                .ask_detail
                .as_deref(),
            Some(expected.as_str())
        );
    }
}

#[test]
fn raised_card_lines_use_the_first_nonblank_line_and_cap_unicode_text() {
    for (text, expected) in [
        (
            "\n  Please   review\nMore context.".to_owned(),
            "Please review".to_owned(),
        ),
        ("界".repeat(200), "界".repeat(160)),
    ] {
        let mut state = agent("claude", "raised", AgentStatus::Success, 0).worktree("/repo/main");
        state.raised_ask = Some(RaisedAsk {
            text: Some(text),
            ..raised()
        });
        let snapshot = room_with_agent_panes(vec![state]);
        assert_eq!(
            row(&snapshot, "raised")
                .as_agent()
                .unwrap()
                .ask_detail
                .as_deref(),
            Some(expected.as_str())
        );
    }
}
