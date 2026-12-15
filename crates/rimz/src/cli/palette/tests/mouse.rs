use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType as BackendClearType, WindowSize};
use ratatui::buffer::{Buffer, Cell};
use ratatui::crossterm::event::{
    Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Size};
use rimz::agents::AgentStatus;
use rimz::config::quick::{CurrentValue, QUICK_SETTINGS};
use rimz::config::{MachineConfig, ThemeConfig};
use rimz::ids::{Lane, MuxName, PaneId, WorkspaceId};
use rimz::launcher::answer_channel::{LaunchAsk, LaunchRefusal};
use rimz::prompt_history::PromptEntry;
use rimz::store::snapshot::{
    AgentCard, RowCard, SidebarRow, SidebarSnapshot, SidebarWorktreeGroup,
};

use super::super::actions::{
    CardCohort, CardPlace, TargetActionKind, TeamSeatLoadOutcome, TeamSeats,
};
use super::super::command_form::CommandCompleterResult;
use super::super::commands::CommandCatalogCache;
use super::super::keys::{KeysData, build_key_entries};
use super::super::launch::{
    ContinueFocusTarget, ContinueReason, ContinueReport, ContinueRunKind, ContinueSeatOutcome,
    ContinueStopKind, FoldedHistory, SeatOutcomeKind,
};
use super::super::model::{
    AskChoice, CatalogLoadApply, ClosedState, InputMode, KeyOutcome, LaunchChildOutcome, Notice,
    NoticeTone, PaletteState, RefusalOption, RoomRoster, room_roster_with_root_at,
};
use super::super::mouse::{BreadcrumbTarget, FormRowTarget, HitTarget, RowHitId, WheelZoneKind};
use super::super::new_draft::{LaunchingSummary, PreviewTrigger};
use super::super::output::ActOutcome;
use super::super::picker::{FormField, PickerChoice};
use super::super::prompt_editor::PromptHistoryId;
use super::super::settings::PendingSettingWrite;
use super::super::ui::PaletteTheme;
use super::super::{LoopDriver, Mode, SeedMode, open_palette_state};
use super::fixtures;
use crate::cli::complete::Candidate as CompleteCandidate;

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

fn fixture_state(name: &str) -> PaletteState {
    (fixtures::FIXTURES
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("missing fixture {name}"))
        .build)()
}

fn mouse_event(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })
}

fn send_left_click(state: &mut PaletteState, x: u16, y: u16, now: Instant) -> Option<KeyOutcome> {
    state.handle_event(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            x,
            y,
            KeyModifiers::NONE,
        ),
        10,
        Some(now),
    )
}

fn send_right_click(state: &mut PaletteState, x: u16, y: u16, now: Instant) -> Option<KeyOutcome> {
    state.handle_event(
        mouse_event(
            MouseEventKind::Down(MouseButton::Right),
            x,
            y,
            KeyModifiers::NONE,
        ),
        10,
        Some(now),
    )
}

fn send_wheel(
    state: &mut PaletteState,
    x: u16,
    y: u16,
    down: bool,
    now: Instant,
) -> Option<KeyOutcome> {
    let kind = if down {
        MouseEventKind::ScrollDown
    } else {
        MouseEventKind::ScrollUp
    };
    state.handle_event(mouse_event(kind, x, y, KeyModifiers::NONE), 10, Some(now))
}

fn row_center(state: &PaletteState, idx: usize) -> (u16, u16) {
    let hit = state
        .frame_hits()
        .list_rows
        .get(idx)
        .unwrap_or_else(|| panic!("missing list_rows[{idx}]"));
    (hit.columns.start + 1, hit.y)
}

fn tab_center(state: &PaletteState, mode: Mode) -> (u16, u16) {
    let hit = state
        .frame_hits()
        .tabs
        .iter()
        .find(|t| t.mode == mode)
        .unwrap_or_else(|| panic!("missing tab {mode:?}"));
    (hit.columns.start + 1, hit.y)
}

fn crumb_center(state: &PaletteState, target: BreadcrumbTarget) -> (u16, u16) {
    let hit = state
        .frame_hits()
        .breadcrumbs
        .iter()
        .find(|c| c.target == target)
        .unwrap_or_else(|| panic!("missing breadcrumb {target:?}"));
    (hit.columns.start, hit.y)
}

#[test]
fn single_click_selects_clears_notice_and_inert_clicks_preserve_notice() {
    let mut state = fixture_state("agents.inbox");
    state.notice = Some(Notice {
        tone: NoticeTone::Warn,
        text: "transient notice".to_owned(),
    });
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let t0 = Instant::now();

    let (hx, hy) = find_text_cell(&buf, "NEEDS YOU").expect("NEEDS YOU header");
    assert_eq!(send_left_click(&mut state, hx, hy, t0), None);
    assert!(
        state.notice.is_some(),
        "clicking a header must preserve the active notice"
    );

    let (rx, ry) = find_text_cell_on_row(&buf, 0, "rimz-7552").expect("room name");
    assert_eq!(send_left_click(&mut state, rx, ry, t0), None);
    assert!(
        state.notice.is_some(),
        "clicking the room name must preserve the active notice"
    );

    assert_eq!(send_left_click(&mut state, 5, 29, t0), None);
    assert!(
        state.notice.is_some(),
        "clicking the footer must preserve the active notice"
    );

    let (first_x, first_y) = row_center(&state, 0);
    assert_eq!(
        send_left_click(&mut state, first_x, first_y, t0),
        None,
        "clicking the already-selected row is a no-op"
    );
    assert!(
        state.notice.is_some(),
        "clicking the already-selected row must preserve the active notice"
    );

    let third_id = match &state.frame_hits().list_rows[2].id {
        RowHitId::Entry(id) => id.clone(),
        other => panic!("expected Entry hit, got {other:?}"),
    };
    let (tx, ty) = row_center(&state, 2);
    assert_eq!(
        send_left_click(&mut state, tx, ty, t0 + Duration::from_secs(1)),
        Some(KeyOutcome::Continue),
        "single click on an unselected row must select it and never activate"
    );
    assert_eq!(state.entries()[state.selected].id, third_id);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert!(
        state.notice.is_none(),
        "P13: selecting a different row by click must clear transient notice"
    );
}

#[test]
fn double_click_timing_edges_third_click_cross_row_and_burst_isolation() {
    let mut state = fixture_state("agents.populated");
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let t0 = Instant::now();

    let (x0, y0) = row_center(&state, 0);
    let (x2, y2) = row_center(&state, 2);

    assert_eq!(
        send_left_click(&mut state, x2, y2, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_left_click(&mut state, x0, y0, t0 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue),
        "clicking row A then row B within 500 ms selects B and never runs"
    );
    assert_eq!(state.selected, 0);

    assert_eq!(
        send_left_click(&mut state, x0, y0, t0 + Duration::from_millis(601)),
        None,
        "second click at 501 ms selects only and does not run"
    );
    assert_eq!(
        send_left_click(&mut state, x0, y0, t0 + Duration::from_millis(1100)),
        Some(KeyOutcome::Activate),
        "second click at 499 ms activates"
    );
    assert_eq!(
        send_left_click(&mut state, x0, y0, t0 + Duration::from_millis(1200)),
        None,
        "third click inside 500 ms starts a fresh pair instead of re-activating"
    );

    let mut new_state = fixture_state("new.profiles");
    let _ = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let _ = new_state.handle_event(
        Event::Key(ratatui::crossterm::event::KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
        )),
        10,
        Some(t0),
    );
    let _ = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let (nx, ny) = row_center(&new_state, 0);
    assert_eq!(
        send_left_click(&mut new_state, nx, ny, t0 + Duration::from_millis(2)),
        None
    );
    assert_eq!(
        send_left_click(&mut new_state, nx, ny, t0 + Duration::from_millis(4)),
        Some(KeyOutcome::Activate),
        "double-click within 8 ms of a keypress must not be swallowed by paste-burst detection"
    );
    assert!(
        new_state.prompt_editor().is_none(),
        "double-click must never trigger burst capture into prompt editor"
    );
}

