use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use rimz::agents::AgentStatus;
use rimz::ids::{Lane, MuxName, PaneId, WorkspaceId};
use rimz::launcher::answer_channel::{LaunchAsk, LaunchRefusal};
use rimz::prompt_history::PromptEntry;
use rimz::store::snapshot::{
    AgentCard, RowCard, SidebarRow, SidebarSnapshot, SidebarWorktreeGroup,
};

use super::super::Mode;
use super::super::actions::TargetActionKind;
use super::super::keys::{KeysData, build_key_entries};
use super::super::launch::{
    ContinueFocusTarget, ContinueReport, ContinueRunKind, ContinueSeatOutcome, ContinueStopKind,
    FoldedHistory, SeatOutcomeKind,
};
use super::super::model::{AskChoice, PaletteState, RefusalOption, room_roster_with_root_at};
use super::super::picker::{FormField, PickerChoice};
use super::super::prompt_editor::PromptHistoryId;
use super::fixtures;

fn pane(id: u32) -> PaneId {
    PaneId::from_parts(MuxName::Tmux, format!("%{id}"))
}

fn live_agent_snapshot(handles: &[(&str, u32, AgentStatus)]) -> SidebarSnapshot {
    let root = PathBuf::from("/workspace/main");
    let lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
    }))
    .expect("fixture trunk lane");
    let mut rows = Vec::new();
    let mut agents = Vec::new();
    for &(handle, id, status) in handles {
        let row = SidebarRow {
            id: format!("agent-{handle}"),
            name: "claude".to_owned(),
            pane: Some(
                serde_json::from_value(serde_json::json!({
                    "pane_id": pane(id),
                    "session_name": "rimz-7552",
                }))
                .expect("pane"),
            ),
            worktree_path: Some(root.display().to_string()),
            checkout: None,
            worktree_branch: Some("main".to_owned()),
            channel: None,
            lane: Some(lane.clone()),
            unread: false,
            inactive: false,
            archived: false,
            attention_score: if status == AgentStatus::Waiting {
                100
            } else {
                0
            },
            attention_at_ms: None,
            last_activity: fixtures::fixture_now(),
            card: RowCard::Agent(
                AgentCard {
                    handle: Some(handle.to_owned()),
                    description: Some(format!("work on {handle}")),
                    status,
                    ..Default::default()
                }
                .into(),
            ),
        };
        let mut agent = rimz::testkit::agent_state(
            "claude",
            &format!("agent-{handle}"),
            fixtures::fixture_now(),
        );
        agent.pane = row.pane.clone();
        agent.name = Some(handle.to_owned());
        agent.status = status;
        rimz::testkit::set_trunk(&mut agent);
        rows.push(row);
        agents.push(agent);
    }
    let group: SidebarWorktreeGroup = serde_json::from_value(serde_json::json!({
        "key": "root",
        "label": "main",
        "kind": "worktree",
        "branch": "main",
        "root_lane": true,
        "rows": rows,
        "status_counts": [],
    }))
    .expect("root group");
    let mut snap = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        agents,
        fixtures::fixture_now(),
    )
    .with_project_root(Some(root.clone()))
    .with_worktree_roots(vec![root], BTreeMap::new());
    snap.worktree_groups = vec![group].into();
    snap
}

