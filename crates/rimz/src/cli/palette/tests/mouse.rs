use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType as BackendClearType, WindowSize};
use ratatui::buffer::{Buffer, Cell};
use ratatui::crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::layout::{Position, Size};
use rimz::agents::AgentStatus;
use rimz::config::ThemeConfig;
use rimz::ids::{Lane, MuxName, PaneId, WorkspaceId};
use rimz::launcher::answer_channel::{LaunchAsk, LaunchRefusal};
use rimz::prompt_history::PromptEntry;
use rimz::store::snapshot::{
    AgentCard, RowCard, SidebarRow, SidebarSnapshot, SidebarWorktreeGroup,
};

use super::super::actions::TargetActionKind;
use super::super::keys::{KeysData, build_key_entries};
use super::super::launch::{
    ContinueFocusTarget, ContinueReport, ContinueRunKind, ContinueSeatOutcome, ContinueStopKind,
    FoldedHistory, SeatOutcomeKind,
};
use super::super::model::{AskChoice, PaletteState, RefusalOption, room_roster_with_root_at};
use super::super::mouse::{BreadcrumbTarget, FormRowTarget, HitTarget, RowHitId, WheelZoneKind};
use super::super::picker::{FormField, PickerChoice};
use super::super::prompt_editor::PromptHistoryId;
use super::super::ui::PaletteTheme;
use super::super::{LoopDriver, Mode};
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

fn find_text_cell_on_row(buf: &Buffer, y: u16, needle: &str) -> Option<(u16, u16)> {
    let mut x_for_byte: Vec<(usize, u16)> = Vec::new();
    let mut line = String::new();
    for x in 0..buf.area.width {
        let sym = buf[(x, y)].symbol();
        x_for_byte.push((line.len(), x));
        line.push_str(sym);
    }
    let byte_idx = line.find(needle)?;
    let &(_, col) = x_for_byte.iter().find(|&&(b, _)| b == byte_idx)?;
    Some((col, y))
}

fn find_text_cell(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
    (0..buf.area.height).find_map(|y| find_text_cell_on_row(buf, y, needle))
}

struct FailingBackend {
    size: Size,
    fail_draw: bool,
}

impl Backend for FailingBackend {
    type Error = std::io::Error;

    fn draw<'a, I>(&mut self, _content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        if self.fail_draw {
            Err(std::io::Error::other("injected draw failure"))
        } else {
            Ok(())
        }
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        Ok(Position::ORIGIN)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, _position: P) -> Result<(), Self::Error> {
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn clear_region(&mut self, _clear_type: BackendClearType) -> Result<(), Self::Error> {
        Ok(())
    }

    fn size(&self) -> Result<Size, Self::Error> {
        Ok(self.size)
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        Ok(WindowSize {
            columns_rows: self.size,
            pixels: Size::ZERO,
        })
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn frame_hits_records_painted_tabs_and_skips_gaps_room_and_clipped_tabs() {
    let mut state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "agents.populated")
        .expect("agents.populated")
        .build)();
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let hits = state.frame_hits();
    assert_eq!(hits.tabs.len(), 4);
    let (ax, ay) = find_text_cell(&buf, "[Agents]").expect("Agents tab");
    assert_eq!(hits.hit_at(ax, ay), Some(HitTarget::Tab(Mode::Cards)));
    assert_eq!(
        hits.hit_at(ax + 8, ay),
        None,
        "gap between tabs must be inert"
    );
    let (nx, ny) = find_text_cell(&buf, "+ New").expect("New tab");
    assert_eq!(hits.hit_at(nx, ny), Some(HitTarget::Tab(Mode::New)));
    let (cx, cy) = find_text_cell(&buf, "> Commands").expect("Commands tab");
    assert_eq!(hits.hit_at(cx, cy), Some(HitTarget::Tab(Mode::Commands)));
    let (kx, ky) = find_text_cell(&buf, "? Keys").expect("Keys tab");
    assert_eq!(hits.hit_at(kx, ky), Some(HitTarget::Tab(Mode::Keys)));
    let (rx, ry) = find_text_cell(&buf, "rimz-7552").expect("room name");
    assert_eq!(hits.hit_at(rx, ry), None, "room name must be inert");

    let _buf_m = fixtures::render_state_buffer(&mut state, 32, 8, true);
    let hits_m = state.frame_hits();
    assert_eq!(
        hits_m.tabs.len(),
        3,
        "at 32 columns ? Keys is clipped off-screen and must not register a hit"
    );
    assert_eq!(hits_m.hit_at(31, 0), None);
}