#[test]
fn double_click_covers_surfaces_pickers_flags_keys_and_takeovers() {
    let t0 = Instant::now();

    let mut closed_muted = fixture_state("agents.closed-worktree-gone");
    let _ = fixtures::render_state_buffer(&mut closed_muted, 100, 30, true);
    let muted_idx = closed_muted
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| matches!(&r.id, RowHitId::Entry(id) if id.starts_with("closed:")))
        .expect("closed row hit");
    let (cx, cy) = row_center(&closed_muted, muted_idx);
    let _ = send_left_click(&mut closed_muted, cx, cy, t0);
    assert_eq!(
        send_left_click(&mut closed_muted, cx, cy, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Continue)
    );
    assert!(
        closed_muted
            .active_notice()
            .is_some_and(|n| n.tone == NoticeTone::Alarm && n.text.contains("cannot resume")),
        "double-clicking muted CLOSED row must show refusal notice"
    );

    let mut rowless = fixture_state("agents.rowless");
    let _ = fixtures::render_state_buffer(&mut rowless, 100, 30, true);
    let rl_idx = rowless
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| matches!(&r.id, RowHitId::Entry(id) if id.starts_with("rowless:")))
        .expect("rowless hit");
    let (rx, ry) = row_center(&rowless, rl_idx);
    let _ = send_left_click(&mut rowless, rx, ry, t0);
    assert_eq!(
        send_left_click(&mut rowless, rx, ry, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        rowless.mode(),
        Mode::New,
        "double-clicking rowless worktree opens New"
    );

    let mut actions = fixture_state("actions.stop");
    let _ = fixtures::render_state_buffer(&mut actions, 100, 30, true);
    let stop_idx = actions
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| r.id == RowHitId::CardAction(TargetActionKind::Stop))
        .expect("Stop action hit");
    let (sx, sy) = row_center(&actions, stop_idx);
    let _ = send_left_click(&mut actions, sx, sy, t0);
    assert_eq!(
        send_left_click(&mut actions, sx, sy, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Activate),
        "double-clicking destructive ACTIONS Stop runs like Enter"
    );

    let mut picker = fixture_state("new.picker-model");
    let _ = fixtures::render_state_buffer(&mut picker, 100, 30, true);
    let (px, py) = row_center(&picker, 1);
    assert_eq!(
        send_left_click(&mut picker, px, py, t0),
        Some(KeyOutcome::Continue),
        "single click in New picker selects and previews without closing"
    );
    assert!(picker.field.is_some());
    assert_eq!(picker.preview_trigger(), PreviewTrigger::PickerHighlight);
    assert_eq!(
        send_left_click(&mut picker, px, py, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Continue)
    );
    assert!(
        picker.field.is_none(),
        "double click in New picker takes the value and closes"
    );

    let mut pending = fixture_state("new.draft-pending");
    let _ = fixtures::render_state_buffer(&mut pending, 100, 30, true);
    let (px, py) = row_center(&pending, 0);
    let _ = send_left_click(&mut pending, px, py, t0);
    assert_eq!(
        send_left_click(&mut pending, px, py, t0 + Duration::from_millis(120)),
        None,
        "double click on pending New draft stays inert"
    );

    let mut flags = fixture_state("commands.picker-flags");
    let _ = fixtures::render_state_buffer(&mut flags, 60, 16, true);
    let initial_query = flags.query.clone();
    let (fx, fy) = row_center(&flags, 0);
    assert_eq!(
        send_left_click(&mut flags, fx, fy, t0),
        Some(KeyOutcome::Continue),
        "single click in Flags picker toggles switch immediately"
    );
    let after_first = flags.query.clone();
    assert_ne!(after_first, initial_query, "first click must toggle flag");
    assert!(flags.command_field.is_some(), "flags picker stays open");
    assert_eq!(
        send_left_click(&mut flags, fx, fy, t0 + Duration::from_millis(80)),
        Some(KeyOutcome::Continue),
        "second quick click toggles the switch back instead of double-clicking"
    );
    assert_eq!(flags.query, initial_query);
    assert!(flags.command_field.is_some());

    let mut theme = fixture_state("settings.theme-picker");
    let _ = fixtures::render_state_buffer(&mut theme, 100, 30, true);
    let non_current_idx = theme
        .frame_hits()
        .list_rows
        .iter()
        .enumerate()
        .find(|(_, hit)| {
            matches!(
                &hit.id,
                RowHitId::SettingPicker(_, val)
                    if theme.resolve_setting_picker().is_some_and(|v| {
                        v.rows.iter().any(|r| r.value == *val && !r.is_current)
                    })
            )
        })
        .map(|(i, _)| i)
        .expect("non-current theme row");
    let (tx, ty) = row_center(&theme, non_current_idx);
    assert_eq!(
        send_left_click(&mut theme, tx, ty, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        theme.preview_theme_scheme().is_some(),
        "single click in theme picker previews the scheme"
    );
    assert!(
        matches!(
            send_left_click(&mut theme, tx, ty, t0 + Duration::from_millis(120)),
            Some(KeyOutcome::RunSettingWrite { .. })
        ),
        "double click in theme picker writes the setting"
    );

    let mut keys_excluded = fixture_state("keys.custom-excluded");
    let _ = fixtures::render_state_buffer(&mut keys_excluded, 100, 30, true);
    let (kx, ky) = row_center(&keys_excluded, 0);
    let _ = send_left_click(&mut keys_excluded, kx, ky, t0);
    assert_eq!(
        send_left_click(&mut keys_excluded, kx, ky, t0 + Duration::from_millis(120)),
        None,
        "CustomExcluded Keys row must be double-click inert"
    );

    let mut keys_reload = fixture_state("keys.pending-reload");
    let _ = fixtures::render_state_buffer(&mut keys_reload, 100, 30, true);
    let (rx, ry) = row_center(&keys_reload, 0);
    let _ = send_left_click(&mut keys_reload, rx, ry, t0);
    assert_eq!(
        send_left_click(&mut keys_reload, rx, ry, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Activate),
        "Keys ReloadRow must activate rimz reload on double-click"
    );

    let mut ask_state = fixture_state("new.profiles");
    ask_state.begin_launch(LaunchingSummary::for_resume(
        "brainstormer".to_owned(),
        "#main".to_owned(),
    ));
    ask_state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    assert!(
        ask_state.is_launching(),
        "LaunchAsk coexists with launching"
    );
    let _ = fixtures::render_state_buffer(&mut ask_state, 100, 30, true);
    let yes_idx = ask_state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| r.id == RowHitId::LaunchAsk(AskChoice::Accept))
        .expect("yes row");
    let (yx, yy) = row_center(&ask_state, yes_idx);
    assert_eq!(
        send_left_click(&mut ask_state, yx, yy, t0 + Duration::from_millis(50)),
        Some(KeyOutcome::Continue),
        "LaunchAsk must handle clicks even while is_launching() is true"
    );
    assert_eq!(
        send_left_click(&mut ask_state, yx, yy, t0 + Duration::from_millis(150)),
        Some(KeyOutcome::Continue),
        "double-clicking yes inside the settle window must be ignored"
    );
    assert!(ask_state.launch_ask().is_some());
    assert_eq!(
        send_left_click(&mut ask_state, yx, yy, t0 + Duration::from_millis(300)),
        None
    );
    assert_eq!(
        send_left_click(&mut ask_state, yx, yy, t0 + Duration::from_millis(380)),
        Some(KeyOutcome::AnswerLaunch(true)),
        "double-clicking yes answers LaunchAsk once the settle window elapses"
    );

    let mut outcome_state = fixture_state("agents.populated");
    let focus_card = outcome_state.entries()[0].id.clone();
    let report = ContinueReport {
        team: "forge".to_owned(),
        lane: "main".to_owned(),
        opener_label: "forge".to_owned(),
        kind: ContinueRunKind::Continue,
        seats: vec![
            ContinueSeatOutcome {
                seat: "forge.coder".to_owned(),
                focus_target: ContinueFocusTarget::team_seat("forge", "coder", "main")
                    .with_receipt_id(Some(focus_card)),
                kind: SeatOutcomeKind::Resumed,
            },
            ContinueSeatOutcome {
                seat: "forge.scout".to_owned(),
                focus_target: ContinueFocusTarget::team_seat("forge", "scout", "main"),
                kind: SeatOutcomeKind::NotReopened {
                    reason: ContinueReason {
                        short: "you answered no".to_owned(),
                        detail: "you answered no".to_owned(),
                    },
                },
            },
            ContinueSeatOutcome::was_live("forge", "ghost", "main"),
        ],
        stop: ContinueStopKind::Declined {
            seat: "forge.scout".to_owned(),
        },
    };
    outcome_state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(report)));
    let _ = fixtures::render_state_buffer(&mut outcome_state, 100, 30, true);
    let (not_reopened_x, not_reopened_y) = row_center(&outcome_state, 1);
    assert_eq!(
        send_left_click(&mut outcome_state, not_reopened_x, not_reopened_y, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_left_click(
            &mut outcome_state,
            not_reopened_x,
            not_reopened_y,
            t0 + Duration::from_millis(100)
        ),
        None,
        "double-clicking not reopened row in ContinueOutcome is inert"
    );
    let (ghost_x, ghost_y) = row_center(&outcome_state, 2);
    assert_eq!(
        send_left_click(
            &mut outcome_state,
            ghost_x,
            ghost_y,
            t0 + Duration::from_millis(300)
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_left_click(
            &mut outcome_state,
            ghost_x,
            ghost_y,
            t0 + Duration::from_millis(400)
        ),
        None,
        "double-clicking was-live row without a published pane is inert"
    );
    let (live_x, live_y) = row_center(&outcome_state, 0);
    let _ = send_left_click(
        &mut outcome_state,
        live_x,
        live_y,
        t0 + Duration::from_secs(1),
    );
    assert_eq!(
        send_left_click(
            &mut outcome_state,
            live_x,
            live_y,
            t0 + Duration::from_millis(1100)
        ),
        Some(KeyOutcome::Activate),
        "double-clicking focusable ContinueOutcome row with pane activates"
    );
}

#[test]
fn clicking_already_selected_needs_you_card_retargets_commands() {
    let t0 = Instant::now();
    let mut state = fixture_state("agents.inbox");
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t0), true);
    assert_eq!(state.selected, 0);
    let initial_label = state.entries()[0].label.clone();
    assert_eq!(initial_label, "@tidy-valley");
    assert_eq!(
        state.command_target().map(|target| target.input_label()),
        Some("@ux-palette-r4".to_owned()),
        "before clicking, Commands target falls back to the opener"
    );

    let (x0, y0) = row_center(&state, 0);
    assert_eq!(send_left_click(&mut state, x0, y0, t0), None);
    let (cmd_x, cmd_y) = tab_center(&state, Mode::Commands);
    assert_eq!(
        send_left_click(&mut state, cmd_x, cmd_y, t0 + Duration::from_millis(600)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);
    assert_eq!(
        state.command_target().map(|target| target.input_label()),
        Some("@tidy-valley".to_owned()),
        "clicking the already-selected NEEDS YOU card must retarget Commands FOR"
    );
}