#[test]
fn keys_entry_ids_are_stable_across_filtering_and_distinguish_custom_argv() {
    let custom_toml = r#"
[room]
style = "rimz"
[keys]
keymap = "rimz"
[keys.bind.normal]
"Alt+g" = { run = "rimz status" }
"Alt+h" = { run = "rimz message @coder ping" }
"Alt+j" = { run = "rimz worktree list" }
"#;
    let machine: rimz::config::MachineConfig =
        toml::from_str(custom_toml).expect("custom keymap config");
    let data = KeysData::from_machine(&machine);
    let unfiltered = build_key_entries("", &data, MuxName::Tmux, true, "rimz-7552", None);
    let mut seen = HashSet::new();
    let mut by_key: HashMap<(String, String, String, String), String> = HashMap::new();
    for entry in &unfiltered {
        assert!(
            seen.insert(entry.id.clone()),
            "duplicate Keys entry id: {}",
            entry.id
        );
        let row = entry.key_row.as_deref().expect("key row");
        by_key.insert(
            (
                row.mode_label.clone(),
                row.chord_display.clone(),
                row.action_id.clone(),
                row.details_runs.clone(),
            ),
            entry.id.clone(),
        );
    }
    assert!(
        unfiltered.iter().any(|e| e.id == "key:reload"),
        "reload row must keep fixed id key:reload"
    );

    for query in ["custom", "reload", "split", "status", "message", "sidebar"] {
        let filtered = build_key_entries(query, &data, MuxName::Tmux, true, "rimz-7552", None);
        assert!(
            !filtered.is_empty(),
            "expected matches for Keys filter {query:?}"
        );
        for entry in &filtered {
            let row = entry.key_row.as_deref().expect("key row");
            let key = (
                row.mode_label.clone(),
                row.chord_display.clone(),
                row.action_id.clone(),
                row.details_runs.clone(),
            );
            let expected = by_key.get(&key).expect("filtered row exists in unfiltered");
            assert_eq!(
                &entry.id, expected,
                "Keys row id drifted under filter {query:?}"
            );
        }
    }
}

#[test]
fn new_where_picker_keeps_selected_choice_across_room_refresh() {
    let mut state = super::picker_test_state(Some(pane(2)), FoldedHistory::default());
    loop {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        if state
            .field
            .as_ref()
            .is_some_and(|f| f.kind == FormField::Where)
        {
            break;
        }
    }
    let entries = state.entries();
    let (_, picker_before) = state.resolve_new_draft_and_picker(&entries);
    let picker_before = picker_before.expect("where picker view");
    let target_choice = PickerChoice::WhereTree("alpha-clean".to_owned());
    let target_idx = picker_before
        .choices
        .iter()
        .position(|c| *c == target_choice)
        .expect("alpha-clean in where picker");
    let cur_idx = picker_before.selected.unwrap_or(0);
    let steps = target_idx as isize - cur_idx as isize;
    for _ in 0..steps.unsigned_abs() {
        let code = if steps > 0 {
            KeyCode::Down
        } else {
            KeyCode::Up
        };
        state.handle_key(code, KeyModifiers::NONE, 10);
    }

    let entries = state.entries();
    let (_, picker_selected) = state.resolve_new_draft_and_picker(&entries);
    let picker_selected = picker_selected.expect("where picker");
    let idx_before = picker_selected.selected.expect("selected index");
    assert_eq!(picker_selected.selected_choice(), Some(&target_choice));

    let mut snap = live_agent_snapshot(&[("level-kernel", 2, AgentStatus::Running)]);
    let mut groups = (*snap.worktree_groups).clone();
    for (wt, handle, pane_num) in [
        ("engine-dedup", "a-one", 3),
        ("account-facts", "b-one", 5),
        ("zeta-clean", "z-live", 9),
    ] {
        let wt_path = PathBuf::from(format!("/workspace/worktrees/{wt}"));
        let wt_lane: Lane = serde_json::from_value(serde_json::json!({
            "home": "worktree",
            "path": wt_path.display().to_string(),
        }))
        .expect("wt lane");
        let agent_row = SidebarRow {
            id: format!("agent-{handle}"),
            name: "claude".to_owned(),
            pane: Some(
                serde_json::from_value(serde_json::json!({
                    "pane_id": pane(pane_num),
                    "session_name": "rimz-7552",
                }))
                .expect("pane"),
            ),
            worktree_path: Some(wt_path.display().to_string()),
            checkout: None,
            worktree_branch: Some(wt.to_owned()),
            channel: None,
            lane: Some(wt_lane),
            unread: false,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity: fixtures::fixture_now(),
            card: RowCard::Agent(
                AgentCard {
                    handle: Some(handle.to_owned()),
                    status: AgentStatus::Running,
                    ..Default::default()
                }
                .into(),
            ),
        };
        let wt_group: SidebarWorktreeGroup = serde_json::from_value(serde_json::json!({
            "key": wt,
            "label": wt,
            "kind": "worktree",
            "branch": wt,
            "rows": [agent_row],
            "status_counts": [],
        }))
        .expect("wt group");
        groups.push(wt_group);
    }
    snap.worktree_groups = groups.into();
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), fixtures::fixture_now()),
        true,
        fixtures::fixture_now(),
    );

    let entries = state.entries();
    let (_, picker_after) = state.resolve_new_draft_and_picker(&entries);
    let picker_after = picker_after.expect("where picker");
    assert_eq!(
        picker_after.selected_choice(),
        Some(&target_choice),
        "where picker highlight must stay on alpha-clean after zeta-clean becomes active above it"
    );
    assert_ne!(
        picker_after.selected,
        Some(idx_before),
        "test must shift alpha-clean's index to verify value-based selection"
    );
}