#[test]
fn frame_hits_is_empty_below_minimum_size() {
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    for (w, h) in [(30, 6), (31, 7), (31, 8), (32, 7)] {
        let _ = fixtures::render_state_buffer(&mut state, w, h, true);
        assert!(
            state.frame_hits().is_empty(),
            "frame {w}x{h} below 32x8 must be mouse-inert"
        );
        assert_eq!(state.frame_hits().hit_at(2, 0), None);
        assert_eq!(state.frame_hits().wheel_zone_at(2, 3), None);
    }
}

#[test]
fn frame_hits_records_selectable_rows_only_and_skips_headers_and_prose() {
    let mut state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "agents.inbox")
        .expect("agents.inbox")
        .build)();
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let hits = state.frame_hits();
    assert!(!hits.list_rows.is_empty());
    let (hx, hy) = find_text_cell(&buf, "NEEDS YOU").expect("NEEDS YOU header");
    assert_eq!(hits.hit_at(hx, hy), None, "header row must be inert");
    assert_eq!(
        hits.wheel_zone_at(hx, hy),
        Some(WheelZoneKind::List),
        "header row is still inside the list wheel zone"
    );
    let first_entry_id = state.entries()[0].id.clone();
    assert_eq!(
        hits.list_rows[0].id,
        RowHitId::Entry(first_entry_id),
        "first selectable row hit must carry Entry id"
    );
    assert!(
        hits.wheel_zone_at(80, 10) == Some(WheelZoneKind::List),
        "details pane must register a List wheel zone"
    );
    assert_eq!(
        hits.wheel_zone_at(10, 29),
        None,
        "footer must not be a wheel zone"
    );
}

#[test]
fn frame_hits_records_structured_breadcrumbs_and_omits_running_output() {
    let mut picker_state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "new.picker-model")
        .expect("new.picker-model")
        .build)();
    let buf = fixtures::render_state_buffer(&mut picker_state, 100, 30, true);
    let hits = picker_state.frame_hits();
    let (bx, by) = find_text_cell_on_row(&buf, 1, "+").expect("plus sigil on breadcrumb line");
    assert_eq!(
        hits.hit_at(bx, by),
        Some(HitTarget::Breadcrumb(BreadcrumbTarget::CloseNewField))
    );
    assert_eq!(
        hits.breadcrumbs.len(),
        1,
        "New picker has one parent breadcrumb segment"
    );

    let mut hist_state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "new.profiles")
        .expect("new.profiles")
        .build)();
    let _ = hist_state.handle_key_at(KeyCode::BackTab, KeyModifiers::SHIFT, 10, None);
    let _ = hist_state.handle_key_at(KeyCode::Char('r'), KeyModifiers::CONTROL, 10, None);
    let hist_buf = fixtures::render_state_buffer(&mut hist_state, 100, 30, true);
    let hist_hits = hist_state.frame_hits();
    assert_eq!(
        hist_hits.breadcrumbs.len(),
        2,
        "prompt history must emit structured segments for both list and editor"
    );
    let (px, py) = find_text_cell_on_row(&hist_buf, 1, "prompt").expect("prompt segment");
    assert_eq!(
        hist_hits.hit_at(px, py),
        Some(HitTarget::Breadcrumb(
            BreadcrumbTarget::ClosePromptHistoryToEditor
        ))
    );
    assert_eq!(
        hist_hits.breadcrumbs[0].target,
        BreadcrumbTarget::ClosePromptHistoryToList
    );

    let mut running_out = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "output.running")
        .expect("output.running")
        .build)();
    let _ = fixtures::render_state_buffer(&mut running_out, 100, 30, true);
    assert!(
        running_out.frame_hits().breadcrumbs.is_empty(),
        "running output view must emit no clickable breadcrumb hits"
    );
    assert_eq!(
        running_out.frame_hits().wheel_zone_at(10, 5),
        Some(WheelZoneKind::OutputView),
        "running output view still registers OutputView wheel zone for T4"
    );
}