#[test]
fn launch_ask_settle_window_blocks_enter_y_and_double_click_until_elapsed() {
    let t0 = Instant::now();
    let open_ask = || {
        let mut state = fixture_state("agents.populated");
        state.begin_launch(LaunchingSummary::for_resume(
            "brainstormer".to_owned(),
            "#main".to_owned(),
        ));
        state.open_launch_ask_at(
            LaunchAsk::UnmanagedCheckout {
                name: "scratch".to_owned(),
                path: "/tmp/scratch".to_owned(),
                text: "Create a worktree for scratch?".to_owned(),
            },
            &["agents".to_owned(), "launch".to_owned()],
            Some(t0),
        );
        let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t0), true);
        state
    };

    let mut enter_state = open_ask();
    assert_eq!(
        enter_state.handle_key_at(
            KeyCode::Down,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(20))
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        enter_state.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(100))
        ),
        KeyOutcome::Continue,
        "Enter on yes must be blocked inside settle window"
    );
    assert!(enter_state.launch_ask().is_some());
    assert_eq!(
        enter_state.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(300))
        ),
        KeyOutcome::AnswerLaunch(true),
        "Enter on yes must accept after settle window"
    );

    let mut y_state = open_ask();
    assert_eq!(
        y_state.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(100))
        ),
        KeyOutcome::Continue,
        "y must be blocked inside settle window"
    );
    assert_eq!(
        y_state.launch_ask().and_then(|ask| ask.pending_accept_at),
        None
    );
    assert_eq!(
        y_state.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(300))
        ),
        KeyOutcome::Continue
    );
    assert!(
        y_state
            .launch_ask()
            .and_then(|ask| ask.pending_accept_at)
            .is_some(),
        "y after settle window schedules accept"
    );
    assert!(
        y_state.tick_launch_ask(t0 + Duration::from_millis(350)),
        "y after settle window must flush to accept"
    );
    assert!(y_state.launch_ask().is_none());

    let mut mouse_state = open_ask();
    let yes_idx = mouse_state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| r.id == RowHitId::LaunchAsk(AskChoice::Accept))
        .expect("yes row");
    let (yx, yy) = row_center(&mouse_state, yes_idx);
    assert_eq!(
        send_left_click(&mut mouse_state, yx, yy, t0 + Duration::from_millis(40)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_left_click(&mut mouse_state, yx, yy, t0 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue),
        "double click on yes must be blocked inside settle window"
    );
    assert!(mouse_state.launch_ask().is_some());
    assert_eq!(
        send_left_click(&mut mouse_state, yx, yy, t0 + Duration::from_millis(300)),
        None
    );
    assert_eq!(
        send_left_click(&mut mouse_state, yx, yy, t0 + Duration::from_millis(380)),
        Some(KeyOutcome::AnswerLaunch(true)),
        "double click on yes must accept after settle window"
    );
}

#[test]
fn double_click_on_overflowing_card_actions_keeps_viewport_and_activates() {
    let t0 = Instant::now();
    let mut state = fixture_state("actions.show");
    let total_rows = state.card_actions().expect("card actions").row_count();
    assert!(total_rows >= 5, "fixture must have enough rows to overflow");
    state.card_actions_mut().expect("card actions").selected = total_rows - 1;

    let _ = fixtures::render_state_buffer_at(&mut state, 60, 10, true, Some(t0), true);
    let visible_rows = state.frame_hits().list_rows.len();
    assert!(
        visible_rows < total_rows,
        "short height must overflow ACTIONS list: visible={visible_rows}, total={total_rows}"
    );
    let top_row_id = state.frame_hits().list_rows[0].id.clone();
    assert_ne!(
        top_row_id,
        RowHitId::CardAction(TargetActionKind::GoToPane),
        "scrolled viewport must not start at row 0"
    );
    let (x, y) = row_center(&state, 0);

    assert_eq!(
        send_left_click(&mut state, x, y, t0),
        Some(KeyOutcome::Continue)
    );
    let _ = fixtures::render_state_buffer_at(
        &mut state,
        60,
        10,
        true,
        Some(t0 + Duration::from_millis(10)),
        true,
    );
    assert_eq!(
        state.frame_hits().hit_at(x, y),
        Some(HitTarget::Row(top_row_id)),
        "clicking top visible row in scrolled ACTIONS must keep it under pointer"
    );

    let outcome = send_left_click(&mut state, x, y, t0 + Duration::from_millis(120));
    assert!(
        outcome.is_some() && outcome != Some(KeyOutcome::Continue),
        "second click at the same coordinates must activate the action, got {outcome:?}"
    );
}