#[test]
fn command_agent_picker_keeps_selected_option_across_room_refresh() {
    let initial_snap = live_agent_snapshot(&[
        ("alpha", 1, AgentStatus::Running),
        ("beta", 2, AgentStatus::Running),
    ]);
    let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "rimz-7552");
    state.ensure_commands_loaded(fixtures::fixture_now());
    state.refresh_room_at(
        room_roster_with_root_at(
            &initial_snap,
            initial_snap.project_root.as_deref(),
            fixtures::fixture_now(),
        ),
        true,
        fixtures::fixture_now(),
    );
    state.set_query(">agents show ".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(state.command_field().is_some());

    let entries = state.entries();
    let picker_before = state
        .resolve_command_view(&entries)
        .2
        .expect("agent picker");
    let beta_idx = picker_before
        .rows
        .iter()
        .position(|opt| opt.label == "@beta")
        .expect("@beta in picker");
    let steps = beta_idx as isize - picker_before.selected as isize;
    for _ in 0..steps.unsigned_abs() {
        let code = if steps > 0 {
            KeyCode::Down
        } else {
            KeyCode::Up
        };
        state.handle_key(code, KeyModifiers::NONE, 10);
    }

    let updated_snap = live_agent_snapshot(&[
        ("urgent", 3, AgentStatus::Waiting),
        ("alpha", 1, AgentStatus::Running),
        ("beta", 2, AgentStatus::Running),
    ]);
    state.refresh_room_at(
        room_roster_with_root_at(
            &updated_snap,
            updated_snap.project_root.as_deref(),
            fixtures::fixture_now(),
        ),
        true,
        fixtures::fixture_now(),
    );

    let entries = state.entries();
    let picker_after = state
        .resolve_command_view(&entries)
        .2
        .expect("agent picker");
    assert_eq!(
        picker_after.selected_row().map(|opt| opt.label.as_str()),
        Some("@beta"),
        "command agent picker highlight must stay on @beta when a waiting agent arrives above it"
    );
}