#[test]
fn frame_hits_records_form_rows_strip_wheel_zones_and_prompt_rect() {
    let mut new_state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "new.profiles")
        .expect("new.profiles")
        .build)();
    let buf_l = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let hits_l = new_state.frame_hits();
    assert!(
        hits_l
            .form_rows
            .iter()
            .any(|row| row.target == FormRowTarget::NewField(FormField::Model)),
        "New details form must record Model form row hit"
    );
    let (mx, my) = find_text_cell(&buf_l, "model").expect("model form row");
    assert_eq!(
        hits_l.hit_at(mx, my),
        Some(HitTarget::FormRow(FormRowTarget::NewField(
            FormField::Model
        )))
    );

    let buf_s = fixtures::render_state_buffer(&mut new_state, 60, 16, true);
    let hits_s = new_state.frame_hits();
    let strip = hits_s.strip.expect("60x16 New frame renders strip");
    assert!(strip.opens_tab, "New strip starting with ⇥ opens tab");
    let (sx, sy) = find_text_cell(&buf_s, "⇥").expect("tab strip glyph");
    assert_eq!(hits_s.hit_at(sx, sy), Some(HitTarget::Strip));
    assert_eq!(hits_s.wheel_zone_at(sx, sy), Some(WheelZoneKind::List));

    let mut prompt_state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "new.prompt")
        .expect("new.prompt")
        .build)();
    let _ = fixtures::render_state_buffer(&mut prompt_state, 100, 30, true);
    let prompt_hits = prompt_state.frame_hits();
    let rect = prompt_hits
        .prompt_text_rect
        .expect("prompt editor must record prompt_text_rect for T4");
    assert_eq!(
        prompt_hits.hit_at(rect.x, rect.y),
        Some(HitTarget::PromptEditor { col: 0, row: 0 })
    );
    assert_eq!(
        prompt_hits.wheel_zone_at(rect.x, rect.y),
        Some(WheelZoneKind::PromptEditor)
    );
}

#[test]
fn ignored_key_while_launching_does_not_mark_dirty_from_input() {
    let t0 = Instant::now();
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.begin_launch(super::super::new_draft::LaunchingSummary::for_resume(
        "brainstormer".to_owned(),
        "#main".to_owned(),
    ));
    let mut driver = LoopDriver::new(false, t0);
    driver.dirty = false;
    driver.dirty_from_input = false;

    let ignored = Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
    ));
    assert_eq!(
        driver.apply_event_at(Some(ignored), &mut state, Some(t0)),
        None,
        "ignored key while launching must return None"
    );
    assert!(!driver.dirty, "ignored key while launching must not dirty");
    assert!(
        !driver.dirty_from_input,
        "ignored key while launching must not mark dirty_from_input"
    );

    assert_eq!(
        driver.apply_event_at(
            Some(Event::Paste("ignored".to_owned())),
            &mut state,
            Some(t0)
        ),
        None
    );
    assert!(
        !driver.dirty_from_input,
        "ignored paste while launching must not mark dirty_from_input"
    );

    let ctrl_c = Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    ));
    assert_eq!(
        driver.apply_event_at(Some(ctrl_c), &mut state, Some(t0)),
        Some(super::super::model::KeyOutcome::Close),
        "Ctrl+c while launching still closes"
    );
    assert!(driver.dirty_from_input);

    state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    driver.dirty = false;
    driver.dirty_from_input = false;
    let ask_ignored = Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
    ));
    assert_eq!(
        driver.apply_event_at(
            Some(ask_ignored),
            &mut state,
            Some(t0 + std::time::Duration::from_millis(50))
        ),
        None,
        "ignored key on LaunchAsk must return None"
    );
    assert!(
        !driver.dirty_from_input,
        "ignored key on LaunchAsk must not clear the click guard via dirty_from_input"
    );
    let ask_down = Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::NONE,
    ));
    assert_eq!(
        driver.apply_event_at(
            Some(ask_down),
            &mut state,
            Some(t0 + std::time::Duration::from_millis(60))
        ),
        Some(super::super::model::KeyOutcome::Continue),
        "selection change on LaunchAsk still repaints"
    );
    assert!(driver.dirty_from_input);
}

#[test]
fn loop_driver_commits_hits_only_after_draw_ok_and_resize_clears_hits() {
    let mut state = (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == "agents.populated")
        .expect("agents.populated")
        .build)();
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), false, true);
    let mut driver = LoopDriver::new(false, Instant::now());
    let mut terminal = Terminal::new(FailingBackend {
        size: Size::new(100, 30),
        fail_draw: true,
    })
    .expect("terminal");
    assert!(
        driver
            .draw_if_dirty_at(&mut terminal, &mut state, &theme, Some(Instant::now()))
            .is_err()
    );
    assert_eq!(
        state.frame_hits().size,
        (0, 0),
        "failed draw must not commit frame hits"
    );
    assert!(state.frame_hits().is_empty());

    terminal.backend_mut().fail_draw = false;
    let (drew, _) = driver
        .draw_if_dirty_at(&mut terminal, &mut state, &theme, Some(Instant::now()))
        .expect("successful draw");
    assert!(drew);
    assert_eq!(state.frame_hits().size, (100, 30));
    assert!(!state.frame_hits().is_empty());

    assert_eq!(
        driver.apply_event_at(Some(Event::Resize(80, 24)), &mut state, None),
        None
    );
    assert!(
        state.frame_hits().is_empty(),
        "Resize must clear stale frame hits until the next committed draw"
    );
    assert!(driver.dirty);
    assert!(!driver.dirty_from_input, "Resize is not user input");
}