#[test]
fn double_click_row_zero_in_scrolled_list_keeps_row_under_pointer() {
    let t0 = Instant::now();
    let mut state = fixture_state("new.profiles");
    let before = fixtures::render_state_buffer_at(&mut state, 32, 8, true, Some(t0), true);
    let (x, y) = find_text_cell(&before, "antigravity").expect("row 0 visible");
    assert_eq!(state.scroll, 1, "leading PROFILES header scrolled off top");

    assert_eq!(
        send_left_click(&mut state, x, y, t0),
        Some(KeyOutcome::Continue)
    );
    let mid = fixtures::render_state_buffer_at(&mut state, 32, 8, true, Some(t0), true);
    assert_eq!(
        state.scroll, 1,
        "clicking row 0 must not jump scroll to reveal header under stationary cursor"
    );
    assert_eq!(
        find_text_cell(&mid, "antigravity"),
        Some((x, y)),
        "row 0 must remain at the same screen row for the second click"
    );

    assert_eq!(
        send_left_click(&mut state, x, y, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Activate),
        "second click at the same coordinates must double-click activate row 0"
    );

    let mut key_reveal = fixture_state("new.profiles");
    let _ = fixtures::render_state_buffer_at(&mut key_reveal, 32, 8, true, Some(t0), true);
    let _ = send_left_click(&mut key_reveal, x, y, t0);
    let _ = fixtures::render_state_buffer_at(&mut key_reveal, 32, 8, true, Some(t0), true);
    assert_eq!(key_reveal.scroll, 1);
    let _ = key_reveal.handle_key_at(KeyCode::Up, KeyModifiers::NONE, 4, Some(t0));
    let _ = fixtures::render_state_buffer_at(&mut key_reveal, 32, 8, true, Some(t0), true);
    assert_eq!(
        key_reveal.scroll, 0,
        "keyboard Up still reveals the leading group header"
    );
}