#[test]
fn sub_picker_and_takeover_identities_select_by_semantic_value() {
    let snap = live_agent_snapshot(&[("alpha", 1, AgentStatus::Running)]);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(2)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), fixtures::fixture_now()),
        true,
        fixtures::fixture_now(),
    );
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let rows = state.card_actions().expect("actions").rows();
    assert!(rows.iter().any(|row| row.kind == TargetActionKind::Stop));
    assert!(
        state
            .card_actions_mut()
            .expect("actions")
            .select_kind(TargetActionKind::Stop)
    );
    assert_eq!(
        state
            .card_actions()
            .and_then(|a| a.selected_action())
            .map(|a| a.kind),
        Some(TargetActionKind::Stop)
    );
    assert!(
        !state
            .card_actions_mut()
            .expect("actions")
            .select_kind(TargetActionKind::Reopen)
    );

    let mut cmd_state = PaletteState::new(Mode::Commands, Some(pane(2)), "rimz-7552");
    cmd_state.ensure_commands_loaded(fixtures::fixture_now());
    cmd_state.set_query(">Theme".to_owned());
    cmd_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let picker = cmd_state.resolve_setting_picker().expect("setting picker");
    let third = picker.rows[2].value.clone();
    cmd_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert!(
        cmd_state
            .setting_picker()
            .expect("picker")
            .selected
            .is_some()
    );
    assert_ne!(
        cmd_state
            .setting_picker()
            .expect("picker")
            .selected
            .as_ref(),
        Some(&third)
    );

    let mut new_state = super::picker_test_state(Some(pane(2)), FoldedHistory::default());
    new_state.set_prompt_history_for_test(vec![
        PromptEntry {
            at: fixtures::fixture_now(),
            text: "first prompt".to_owned(),
            to: "brainstormer".to_owned(),
        },
        PromptEntry {
            at: fixtures::fixture_now(),
            text: "second prompt".to_owned(),
            to: "brainstormer".to_owned(),
        },
    ]);
    new_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    new_state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    new_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        new_state.prompt_history().expect("history").selected,
        Some(PromptHistoryId {
            at: fixtures::fixture_now(),
            text: "second prompt".to_owned(),
        })
    );

    new_state.open_launch_ask(
        LaunchAsk::UnmanagedCheckout {
            name: "wt".to_owned(),
            path: "/workspace/wt".to_owned(),
            text: "launch in unmanaged checkout?".to_owned(),
        },
        &[
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
        ],
    );
    assert_eq!(
        new_state.launch_ask().expect("ask").selected,
        AskChoice::Decline
    );
    assert!(
        new_state
            .launch_ask_mut()
            .expect("ask")
            .select_choice(AskChoice::Accept)
    );
    assert_eq!(
        new_state.launch_ask().expect("ask").selected,
        AskChoice::Accept
    );

    let refusal = LaunchRefusal::WorkInProgress {
        name: "wt".to_owned(),
        facts: vec!["dirty".to_owned()],
        existing: vec![
            "rimz".to_owned(),
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
            "--existing".to_owned(),
        ],
        resume: None,
    };
    let mut refused =
        super::super::model::LaunchRefusedState::from_refusal(refusal, false, None, None);
    let retry = refused.options[1].clone();
    assert!(refused.select_option(&retry));
    assert_eq!(refused.selected_option(), Some(&retry));
    assert!(!refused.select_option(&RefusalOption::Resume {
        label: "absent".to_owned(),
        target: "absent".to_owned(),
        tag: "--resume",
        args: vec![],
    }));

    let report = ContinueReport {
        kind: ContinueRunKind::Continue,
        team: "forge".to_owned(),
        lane: "wt".to_owned(),
        opener_label: "forge".to_owned(),
        stop: ContinueStopKind::Completed,
        seats: vec![
            ContinueSeatOutcome {
                seat: "forge.coder".to_owned(),
                focus_target: ContinueFocusTarget::team_seat("forge", "coder", "wt"),
                kind: SeatOutcomeKind::Resumed,
            },
            ContinueSeatOutcome {
                seat: "forge.scout".to_owned(),
                focus_target: ContinueFocusTarget::team_seat("forge", "scout", "wt"),
                kind: SeatOutcomeKind::WasLive,
            },
        ],
    };
    let second_id = report.seats[1].id();
    let absent_id = super::super::launch::ContinueSeatId {
        seat: "forge.ghost".to_owned(),
        focus_target: ContinueFocusTarget::team_seat("forge", "ghost", "wt"),
    };
    let mut outcome = super::super::model::ContinueOutcomeState::new(report);
    assert!(outcome.select_seat(&second_id));
    assert_eq!(
        outcome.selected_seat().map(|s| s.seat.as_str()),
        Some("forge.scout")
    );
    assert!(!outcome.select_seat(&absent_id));
}