#[test]
fn right_click_acts_as_tab_and_stays_inert_where_tab_is_inert() {
    let t0 = Instant::now();

    let mut agents = fixture_state("agents.inbox");
    let _ = fixtures::render_state_buffer(&mut agents, 100, 30, true);
    let second_id = match &agents.frame_hits().list_rows[1].id {
        RowHitId::Entry(id) => id.clone(),
        other => panic!("expected Entry, got {other:?}"),
    };
    let (x1, y1) = row_center(&agents, 1);
    assert_eq!(
        send_right_click(&mut agents, x1, y1, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        agents.card_actions().is_some(),
        "right-click on Agents card must open ACTIONS"
    );
    assert_eq!(
        agents.entries()[agents.selected].id,
        second_id,
        "right-click must select the clicked card before opening ACTIONS"
    );
    let _ = fixtures::render_state_buffer(&mut agents, 100, 30, true);
    let (ax, ay) = row_center(&agents, 1);
    assert_eq!(
        send_right_click(&mut agents, ax, ay, t0 + Duration::from_millis(50)),
        None,
        "right-click inside ACTIONS must be inert and not move selection"
    );
    assert_eq!(agents.card_actions().expect("actions").selected, 0);

    let mut new_state = fixture_state("new.profiles");
    let _ = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let (nx, ny) = row_center(&new_state, 1);
    assert_eq!(
        send_right_click(&mut new_state, nx, ny, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        new_state.field.as_ref().map(|f| f.kind),
        Some(FormField::Model),
        "right-click on New profile opens first form field"
    );
    let _ = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let (mx, my) = row_center(&new_state, 1);
    assert_eq!(
        send_right_click(&mut new_state, mx, my, t0 + Duration::from_millis(50)),
        Some(KeyOutcome::Continue)
    );
    assert_ne!(
        new_state.field.as_ref().map(|f| f.kind),
        Some(FormField::Model),
        "right-click in New picker takes value and advances to next field"
    );

    let mut flags = fixture_state("commands.picker-flags");
    let _ = fixtures::render_state_buffer(&mut flags, 60, 16, true);
    let before_query = flags.query.clone();
    let (fx, fy) = row_center(&flags, 0);
    assert_eq!(
        send_right_click(&mut flags, fx, fy, t0),
        None,
        "right-click in Flags picker must be inert"
    );
    assert_eq!(flags.query, before_query);

    let mut theme = fixture_state("settings.theme-picker");
    let _ = fixtures::render_state_buffer(&mut theme, 100, 30, true);
    let (tx, ty) = row_center(&theme, 1);
    assert_eq!(
        send_right_click(&mut theme, tx, ty, t0),
        None,
        "right-click in Setting picker must be inert"
    );

    let mut keys = fixture_state("keys.custom-excluded");
    let _ = fixtures::render_state_buffer(&mut keys, 100, 30, true);
    let (kx, ky) = row_center(&keys, 0);
    assert_eq!(
        send_right_click(&mut keys, kx, ky, t0),
        None,
        "right-click on CustomExcluded Keys row must be inert"
    );

    let mut keys_native = fixture_state("keys.native-style");
    let _ = fixtures::render_state_buffer(&mut keys_native, 100, 30, true);
    if let Some(style_idx) = keys_native
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| matches!(&r.id, RowHitId::Entry(id) if id.contains("room.style")))
    {
        let (sx, sy) = row_center(&keys_native, style_idx);
        assert_eq!(
            send_right_click(&mut keys_native, sx, sy, t0),
            Some(KeyOutcome::Continue),
            "right-click on NativeRoomStyle row opens room.style picker"
        );
        assert!(keys_native.setting_picker().is_some());
    }
}

#[test]
fn wheel_moves_list_selection_over_list_details_and_strip_and_is_inert_while_loading() {
    let t0 = Instant::now();
    let mut state = fixture_state("agents.inbox");
    state.notice = Some(Notice {
        tone: NoticeTone::Warn,
        text: "stale notice".to_owned(),
    });
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert_eq!(state.selected, 0);

    assert_eq!(
        send_wheel(&mut state, 10, 6, false, t0),
        None,
        "wheel up at row 0 is a no-op and preserves notice"
    );
    assert!(state.notice.is_some());

    assert_eq!(
        send_wheel(&mut state, 10, 6, true, t0),
        Some(KeyOutcome::Continue),
        "wheel down over list moves selection by 1 row"
    );
    assert_eq!(state.selected, 1);
    assert!(
        state.notice.is_none(),
        "wheel moving selection clears transient notice"
    );

    assert_eq!(
        send_wheel(&mut state, 75, 10, true, t0),
        Some(KeyOutcome::Continue),
        "wheel down over details pane moves list selection by 1 row"
    );
    assert_eq!(state.selected, 2);

    assert_eq!(
        send_wheel(&mut state, 75, 10, false, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.selected, 1);

    let _ = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let strip_rect = state.frame_hits().strip.expect("strip at 60x16").rect;
    assert_eq!(
        send_wheel(&mut state, strip_rect.x + 2, strip_rect.y, true, t0),
        Some(KeyOutcome::Continue),
        "wheel over 60-col strip moves list selection"
    );
    assert_eq!(state.selected, 2);

    let mut loading = fixture_state("new.loading");
    let _ = fixtures::render_state_buffer(&mut loading, 100, 30, true);
    assert_eq!(
        send_wheel(&mut loading, 10, 6, true, t0),
        None,
        "wheel is inert while New is loading"
    );
    let (ax, ay) = tab_center(&loading, Mode::Cards);
    assert_eq!(
        send_left_click(&mut loading, ax, ay, t0),
        Some(KeyOutcome::Continue),
        "tab click still works while New is loading"
    );
    assert_eq!(loading.mode(), Mode::Cards);
}

#[test]
fn tab_clicks_preserve_per_tab_memory_and_respect_fresh_paths() {
    let t0 = Instant::now();
    let mut state = fixture_state("new.profiles");
    for ch in "brain --model neon".chars() {
        let _ = state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    let saved_query = state.query.clone();
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);

    let (nx, ny) = tab_center(&state, Mode::New);
    assert_eq!(
        send_left_click(&mut state, nx, ny, t0),
        None,
        "clicking active tab is a no-op"
    );
    assert_eq!(state.query, saved_query);

    let (ax, ay) = tab_center(&state, Mode::Cards);
    assert_eq!(
        send_left_click(&mut state, ax, ay, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(state.query, "");
    assert_eq!(state.input_mode, InputMode::Typing);

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (nx, ny) = tab_center(&state, Mode::New);
    assert_eq!(
        send_left_click(&mut state, nx, ny, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::New);
    assert_eq!(
        state.query, saved_query,
        "clicking back to New restores draft query"
    );

    let _ = state.handle_key_at(KeyCode::Tab, KeyModifiers::NONE, 10, None);
    let _ = state.handle_key_at(KeyCode::Down, KeyModifiers::NONE, 10, None);
    assert!(state.field.is_some());
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (ax, ay) = tab_center(&state, Mode::Cards);
    assert_eq!(
        send_left_click(&mut state, ax, ay, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(state.field.is_none());
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (nx, ny) = tab_center(&state, Mode::New);
    let _ = send_left_click(&mut state, nx, ny, t0);
    assert_eq!(
        state.query, saved_query,
        "leaving New with open picker discards uncommitted highlight"
    );

    let _ = state.handle_key_at(KeyCode::BackTab, KeyModifiers::SHIFT, 10, None);
    for ch in "hello".chars() {
        let _ = state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    assert!(state.prompt_editor().is_some());
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (ax, ay) = tab_center(&state, Mode::Cards);
    let _ = send_left_click(&mut state, ax, ay, t0);
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (nx, ny) = tab_center(&state, Mode::New);
    let _ = send_left_click(&mut state, nx, ny, t0);
    assert!(
        state.query.contains("hello"),
        "leaving New with open PromptEditor commits prompt text: {}",
        state.query
    );

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (ax, ay) = tab_center(&state, Mode::Cards);
    let _ = send_left_click(&mut state, ax, ay, t0);
    let _ = state.handle_key_at(KeyCode::Char('+'), KeyModifiers::NONE, 10, None);
    assert_eq!(
        state.query, "+",
        "typing + prefix on empty Agents still starts New fresh instead of restoring memory"
    );

    let mut out_done = fixture_state("output.done");
    let _ = fixtures::render_state_buffer(&mut out_done, 100, 30, true);
    let (ax, ay) = tab_center(&out_done, Mode::Cards);
    assert_eq!(
        send_left_click(&mut out_done, ax, ay, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(out_done.output_view().is_none());
    let _ = fixtures::render_state_buffer(&mut out_done, 100, 30, true);
    let (cx, cy) = tab_center(&out_done, Mode::Commands);
    assert_eq!(
        send_left_click(&mut out_done, cx, cy, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        out_done.output_view().is_some(),
        "finished output view survives tab switch away and back"
    );

    let mut agents_cmd = fixture_state("agents.inbox");
    let _ = fixtures::render_state_buffer(&mut agents_cmd, 100, 30, true);
    let card_b_idx = 2;
    let (bx, by) = row_center(&agents_cmd, card_b_idx);
    let _ = send_left_click(&mut agents_cmd, bx, by, t0);
    let card_b_label = agents_cmd.entries()[agents_cmd.selected].label.clone();
    let _ = fixtures::render_state_buffer(&mut agents_cmd, 100, 30, true);
    let (cx, cy) = tab_center(&agents_cmd, Mode::Commands);
    let _ = send_left_click(&mut agents_cmd, cx, cy, t0);
    let cmd_buf = fixtures::render_state_buffer(&mut agents_cmd, 100, 30, true);
    assert!(
        fixtures::buffer_text(&cmd_buf).contains(&card_b_label),
        "Commands FOR follows the Agents card selected by click"
    );

    let mut keys_state = fixture_state("keys.list");
    let _ = fixtures::render_state_buffer(&mut keys_state, 100, 30, true);
    let (cx, cy) = tab_center(&keys_state, Mode::Commands);
    let _ = send_left_click(&mut keys_state, cx, cy, t0);
    for ch in "work".chars() {
        let _ = keys_state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    let _ = fixtures::render_state_buffer(&mut keys_state, 100, 30, true);
    let (kx, ky) = tab_center(&keys_state, Mode::Keys);
    let _ = send_left_click(&mut keys_state, kx, ky, t0);
    let _ = fixtures::render_state_buffer(&mut keys_state, 100, 30, true);
    let cmd_tab_idx = keys_state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| matches!(&r.id, RowHitId::Entry(id) if id.contains("palette.commands")))
        .expect("Commands palette row in Keys");
    let (tx, ty) = row_center(&keys_state, cmd_tab_idx);
    let _ = send_left_click(&mut keys_state, tx, ty, t0);
    assert_eq!(
        send_left_click(&mut keys_state, tx, ty, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(keys_state.mode(), Mode::Commands);
    assert_eq!(
        keys_state.query, ">work",
        "Keys PaletteTab row restores target tab memory like a tab click"
    );
}

#[test]
fn breadcrumb_clicks_step_back_cleanly_across_surfaces() {
    let t0 = Instant::now();

    let mut picker = fixture_state("new.picker-model");
    let original_query = picker.query.clone();
    let _ = picker.handle_key_at(KeyCode::Down, KeyModifiers::NONE, 10, None);
    assert_eq!(picker.input_mode, InputMode::Typing);
    let _ = fixtures::render_state_buffer(&mut picker, 100, 30, true);
    let (bx, by) = crumb_center(&picker, BreadcrumbTarget::CloseNewField);
    assert_eq!(
        send_left_click(&mut picker, bx, by, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        picker.field.is_none(),
        "breadcrumb click closes New picker in one click even from Typing"
    );
    assert_eq!(picker.query, original_query);

    let mut hist = fixture_state("new.profiles");
    let _ = hist.handle_key_at(KeyCode::BackTab, KeyModifiers::SHIFT, 10, None);
    for ch in "keep".chars() {
        let _ = hist.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    let _ = hist.handle_key_at(KeyCode::Char('r'), KeyModifiers::CONTROL, 10, None);
    let _ = fixtures::render_state_buffer(&mut hist, 100, 30, true);
    let (ex, ey) = crumb_center(&hist, BreadcrumbTarget::ClosePromptHistoryToEditor);
    assert_eq!(
        send_left_click(&mut hist, ex, ey, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        hist.prompt_editor().is_some(),
        "clicking prompt segment returns from history to editor"
    );

    let _ = hist.handle_key_at(KeyCode::Char('r'), KeyModifiers::CONTROL, 10, None);
    let _ = fixtures::render_state_buffer(&mut hist, 100, 30, true);
    let (lx, ly) = crumb_center(&hist, BreadcrumbTarget::ClosePromptHistoryToList);
    assert_eq!(
        send_left_click(&mut hist, lx, ly, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        hist.prompt_history().is_none() && hist.prompt_editor().is_none(),
        "clicking first segment returns from history all the way to list"
    );
    assert!(hist.query.contains("keep"));

    let mut theme = fixture_state("settings.theme-picker");
    let _ = theme.handle_key_at(KeyCode::Down, KeyModifiers::NONE, 10, None);
    let _ = fixtures::render_state_buffer(&mut theme, 100, 30, true);
    let (bx, by) = crumb_center(&theme, BreadcrumbTarget::CloseSettingPicker);
    assert_eq!(
        send_left_click(&mut theme, bx, by, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(theme.setting_picker().is_none());
    assert!(
        theme.preview_theme_scheme().is_none(),
        "closing theme picker via breadcrumb restores theme"
    );

    let mut actions = fixture_state("actions.stop");
    let _ = fixtures::render_state_buffer(&mut actions, 100, 30, true);
    let (bx, by) = crumb_center(&actions, BreadcrumbTarget::CloseCardActions);
    assert_eq!(
        send_left_click(&mut actions, bx, by, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(actions.card_actions().is_none());

    let mut out_find = fixture_state("output.find");
    let _ = fixtures::render_state_buffer(&mut out_find, 100, 30, true);
    let (fx, fy) = crumb_center(&out_find, BreadcrumbTarget::OutputClearFind);
    assert_eq!(
        send_left_click(&mut out_find, fx, fy, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        !out_find.output_view().expect("output").find_active,
        "clicking output breadcrumb clears find first"
    );
    let _ = fixtures::render_state_buffer(&mut out_find, 100, 30, true);
    let (ox, oy) = crumb_center(&out_find, BreadcrumbTarget::OutputClose);
    assert_eq!(
        send_left_click(&mut out_find, ox, oy, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(out_find.output_view().is_none());
}

#[test]
fn input_field_modifiers_releases_drags_and_busy_states() {
    let t0 = Instant::now();

    let mut nav = fixture_state("agents.nav");
    let _ = fixtures::render_state_buffer(&mut nav, 100, 30, true);
    let input_rect = nav.frame_hits().input_field.expect("input field rect");
    assert_eq!(nav.input_mode, InputMode::Navigating);
    assert_eq!(
        send_left_click(&mut nav, input_rect.x + 1, input_rect.y, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(nav.input_mode, InputMode::Typing);
    assert_eq!(nav.cursor, nav.query.len());
    assert_eq!(
        send_left_click(&mut nav, input_rect.x + 1, input_rect.y, t0),
        None
    );

    let (x1, y1) = row_center(&nav, 1);
    for mods in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SHIFT,
    ] {
        assert_eq!(
            nav.handle_event(
                mouse_event(MouseEventKind::Down(MouseButton::Left), x1, y1, mods),
                10,
                Some(t0),
            ),
            None,
            "modified click {mods:?} must be ignored"
        );
        assert_eq!(
            nav.handle_event(
                mouse_event(MouseEventKind::ScrollDown, x1, y1, mods),
                10,
                Some(t0),
            ),
            None,
            "modified wheel {mods:?} must be ignored"
        );
    }
    for kind in [
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Moved,
        MouseEventKind::Down(MouseButton::Middle),
    ] {
        assert_eq!(
            nav.handle_event(mouse_event(kind, x1, y1, KeyModifiers::NONE), 10, Some(t0)),
            None,
            "event {kind:?} must be ignored"
        );
    }

    let mut act = fixture_state("commands.act-running");
    let _ = fixtures::render_state_buffer(&mut act, 60, 16, true);
    let (ax, ay) = row_center(&act, 1);
    assert_eq!(send_left_click(&mut act, ax, ay, t0), None);
    assert_eq!(send_wheel(&mut act, ax, ay, true, t0), None);
    let (tx, ty) = tab_center(&act, Mode::Cards);
    assert_eq!(send_left_click(&mut act, tx, ty, t0), None);
    assert_eq!(act.mode(), Mode::Commands);

    let mut out_run = fixture_state("output.running");
    let _ = fixtures::render_state_buffer(&mut out_run, 100, 30, true);
    let (tx, ty) = tab_center(&out_run, Mode::Cards);
    assert_eq!(
        send_left_click(&mut out_run, tx, ty, t0),
        None,
        "tab click is dropped while output command runs"
    );
    assert!(out_run.output_view().is_some());

    let mut launching = fixture_state("agents.closed-reopening");
    let _ = fixtures::render_state_buffer(&mut launching, 100, 30, true);
    let (lx, ly) = row_center(&launching, 0);
    assert_eq!(send_left_click(&mut launching, lx, ly, t0), None);
    let (tx, ty) = tab_center(&launching, Mode::New);
    assert_eq!(send_left_click(&mut launching, tx, ty, t0), None);
    assert_eq!(launching.mode(), Mode::Cards);
}

fn roster_from(handles: &[(&str, u32, AgentStatus)]) -> RoomRoster {
    let snap = live_agent_snapshot(handles);
    room_roster_with_root_at(&snap, snap.project_root.as_deref(), fixtures::fixture_now())
}

#[test]
fn click_guard_timing_retention_clearing_absent_row_resize_and_double_click() {
    let t0 = Instant::now();
    let mut state = PaletteState::new(Mode::Cards, Some(pane(99)), "rimz-7552");
    state.refresh_room_at(
        roster_from(&[
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
            ("gamma", 3, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let (x2, y2) = row_center(&state, 2);
    assert_eq!(state.entries()[2].id, "agent-gamma");

    let t1 = t0 + Duration::from_secs(1);
    state.refresh_room_at(
        roster_from(&[
            ("urgent", 4, AgentStatus::Waiting),
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
            ("gamma", 3, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t1), false);
    assert_eq!(
        state.frame_hits().hit_at(x2, y2),
        Some(HitTarget::Row(RowHitId::Entry("agent-beta".to_owned()))),
        "new frame moved agent-beta onto the row where agent-gamma used to be"
    );

    let t2 = t1 + Duration::from_millis(100);
    state.refresh_room_at(
        roster_from(&[
            ("urgent2", 5, AgentStatus::Waiting),
            ("urgent", 4, AgentStatus::Waiting),
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
            ("gamma", 3, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t2), false);
    assert_eq!(
        state.frame_hits().hit_at(x2, y2),
        Some(HitTarget::Row(RowHitId::Entry("agent-alpha".to_owned()))),
        "second auto move placed agent-alpha at that cell"
    );

    assert_eq!(
        send_left_click(&mut state, x2, y2, t1 + Duration::from_millis(399)),
        Some(KeyOutcome::Continue),
        "at 399 ms after first move, click must still hit frame 0's agent-gamma (not frame 1 or 2)"
    );
    assert_eq!(state.entries()[state.selected].id, "agent-gamma");

    assert_eq!(
        send_left_click(&mut state, x2, y2, t1 + Duration::from_millis(400)),
        Some(KeyOutcome::Continue),
        "at 400 ms after first move (even with a second move at +100 ms), guard must expire without extending"
    );
    assert_eq!(state.entries()[state.selected].id, "agent-alpha");

    let t3 = t1 + Duration::from_secs(2);
    state.refresh_room_at(
        roster_from(&[
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t3), true);

    let t4 = t3 + Duration::from_secs(1);
    state.refresh_room_at(
        roster_from(&[
            ("urgent3", 6, AgentStatus::Waiting),
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t4), false);
    let (ux0, uy0) = row_center(&state, 0);
    assert_eq!(
        send_left_click(&mut state, ux0, uy0, t4 + Duration::from_millis(20)),
        None,
        "before user_input paint, guard blocks newly inserted urgent3 cell"
    );
    let _ = fixtures::render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t4 + Duration::from_millis(50)),
        true,
    );
    assert_eq!(
        send_left_click(&mut state, ux0, uy0, t4 + Duration::from_millis(60)),
        Some(KeyOutcome::Continue),
        "user_input paint must clear the guard immediately"
    );
    assert_eq!(state.entries()[state.selected].id, "agent-urgent3");

    let _ = fixtures::render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t4 + Duration::from_millis(70)),
        true,
    );
    state.notice = Some(Notice {
        tone: NoticeTone::Warn,
        text: "keep me".to_owned(),
    });
    let (gone_x, gone_y) = row_center(&state, 2);
    assert_eq!(
        state.frame_hits().hit_at(gone_x, gone_y),
        Some(HitTarget::Row(RowHitId::Entry("agent-beta".to_owned())))
    );
    let t5 = t4 + Duration::from_secs(1);
    state.refresh_room_at(
        roster_from(&[
            ("urgent3", 6, AgentStatus::Waiting),
            ("alpha", 1, AgentStatus::Running),
            ("delta", 7, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t5), false);
    let selected_before = state.entries()[state.selected].id.clone();
    assert_eq!(
        send_left_click(&mut state, gone_x, gone_y, t5 + Duration::from_millis(100)),
        None,
        "clicking a departed row under guard must be a clean no-op and never select row 0 or replacement"
    );
    assert_eq!(state.entries()[state.selected].id, selected_before);
    assert!(
        state.notice.is_some(),
        "absent guarded row click must preserve notice"
    );
    assert_eq!(
        send_right_click(&mut state, gone_x, gone_y, t5 + Duration::from_millis(120)),
        None,
        "right-clicking a departed row under guard must also be a clean no-op"
    );
    assert!(state.card_actions().is_none());

    assert_eq!(
        state.handle_event(
            Event::Resize(90, 28),
            10,
            Some(t5 + Duration::from_millis(150))
        ),
        None
    );
    let _ = fixtures::render_state_buffer_at(
        &mut state,
        90,
        28,
        true,
        Some(t5 + Duration::from_millis(160)),
        false,
    );
    let (new_x2, new_y2) = row_center(&state, 2);
    assert_eq!(
        send_left_click(&mut state, new_x2, new_y2, t5 + Duration::from_millis(170)),
        Some(KeyOutcome::Continue),
        "Resize must clear the guard and its redraw must not re-arm one"
    );
    assert_eq!(state.entries()[state.selected].id, "agent-delta");

    let mut dbl = PaletteState::new(Mode::Cards, Some(pane(99)), "rimz-7552");
    dbl.refresh_room_at(
        roster_from(&[
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut dbl, 100, 30, true, Some(t0), false);
    let (bx, by) = row_center(&dbl, 1);
    assert_eq!(
        send_left_click(&mut dbl, bx, by, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(dbl.entries()[dbl.selected].id, "agent-beta");
    let t_move = t0 + Duration::from_millis(20);
    dbl.refresh_room_at(
        roster_from(&[
            ("urgent", 4, AgentStatus::Waiting),
            ("alpha", 1, AgentStatus::Running),
            ("beta", 2, AgentStatus::Running),
        ]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut dbl, 100, 30, true, Some(t_move), false);
    assert_eq!(
        send_left_click(&mut dbl, bx, by, t0 + Duration::from_millis(450)),
        Some(KeyOutcome::Continue),
        "second click after guard expires on shifted row must select the new row and never double-click"
    );
    assert_eq!(dbl.entries()[dbl.selected].id, "agent-alpha");
}

#[test]
fn click_guard_arms_across_all_eight_non_input_triggers() {
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_secs(1);

    let mut closed_state = PaletteState::new(Mode::Cards, Some(pane(99)), "rimz-7552");
    closed_state.refresh_room_at(
        roster_from(&[("alpha", 1, AgentStatus::Running)]),
        true,
        fixtures::fixture_now(),
    );
    let _ = fixtures::render_state_buffer_at(&mut closed_state, 100, 30, true, Some(t0), false);
    let closed_fixture = fixture_state("agents.closed-seat");
    let closed_rows = match closed_fixture.closed_state() {
        ClosedState::Ready(rows) => rows.clone(),
        other => panic!("expected Ready closed rows, got {other:?}"),
    };
    assert!(closed_state.set_closed_state(ClosedState::Ready(closed_rows)));
    let _ = fixtures::render_state_buffer_at(&mut closed_state, 100, 30, true, Some(t1), false);
    let closed_hit_idx = closed_state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| matches!(&r.id, RowHitId::Entry(id) if id.starts_with("closed:")))
        .expect("closed row hit");
    let (clx, cly) = row_center(&closed_state, closed_hit_idx);
    assert_eq!(
        send_left_click(&mut closed_state, clx, cly, t1 + Duration::from_millis(100)),
        None,
        "trigger 2 (CLOSED arriving): click on newly appeared CLOSED row inside 400 ms must be inert"
    );
    assert_eq!(
        send_left_click(&mut closed_state, clx, cly, t1 + Duration::from_millis(400)),
        Some(KeyOutcome::Continue),
        "trigger 2 (CLOSED arriving): click after 400 ms selects the CLOSED row"
    );

    let team_card = super::actions_test_card(
        "c-team",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut for_pending = PaletteState::new(Mode::Commands, Some(pane(2)), "rimz-7552");
    for_pending.with_settings(
        QUICK_SETTINGS
            .iter()
            .map(|q| (q, CurrentValue::Unset))
            .collect(),
    );
    for_pending.with_command_history(Vec::new());
    for_pending.ensure_commands_loaded(fixtures::fixture_now());
    for_pending.refresh(vec![team_card], true);
    assert_eq!(for_pending.pending_team_seat_load(), Some("forge"));
    let _ = fixtures::render_state_buffer_at(&mut for_pending, 100, 30, true, Some(t0), false);
    let before_row1 = for_pending.frame_hits().list_rows[1].id.clone();
    let (tx1, ty1) = row_center(&for_pending, 1);
    assert!(for_pending.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
            "reviewer".to_owned(),
        ])),
    ));
    let _ = fixtures::render_state_buffer_at(&mut for_pending, 100, 30, true, Some(t1), false);
    assert_ne!(
        for_pending.frame_hits().list_rows[1].id,
        before_row1,
        "late team-seat load must insert Continue into FOR ahead of pre-load row 1"
    );
    assert_eq!(
        send_left_click(&mut for_pending, tx1, ty1, t1 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue),
        "trigger 3 (late team-seat load): click inside 400 ms hits pre-load FOR row 1, not newly inserted Continue"
    );
    if let RowHitId::Entry(id) = before_row1 {
        assert_eq!(for_pending.entries()[for_pending.selected].id, id);
    }

    let mut outcome_state = fixture_state("agents.populated");
    let _ = fixtures::render_state_buffer_at(&mut outcome_state, 100, 30, true, Some(t0), false);
    let focus_card = outcome_state.entries()[0].id.clone();
    let report = ContinueReport {
        team: "forge".to_owned(),
        lane: "main".to_owned(),
        opener_label: "forge".to_owned(),
        kind: ContinueRunKind::Continue,
        seats: vec![
            ContinueSeatOutcome {
                seat: "forge.coder".to_owned(),
                focus_target: ContinueFocusTarget::team_seat("forge", "coder", "main")
                    .with_receipt_id(Some(focus_card)),
                kind: SeatOutcomeKind::Resumed,
            },
            ContinueSeatOutcome::was_live("forge", "scout", "main"),
        ],
        stop: ContinueStopKind::Completed,
    };
    outcome_state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(report)));
    let _ = fixtures::render_state_buffer_at(&mut outcome_state, 100, 30, true, Some(t1), false);
    let (ox1, oy1) = row_center(&outcome_state, 1);
    assert_eq!(
        send_left_click(
            &mut outcome_state,
            ox1,
            oy1,
            t1 + Duration::from_millis(100)
        ),
        None,
        "trigger 4 (ContinueOutcome replacing list): click inside 400 ms must be inert"
    );
    assert_eq!(
        send_left_click(
            &mut outcome_state,
            ox1,
            oy1,
            t1 + Duration::from_millis(450)
        ),
        Some(KeyOutcome::Continue),
        "trigger 4 (ContinueOutcome replacing list): click after 400 ms selects outcome row"
    );

    let mut ask_state = fixture_state("new.profiles");
    let _ = fixtures::render_state_buffer_at(&mut ask_state, 100, 30, true, Some(t0), false);
    let form_hit = ask_state
        .frame_hits()
        .form_rows
        .first()
        .expect("New form row")
        .clone();
    ask_state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t1),
    );
    let _ = fixtures::render_state_buffer_at(&mut ask_state, 100, 30, true, Some(t1), false);
    let yes_idx = ask_state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| r.id == RowHitId::LaunchAsk(AskChoice::Accept))
        .expect("yes row");
    let (yx, yy) = row_center(&ask_state, yes_idx);
    assert_eq!(
        send_left_click(
            &mut ask_state,
            form_hit.columns.start,
            form_hit.rows.start,
            t1 + Duration::from_millis(100),
        ),
        None,
        "trigger 5 (LaunchAsk): click where form row was inside 400 ms does nothing"
    );
    assert_eq!(
        send_left_click(&mut ask_state, yx, yy, t1 + Duration::from_millis(100)),
        None,
        "trigger 5 (LaunchAsk): click on yes inside 400 ms does nothing"
    );
    assert_eq!(
        ask_state.launch_ask().expect("ask").selected,
        AskChoice::Decline
    );
    assert_eq!(
        send_left_click(&mut ask_state, yx, yy, t1 + Duration::from_millis(450)),
        Some(KeyOutcome::Continue),
        "trigger 5 (LaunchAsk): click on yes after 400 ms selects yes without answering"
    );
    assert_eq!(
        ask_state.launch_ask().expect("ask").selected,
        AskChoice::Accept
    );

    let now_ts = fixtures::fixture_now();
    let recent = vec![rimz::command_history::CommandUse {
        argv: vec!["stats".to_owned(), "--window".to_owned(), "week".to_owned()],
        count: 5,
        first_used: now_ts,
        last_used: now_ts,
        current_score: 10.0,
    }];
    let cache = Arc::new(CommandCatalogCache::build(
        rimz::config::keys::RoomKeymap::default(),
    ));
    let keys = Arc::new(KeysData::from_machine(&MachineConfig::default()));
    let mut cat_state = open_palette_state(SeedMode::Commands, None, "rimz-7552");
    cat_state.with_settings(
        QUICK_SETTINGS
            .iter()
            .map(|q| (q, CurrentValue::Unset))
            .collect(),
    );
    cat_state.with_command_history(recent);
    cat_state.refresh_room_at(RoomRoster::default(), true, now_ts);
    cat_state.ensure_commands_loaded(now_ts);
    let _ = fixtures::render_state_buffer_at(&mut cat_state, 100, 30, true, Some(t0), false);
    let stale_gen = cat_state.keys_generation();
    let before_row0_id = match &cat_state.frame_hits().list_rows[0].id {
        RowHitId::Entry(id) => id.clone(),
        other => panic!("expected Entry, got {other:?}"),
    };
    let (cx0, cy0) = row_center(&cat_state, 0);
    cat_state.with_keys_data(KeysData::from_machine(&MachineConfig::default()));
    assert!(
        matches!(
            cat_state.finish_catalog_load(Arc::clone(&cache), Arc::clone(&keys), stale_gen),
            CatalogLoadApply::StaleKeymap(_)
        ),
        "stale keymap result returns StaleKeymap for retry"
    );
    let fresh_gen = cat_state.keys_generation();
    assert!(matches!(
        cat_state.finish_catalog_load(cache, keys, fresh_gen),
        CatalogLoadApply::Applied { dirty: true }
    ));
    let _ = fixtures::render_state_buffer_at(&mut cat_state, 100, 30, true, Some(t1), false);
    assert_ne!(
        cat_state.frame_hits().list_rows[0].id,
        RowHitId::Entry(before_row0_id.clone()),
        "late RECENT/catalog must push the pre-load row 0 down"
    );
    assert_eq!(
        send_left_click(&mut cat_state, cx0, cy0, t1 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue),
        "trigger 6 (late catalog/RECENT): click inside 400 ms hits pre-load row 0"
    );
    assert_eq!(cat_state.entries()[cat_state.selected].id, before_row0_id);

    let mut comp_state = fixture_state("commands.catalog");
    for ch in "loop logs".chars() {
        comp_state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    comp_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let (req_id, _) = comp_state
        .take_pending_command_completer()
        .expect("pending completer");
    let _ = fixtures::render_state_buffer_at(&mut comp_state, 100, 30, true, Some(t0), false);
    assert!(comp_state.frame_hits().list_rows.is_empty());
    assert!(
        comp_state.apply_command_completer_result(CommandCompleterResult {
            request_id: req_id,
            outcome: Ok(vec![
                CompleteCandidate {
                    value: "nightly".to_owned(),
                    help: Some("nightly task".to_owned()),
                    hidden: false,
                },
                CompleteCandidate {
                    value: "triage".to_owned(),
                    help: Some("triage task".to_owned()),
                    hidden: false,
                },
            ]),
        })
    );
    let _ = fixtures::render_state_buffer_at(&mut comp_state, 100, 30, true, Some(t1), false);
    let (cpx1, cpy1) = row_center(&comp_state, 1);
    assert_eq!(
        send_left_click(&mut comp_state, cpx1, cpy1, t1 + Duration::from_millis(100)),
        None,
        "trigger 7 (completer candidates arriving): click inside 400 ms must be inert"
    );
    assert_eq!(
        send_left_click(&mut comp_state, cpx1, cpy1, t1 + Duration::from_millis(450)),
        Some(KeyOutcome::Continue),
        "trigger 7 (completer candidates arriving): click after 400 ms selects candidate"
    );

    let mut reload_state = fixture_state("commands.catalog");
    let _ = fixtures::render_state_buffer_at(&mut reload_state, 100, 30, true, Some(t0), false);
    let pre_reload_row0 = match &reload_state.frame_hits().list_rows[0].id {
        RowHitId::Entry(id) => id.clone(),
        other => panic!("expected Entry, got {other:?}"),
    };
    let (rlx0, rly0) = row_center(&reload_state, 0);
    let room_style = QUICK_SETTINGS
        .iter()
        .find(|s| s.key == "room.style")
        .expect("room.style setting");
    reload_state.begin_setting_write(PendingSettingWrite {
        setting: room_style,
        display_value: "native".to_owned(),
        is_unset: false,
    });
    reload_state.finish_act(ActOutcome::Success);
    let _ = fixtures::render_state_buffer_at(&mut reload_state, 100, 30, true, Some(t1), false);
    assert!(
        reload_state
            .frame_hits()
            .list_rows
            .iter()
            .any(|r| r.id == RowHitId::Entry("setting:reload".to_owned())),
        "finish_act must insert reload row"
    );
    let _ = send_left_click(
        &mut reload_state,
        rlx0,
        rly0,
        t1 + Duration::from_millis(100),
    );
    assert_eq!(
        reload_state.entries()[reload_state.selected].id,
        pre_reload_row0,
        "trigger 8 (reload row insertion): click at row 0 inside 400 ms hits pre-reload row, not newly inserted reload row"
    );
}
