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
use super::super::command_form::{CommandCompleterResult, CommandFormFieldId, CommandPickerKind};
use super::super::commands::CommandCatalogCache;
use super::super::keys::{KeysData, build_key_entries};
use super::super::launch::{
    ContinueFocusTarget, ContinueReason, ContinueReport, ContinueRunKind, ContinueSeatOutcome,
    ContinueStopKind, FoldedHistory, SeatOutcomeKind,
};
use super::super::model::{
    AskChoice, CatalogLoadApply, ClosedState, KeyOutcome, LaunchChildOutcome, Notice, NoticeTone,
    PaletteEvent, PaletteState, RefusalOption, RoomRoster, room_roster_with_root_at,
};
use super::super::mouse::{BreadcrumbTarget, FormRowTarget, HitTarget, RowHitId, WheelZoneKind};
use super::super::new_draft::{LaunchingSummary, PreviewTrigger};
use super::super::output::ActOutcome;
use super::super::picker::{FormField, PickerChoice};
use super::super::prompt_editor::PromptHistoryId;
use super::super::settings::PendingSettingWrite;
use super::super::tab_select::{self, TabSelectEndpoint};
use super::super::ui::PaletteTheme;
use super::super::{
    LoopDriver, Mode, PaletteArgs, SeedMode, accepted_opener, open_palette_state, reopen_tab,
    resolve_palette_panes,
};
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
fn frame_hits_records_tiling_tabs_and_skips_room() {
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
        Some(HitTarget::Tab(Mode::Cards)),
        "gap after a full-width tab must join the target on its left"
    );
    assert_eq!(
        hits.hit_at(ax + 9, ay),
        Some(HitTarget::Tab(Mode::New)),
        "next tab target must start immediately after the gap with no dead cell"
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
        4,
        "at 32 columns shrunk inactive tabs keep all four tabs clickable"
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

#[test]
fn open_picker_muted_pane_row_is_not_pickable() {
    let mut state = fixture_state("new.open-picker-no-opener");
    let query = state.query.clone();
    let buf = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let (x, y) = find_text_cell(&buf, "no pane to split from here").expect("muted pane row");
    assert_eq!(state.frame_hits().hit_at(x, y), None);
    let (lx, ly) = find_text_cell(&buf, "new pane ").expect("muted pane label");
    assert_eq!(state.frame_hits().hit_at(lx, ly), None);
    send_left_click(&mut state, lx, ly, Instant::now());
    assert_eq!(state.query, query);
    let after = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(after.contains("› open:"), "{after}");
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
    let _ = fixtures::render_state_buffer(&mut picker, 100, 30, true);
    let (bx, by) = crumb_center(&picker, BreadcrumbTarget::CloseNewField);
    assert_eq!(
        send_left_click(&mut picker, bx, by, t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        picker.field.is_none(),
        "breadcrumb click closes New picker in one click"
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

    let mut state = fixture_state("agents.populated");
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let input_rect = state
        .frame_hits()
        .input_field
        .expect("input field rect")
        .rect;
    assert_eq!(
        send_left_click(&mut state, input_rect.x + 1, input_rect.y, t0),
        None
    );

    let (x1, y1) = row_center(&state, 1);
    for mods in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SHIFT,
    ] {
        assert_eq!(
            state.handle_event(
                mouse_event(MouseEventKind::Down(MouseButton::Left), x1, y1, mods),
                10,
                Some(t0),
            ),
            None,
            "modified click {mods:?} must be ignored"
        );
        assert_eq!(
            state.handle_event(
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
            state.handle_event(mouse_event(kind, x1, y1, KeyModifiers::NONE), 10, Some(t0)),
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
            cat_state.finish_catalog_load(Arc::clone(&cache), stale_gen),
            CatalogLoadApply::StaleKeymap
        ),
        "stale keymap result returns StaleKeymap for retry"
    );
    let fresh_gen = cat_state.keys_generation();
    assert!(matches!(
        cat_state.finish_catalog_load(cache, fresh_gen),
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

fn form_row_center(state: &PaletteState, target: &FormRowTarget) -> (u16, u16) {
    let hit = state
        .frame_hits()
        .form_rows
        .iter()
        .find(|row| &row.target == target)
        .unwrap_or_else(|| panic!("missing form row {target:?}"));
    (hit.columns.start + 1, hit.rows.start)
}

fn wheel_zone_center(state: &PaletteState, kind: WheelZoneKind) -> (u16, u16) {
    let zone = state
        .frame_hits()
        .wheel_zones
        .iter()
        .find(|z| z.kind == kind)
        .unwrap_or_else(|| panic!("missing wheel zone {kind:?}"));
    (
        zone.rect.x + zone.rect.width / 2,
        zone.rect.y + zone.rect.height / 2,
    )
}

fn send_horiz_wheel(
    state: &mut PaletteState,
    x: u16,
    y: u16,
    right: bool,
    modifiers: KeyModifiers,
    now: Instant,
) -> Option<KeyOutcome> {
    let kind = if right {
        MouseEventKind::ScrollRight
    } else {
        MouseEventKind::ScrollLeft
    };
    state.handle_event(mouse_event(kind, x, y, modifiers), 10, Some(now))
}

#[test]
fn new_form_row_click_opens_switches_commits_and_skips_active_or_non_editable() {
    let t0 = Instant::now();
    let mut state = fixture_state("new.profiles");
    state.notice = Some(Notice {
        tone: NoticeTone::Warn,
        text: "keep unless edited".to_owned(),
    });
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);

    let (title_x, title_y) = find_text_cell(&buf, "brainstormer").expect("profile title");
    assert_eq!(
        send_left_click(&mut state, title_x, title_y, t0),
        None,
        "clicking a non-editable details row must be inert"
    );
    assert!(
        state.notice.is_some(),
        "inert details click must preserve active notice"
    );

    let (mx, my) = form_row_center(&state, &FormRowTarget::NewField(FormField::Model));
    assert_eq!(
        send_left_click(&mut state, mx, my, t0 + Duration::from_millis(50)),
        Some(KeyOutcome::Continue),
        "clicking model form row must open the model picker"
    );
    assert_eq!(state.active_form_field(), Some(FormField::Model));
    assert!(
        state.notice.is_none(),
        "P13: opening a form field by click must clear transient notice"
    );

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    state.notice = Some(Notice {
        tone: NoticeTone::Warn,
        text: "still active".to_owned(),
    });
    let (mx2, my2) = form_row_center(&state, &FormRowTarget::NewField(FormField::Model));
    assert_eq!(
        send_left_click(&mut state, mx2, my2, t0 + Duration::from_millis(100)),
        None,
        "clicking the already-open form row must be inert"
    );
    assert!(
        state.notice.is_some(),
        "clicking the already-open form row must preserve active notice"
    );

    let neon_idx = state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| {
            matches!(
                &r.id,
                RowHitId::NewPicker(FormField::Model, PickerChoice::ModelEntry(name))
                    if name == "neon"
            )
        })
        .expect("neon model row");
    let (nx, ny) = row_center(&state, neon_idx);
    assert_eq!(
        send_left_click(&mut state, nx, ny, t0 + Duration::from_millis(150)),
        Some(KeyOutcome::Continue)
    );
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);

    let (ex, ey) = form_row_center(&state, &FormRowTarget::NewField(FormField::Effort));
    assert_eq!(
        send_left_click(&mut state, ex, ey, t0 + Duration::from_millis(200)),
        Some(KeyOutcome::Continue),
        "clicking another form row while a picker is dirty must commit and switch"
    );
    assert_eq!(state.active_form_field(), Some(FormField::Effort));
    assert!(
        state.query.contains("--model neon"),
        "switching away from model picker must commit the touched model choice; query={}",
        state.query
    );

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (px, py) = form_row_center(&state, &FormRowTarget::NewField(FormField::Prompt));
    assert_eq!(
        send_left_click(&mut state, px, py, t0 + Duration::from_millis(250)),
        Some(KeyOutcome::Continue),
        "clicking prompt form row must open the prompt editor"
    );
    assert_eq!(state.active_form_field(), Some(FormField::Prompt));
    assert!(state.prompt_editor().is_some());

    for ch in "check auth".chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (wx, wy) = form_row_center(&state, &FormRowTarget::NewField(FormField::Where));
    assert_eq!(
        send_left_click(&mut state, wx, wy, t0 + Duration::from_millis(300)),
        Some(KeyOutcome::Continue),
        "clicking where form row while prompt editor is open must commit prompt and switch"
    );
    assert!(state.prompt_editor().is_none());
    assert_eq!(state.active_form_field(), Some(FormField::Where));
    assert!(
        state.query.contains("check auth"),
        "prompt edits must be committed before switching; query={}",
        state.query
    );
}

#[test]
fn commands_form_row_click_opens_switches_commits_and_excludes_more_options_count() {
    let t0 = Instant::now();
    let mut state = fixture_state("commands.fresh");
    for ch in "stats".chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);

    let window_target = FormRowTarget::CommandField(CommandFormFieldId::Arg("window".to_owned()));
    let flags_target = FormRowTarget::CommandField(CommandFormFieldId::Flags);
    let (wx, wy) = form_row_center(&state, &window_target);
    assert_eq!(
        send_left_click(&mut state, wx, wy, t0),
        Some(KeyOutcome::Continue),
        "clicking window form row in Commands must open its picker"
    );
    assert_eq!(
        state.command_field().map(|f| &f.field_id),
        Some(&CommandFormFieldId::Arg("window".to_owned()))
    );

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (wx2, wy2) = form_row_center(&state, &window_target);
    assert_eq!(
        send_left_click(&mut state, wx2, wy2, t0 + Duration::from_millis(50)),
        None,
        "clicking the already-open Commands form row must be inert"
    );

    let week_idx = state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| matches!(&r.id, RowHitId::CommandPicker(_, id) if id.value == "week"))
        .expect("week option");
    let (wkx, wky) = row_center(&state, week_idx);
    assert_eq!(
        send_left_click(&mut state, wkx, wky, t0 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue)
    );
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);

    let (fx, fy) = form_row_center(&state, &flags_target);
    assert_eq!(
        send_left_click(&mut state, fx, fy, t0 + Duration::from_millis(150)),
        Some(KeyOutcome::Continue),
        "clicking flags form row while window is dirty must commit --window week and open flags"
    );
    assert!(
        state.query.contains("--window week"),
        "switching Commands form rows must commit touched option; query={}",
        state.query
    );
    assert_eq!(
        state.command_field().map(|f| &f.kind),
        Some(&CommandPickerKind::Flags)
    );

    let mut target_state = fixture_state("commands.fit-failed");
    let _ = fixtures::render_state_buffer(&mut target_state, 100, 30, true);
    let merged_hit = target_state
        .frame_hits()
        .form_rows
        .first()
        .expect("merged target form row")
        .clone();
    assert_eq!(
        send_left_click(
            &mut target_state,
            merged_hit.columns.start + 1,
            merged_hit.rows.start,
            t0 + Duration::from_millis(200),
        ),
        Some(KeyOutcome::Continue),
        "clicking merged target form row must open the live-card picker"
    );
    assert!(target_state.command_field().is_some());

    let mut more_state = fixture_state("commands.catalog");
    for ch in "loop add".chars() {
        more_state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    let buf = fixtures::render_state_buffer(&mut more_state, 100, 30, true);
    let more_hit = more_state
        .frame_hits()
        .form_rows
        .iter()
        .find(|r| r.target == FormRowTarget::CommandField(CommandFormFieldId::MoreOptions))
        .expect("+ option form row")
        .clone();
    let (count_x, count_y) = find_text_cell_on_row(&buf, more_hit.rows.start, " more")
        .expect("right-aligned N more count");
    assert_eq!(
        more_state.frame_hits().hit_at(count_x + 1, count_y),
        None,
        "right-aligned N more count text must not be inside the + option hit box"
    );
    assert_eq!(
        send_left_click(
            &mut more_state,
            count_x + 1,
            count_y,
            t0 + Duration::from_millis(250)
        ),
        None,
        "clicking right-aligned N more count must be inert"
    );
    assert!(more_state.command_field().is_none());

    assert_eq!(
        send_left_click(
            &mut more_state,
            more_hit.columns.start + 1,
            more_hit.rows.start,
            t0 + Duration::from_millis(300),
        ),
        Some(KeyOutcome::Continue),
        "clicking + option label must open MoreOptions picker"
    );
    assert_eq!(
        more_state.command_field().map(|f| &f.kind),
        Some(&CommandPickerKind::MoreOptions)
    );
}

#[test]
fn strip_click_opens_or_cycles_tab_fields_only_when_strip_starts_with_tab_glyph() {
    let t0 = Instant::now();

    let mut new_state = fixture_state("new.profiles");
    let _ = fixtures::render_state_buffer(&mut new_state, 60, 16, true);
    let strip = new_state.frame_hits().strip.expect("New S strip");
    assert!(strip.opens_tab);
    assert_eq!(
        send_left_click(&mut new_state, strip.rect.x + 2, strip.rect.y, t0),
        Some(KeyOutcome::Continue),
        "clicking New ⇥ strip must open the first form field"
    );
    assert_eq!(new_state.active_form_field(), Some(FormField::Model));

    let _ = fixtures::render_state_buffer(&mut new_state, 60, 16, true);
    let strip2 = new_state.frame_hits().strip.expect("New picker S strip");
    assert!(strip2.opens_tab);
    assert_eq!(
        send_left_click(
            &mut new_state,
            strip2.rect.x + 2,
            strip2.rect.y,
            t0 + Duration::from_millis(100),
        ),
        Some(KeyOutcome::Continue),
        "clicking New ⇥ strip while a field is open must cycle to the next field"
    );
    assert_ne!(new_state.active_form_field(), Some(FormField::Model));
    assert!(new_state.active_form_field().is_some());

    let mut cmd_state = fixture_state("commands.catalog");
    for ch in "stats --window week".chars() {
        cmd_state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    let _ = fixtures::render_state_buffer(&mut cmd_state, 60, 16, true);
    let cmd_strip = cmd_state.frame_hits().strip.expect("Commands S strip");
    assert!(cmd_strip.opens_tab);
    assert_eq!(
        send_left_click(&mut cmd_state, cmd_strip.rect.x + 2, cmd_strip.rect.y, t0),
        Some(KeyOutcome::Continue),
        "clicking Commands ⇥ strip must open the first argument field"
    );
    let first_field = cmd_state
        .command_field()
        .map(|f| f.field_id.clone())
        .expect("opened command field");

    let _ = fixtures::render_state_buffer(&mut cmd_state, 60, 16, true);
    let cmd_strip2 = cmd_state
        .frame_hits()
        .strip
        .expect("Commands picker S strip");
    assert_eq!(
        send_left_click(
            &mut cmd_state,
            cmd_strip2.rect.x + 2,
            cmd_strip2.rect.y,
            t0 + Duration::from_millis(100),
        ),
        Some(KeyOutcome::Continue),
        "clicking Commands ⇥ strip while a field is open must cycle to the next field"
    );
    assert_ne!(
        cmd_state.command_field().map(|f| f.field_id.clone()),
        Some(first_field)
    );

    let mut cards_state = fixture_state("agents.populated");
    cards_state.notice = None;
    let _ = fixtures::render_state_buffer(&mut cards_state, 60, 16, true);
    let cards_strip = cards_state.frame_hits().strip.expect("Cards S strip");
    assert!(!cards_strip.opens_tab);
    assert_eq!(
        send_left_click(
            &mut cards_state,
            cards_strip.rect.x + 2,
            cards_strip.rect.y,
            t0,
        ),
        None,
        "clicking Cards non-⇥ strip must be inert"
    );
    assert!(cards_state.card_actions().is_none());

    let mut keys_state = fixture_state("keys.list");
    let _ = fixtures::render_state_buffer(&mut keys_state, 60, 16, true);
    let keys_strip = keys_state.frame_hits().strip.expect("Keys S strip");
    assert!(!keys_strip.opens_tab);
    assert_eq!(
        send_left_click(
            &mut keys_state,
            keys_strip.rect.x + 2,
            keys_strip.rect.y,
            t0
        ),
        None,
        "clicking Keys non-⇥ strip must be inert"
    );
}

#[test]
fn output_view_wheel_scrolls_three_lines_handles_follow_horiz_and_running_guard() {
    let t0 = Instant::now();
    let mut done = fixture_state("output.done");
    let _ = fixtures::render_state_buffer(&mut done, 100, 30, true);
    let (ox, oy) = wheel_zone_center(&done, WheelZoneKind::OutputView);

    assert_eq!(
        send_wheel(&mut done, ox, oy, false, t0),
        None,
        "wheel up at top of exited output must be a no-op"
    );
    assert_eq!(
        send_wheel(&mut done, ox, oy, true, t0 + Duration::from_millis(20)),
        Some(KeyOutcome::Continue),
        "wheel down on exited output must scroll 3 lines"
    );
    assert_eq!(done.output_view().expect("output").scroll.offset, 3);
    assert_eq!(
        send_wheel(&mut done, ox, oy, true, t0 + Duration::from_millis(40)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(done.output_view().expect("output").scroll.offset, 6);
    assert_eq!(
        send_wheel(&mut done, ox, oy, false, t0 + Duration::from_millis(60)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(done.output_view().expect("output").scroll.offset, 3);
    assert!(
        !done.output_view().expect("output").follow,
        "exited output must never set follow"
    );

    for step in 0..20 {
        let _ = send_wheel(
            &mut done,
            ox,
            oy,
            true,
            t0 + Duration::from_millis(100 + step * 10),
        );
    }
    assert!(
        !done.output_view().expect("output").follow,
        "wheeling to bottom of exited output must leave follow false"
    );

    assert_eq!(
        send_horiz_wheel(
            &mut done,
            ox,
            oy,
            true,
            KeyModifiers::NONE,
            t0 + Duration::from_secs(1)
        ),
        None,
        "horizontal wheel must be inert while wrap is on"
    );

    let mut nowrap = fixture_state("output.nowrap");
    let _ = fixtures::render_state_buffer(&mut nowrap, 100, 30, true);
    let (nx, ny) = wheel_zone_center(&nowrap, WheelZoneKind::OutputView);
    assert_eq!(
        send_horiz_wheel(
            &mut nowrap,
            nx,
            ny,
            true,
            KeyModifiers::CONTROL,
            t0 + Duration::from_secs(1),
        ),
        None,
        "Ctrl-modified horizontal wheel must be ignored"
    );
    assert_eq!(
        send_horiz_wheel(
            &mut nowrap,
            nx,
            ny,
            true,
            KeyModifiers::NONE,
            t0 + Duration::from_secs(1),
        ),
        Some(KeyOutcome::Continue),
        "horizontal wheel right with wrap off must advance by 8 columns"
    );
    assert_eq!(nowrap.output_view().expect("nowrap").horiz_scroll, 8);
    assert_eq!(
        send_horiz_wheel(
            &mut nowrap,
            nx,
            ny,
            true,
            KeyModifiers::SHIFT,
            t0 + Duration::from_secs(1),
        ),
        None,
        "Shift-modified horizontal wheel must be ignored"
    );
    assert_eq!(
        send_horiz_wheel(
            &mut nowrap,
            nx,
            ny,
            true,
            KeyModifiers::ALT,
            t0 + Duration::from_secs(1),
        ),
        None,
        "Alt-modified horizontal wheel must be ignored"
    );
    assert_eq!(nowrap.output_view().expect("nowrap").horiz_scroll, 8);
    assert_eq!(
        send_horiz_wheel(
            &mut nowrap,
            nx,
            ny,
            false,
            KeyModifiers::NONE,
            t0 + Duration::from_secs(1),
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(nowrap.output_view().expect("nowrap").horiz_scroll, 0);

    let mut running = fixture_state("output.running");
    let tall_lines: Vec<String> = (1..=45)
        .map(|i| format!("2026-04-17T18:10:{i:02}Z event row #{i}"))
        .collect();
    running
        .output_view_mut()
        .expect("running output")
        .set_lines_for_test(tall_lines, 0);
    let _ = fixtures::render_state_buffer(&mut running, 100, 30, true);
    let (rx, ry) = wheel_zone_center(&running, WheelZoneKind::OutputView);
    let (tab_x, tab_y) = tab_center(&running, Mode::Cards);
    assert!(running.output_view().expect("running").follow);
    let bottom_offset = running.output_view().expect("running").scroll.offset;
    assert!(
        bottom_offset >= 6,
        "tall running output must have scroll room"
    );

    assert_eq!(
        send_left_click(&mut running, tab_x, tab_y, t0),
        None,
        "clicking a tab while output is running must be ignored"
    );
    assert_eq!(
        send_left_click(&mut running, rx, ry, t0),
        None,
        "clicking running output body must be ignored"
    );
    assert_eq!(
        send_right_click(&mut running, rx, ry, t0),
        None,
        "right-clicking running output body must be ignored"
    );

    assert_eq!(
        send_wheel(&mut running, rx, ry, false, t0 + Duration::from_millis(50)),
        Some(KeyOutcome::Continue),
        "wheel up on running output must scroll up 3 lines and stop following"
    );
    assert!(!running.output_view().expect("running").follow);
    assert_eq!(
        running.output_view().expect("running").scroll.offset,
        bottom_offset - 3
    );

    for _ in 0..3 {
        running.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    }
    assert_eq!(
        running.output_view().expect("running").scroll.offset,
        bottom_offset
    );
    assert!(
        !running.output_view().expect("running").follow,
        "keyboard Down reaching bottom must keep existing non-follow behavior"
    );

    assert_eq!(
        send_wheel(&mut running, rx, ry, false, t0 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_wheel(&mut running, rx, ry, true, t0 + Duration::from_millis(120)),
        Some(KeyOutcome::Continue),
        "wheel down reaching the last line on running output must resume following"
    );
    assert_eq!(
        running.output_view().expect("running").scroll.offset,
        bottom_offset
    );
    assert!(running.output_view().expect("running").follow);

    let mut short_running = fixture_state("output.running");
    let _ = fixtures::render_state_buffer(&mut short_running, 100, 30, true);
    let (sx, sy) = wheel_zone_center(&short_running, WheelZoneKind::OutputView);
    assert!(short_running.output_view().expect("short running").follow);
    assert_eq!(
        send_wheel(&mut short_running, sx, sy, false, t0),
        Some(KeyOutcome::Continue),
        "wheel up on short running output must stop following"
    );
    assert!(!short_running.output_view().expect("short running").follow);
    assert_eq!(
        send_wheel(
            &mut short_running,
            sx,
            sy,
            true,
            t0 + Duration::from_millis(50)
        ),
        Some(KeyOutcome::Continue),
        "wheel down on short running output must resume following"
    );
    assert!(short_running.output_view().expect("short running").follow);
}

#[test]
fn plan_view_wheel_scrolls_three_lines_and_clicks_are_inert() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_MOUSE_PLAN_WHEEL";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(
            "cli::palette::tests::mouse::plan_view_wheel_scrolls_three_lines_and_clicks_are_inert",
            CASE_ENV,
            "1",
        );
        return;
    }
    let t0 = Instant::now();
    let mut plan = fixture_state("plan_view");
    let _ = fixtures::render_state_buffer(&mut plan, 60, 16, true);
    let (px, py) = wheel_zone_center(&plan, WheelZoneKind::PlanView);
    assert_eq!(
        send_left_click(&mut plan, px, py, t0),
        None,
        "clicks inside plan view must be inert"
    );
    assert_eq!(
        send_wheel(&mut plan, px, py, false, t0),
        None,
        "wheel up at top of plan view must be a no-op"
    );
    assert_eq!(
        send_wheel(&mut plan, px, py, true, t0 + Duration::from_millis(20)),
        Some(KeyOutcome::Continue),
        "wheel down on plan view must scroll 3 lines"
    );
    assert_eq!(plan.plan_view().expect("plan").scroll.offset, 3);
    assert_eq!(
        send_wheel(&mut plan, px, py, false, t0 + Duration::from_millis(40)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(plan.plan_view().expect("plan").scroll.offset, 0);

    let mut loading = fixture_state("plan_view_loading");
    let _ = fixtures::render_state_buffer(&mut loading, 100, 30, true);
    let (lx, ly) = wheel_zone_center(&loading, WheelZoneKind::PlanView);
    assert_eq!(
        send_wheel(&mut loading, lx, ly, true, t0),
        None,
        "wheel on single-line loading plan view must be a no-op"
    );
}

#[test]
fn prompt_editor_click_places_cursor_double_click_never_launches_and_wheel_scrolls() {
    let t0 = Instant::now();
    let mut state = fixture_state("new.prompt");
    state
        .prompt_editor_mut()
        .expect("prompt editor")
        .area
        .set_text("first line\nsecond line here\nthird line");
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let rect = state
        .frame_hits()
        .prompt_text_rect
        .expect("prompt_text_rect");

    let click_x = rect.x + 4;
    let click_y = rect.y + 1;
    assert_eq!(
        send_left_click(&mut state, click_x, click_y, t0),
        Some(KeyOutcome::Continue),
        "clicking line 2 col 5 in prompt editor must place cursor"
    );
    let expected_offset = "first line\nseco".len();
    assert_eq!(
        state.prompt_editor().expect("editor").area.cursor(),
        expected_offset
    );
    assert_eq!(
        send_left_click(
            &mut state,
            click_x,
            click_y,
            t0 + Duration::from_millis(120)
        ),
        None,
        "double-clicking the same prompt cell must never launch"
    );
    assert!(state.prompt_editor().is_some());
    assert_eq!(
        state.prompt_editor().expect("editor").area.cursor(),
        expected_offset
    );

    assert_eq!(
        send_left_click(
            &mut state,
            rect.x + 40,
            rect.y,
            t0 + Duration::from_millis(240)
        ),
        Some(KeyOutcome::Continue),
        "clicking past end of line 1 must clamp to end of line 1"
    );
    assert_eq!(
        state.prompt_editor().expect("editor").area.cursor(),
        "first line".len()
    );

    let (wx, wy) = wheel_zone_center(&state, WheelZoneKind::PromptEditor);
    assert_eq!(
        send_wheel(&mut state, wx, wy, true, t0 + Duration::from_millis(300)),
        None,
        "wheel on a short prompt that fits in the viewport must be inert"
    );

    let tall = (1..=35)
        .map(|i| format!("prompt line {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let editor = state.prompt_editor_mut().expect("editor");
    editor.area.set_text(tall);
    editor.area.place_cursor_at(0, 0, 50);
    let buf_before = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert!(find_text_cell(&buf_before, "prompt line 01").is_some());
    assert_eq!(state.prompt_editor().expect("editor").area.cursor(), 0);

    assert_eq!(
        send_wheel(&mut state, wx, wy, true, t0 + Duration::from_millis(360)),
        Some(KeyOutcome::Continue),
        "wheel down on tall prompt must scroll viewport by 3 lines"
    );
    let buf_scrolled = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert_eq!(
        state.prompt_editor().expect("editor").area.cursor(),
        0,
        "wheeling prompt editor must not move caret"
    );
    assert!(
        find_text_cell(&buf_scrolled, "prompt line 01").is_none(),
        "line 01 must scroll out of view after 3-line wheel down"
    );
    assert_eq!(
        find_text_cell(&buf_scrolled, "prompt line 04"),
        Some((rect.x, rect.y)),
        "line 04 must be at the top of the prompt text rect after 3-line wheel down"
    );

    state.handle_key(KeyCode::Char('X'), KeyModifiers::NONE, 10);
    let buf_snapped = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert_eq!(
        find_text_cell(&buf_snapped, "Xprompt line 01"),
        Some((rect.x, rect.y)),
        "typing in detached prompt editor must snap viewport back to caret"
    );
}

#[test]
fn wheel_coalescing_while_running_drops_ready_press_instead_of_replaying() {
    let t0 = Instant::now();
    let mut act = fixture_state("commands.act-running");
    let mut driver = LoopDriver::new(false, t0);
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, false);
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(60, 16)).expect("term");
    let _ = driver
        .draw_if_dirty_at(&mut terminal, &mut act, &theme, Some(t0))
        .expect("initial act draw");

    let (x1, y1) = row_center(&act, 1);
    let wheel_down = mouse_event(MouseEventKind::ScrollDown, x1, y1, KeyModifiers::NONE);
    let ready_press = mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        x1,
        y1,
        KeyModifiers::NONE,
    );
    let mut queue = std::collections::VecDeque::from([ready_press]);
    let outcome = driver
        .apply_event_with_coalescing(
            Some(wheel_down.clone()),
            &mut act,
            || t0 + Duration::from_millis(10),
            || Ok::<Option<Event>, std::io::Error>(queue.pop_front()),
        )
        .expect("coalesce during act");
    assert_eq!(outcome, None);
    assert!(queue.is_empty());
    assert_eq!(
        driver.take_pending_event(),
        None,
        "ready press arriving behind wheel while act is running must be dropped, not stashed"
    );

    let selected_before = act.selected;
    act.finish_act(ActOutcome::Success);
    let _ = driver
        .draw_if_dirty_at(
            &mut terminal,
            &mut act,
            &theme,
            Some(t0 + Duration::from_millis(50)),
        )
        .expect("post-act draw");
    let pending = driver.take_pending_event();
    let replayed = driver.apply_event_at(pending, &mut act, Some(t0 + Duration::from_millis(60)));
    assert_eq!(replayed, None);
    assert_eq!(
        act.selected, selected_before,
        "no press may replay onto the finished list after act completes"
    );

    let mut cancel_act = fixture_state("commands.act-running");
    let mut cancel_driver = LoopDriver::new(false, t0);
    let _ = cancel_driver
        .draw_if_dirty_at(&mut terminal, &mut cancel_act, &theme, Some(t0))
        .expect("cancel act draw");
    let esc = Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    ));
    let mut esc_queue = std::collections::VecDeque::from([esc.clone()]);
    let esc_outcome = cancel_driver
        .apply_event_with_coalescing(
            Some(wheel_down),
            &mut cancel_act,
            || t0 + Duration::from_millis(10),
            || Ok::<Option<Event>, std::io::Error>(esc_queue.pop_front()),
        )
        .expect("coalesce esc during act");
    assert_eq!(
        esc_outcome, None,
        "lone Esc behind wheel while busy must park for the Esc hold instead of bypassing it"
    );
    let mut hold_polls = Vec::new();
    let held = cancel_driver
        .next_palette_event(
            Duration::from_millis(50),
            cancel_act.drops_tab_select(),
            || None,
            |wait| -> std::io::Result<bool> {
                hold_polls.push(wait);
                Ok(false)
            },
            || unreachable!("hold timed out without a second terminal event"),
        )
        .expect("hold queued esc");
    assert_eq!(hold_polls, vec![Duration::from_millis(30)]);
    assert_eq!(held, Some(PaletteEvent::Terminal(esc)));
    assert_eq!(
        cancel_driver.apply_palette_event_at(
            held.expect("esc event"),
            &mut cancel_act,
            Some(t0 + Duration::from_millis(40)),
        ),
        Some(KeyOutcome::CancelAct)
    );
    assert_eq!(cancel_driver.take_pending_event(), None);

    let mut out = fixture_state("output.running");
    let mut out_driver = LoopDriver::new(false, t0);
    let mut out_term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("term");
    let _ = out_driver
        .draw_if_dirty_at(&mut out_term, &mut out, &theme, Some(t0))
        .expect("output running draw");
    let (ox, oy) = wheel_zone_center(&out, WheelZoneKind::OutputView);
    let out_wheel = mouse_event(MouseEventKind::ScrollDown, ox, oy, KeyModifiers::NONE);
    let out_press = mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        ox,
        oy,
        KeyModifiers::NONE,
    );
    let mut out_queue = std::collections::VecDeque::from([out_press]);
    let _ = out_driver
        .apply_event_with_coalescing(
            Some(out_wheel),
            &mut out,
            || t0 + Duration::from_millis(10),
            || Ok::<Option<Event>, std::io::Error>(out_queue.pop_front()),
        )
        .expect("coalesce during output running");
    assert_eq!(
        out_driver.take_pending_event(),
        None,
        "ready press arriving behind wheel during running output must be dropped"
    );
}

#[test]
fn wheel_coalescing_drains_burst_into_one_draw_and_stashes_trailing_non_wheel() {
    let t0 = Instant::now();
    let mut state = fixture_state("settings.theme-picker");
    let mut driver = LoopDriver::new(false, t0);
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, false);
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("term");
    let (drew, _) = driver
        .draw_if_dirty_at(&mut terminal, &mut state, &theme, Some(t0))
        .expect("initial draw");
    assert!(drew);

    let (row0_x, row0_y) = row_center(&state, 0);
    let _ = driver.apply_event_at(
        Some(mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            row0_x,
            row0_y,
            KeyModifiers::NONE,
        )),
        &mut state,
        Some(t0),
    );
    let _ = driver
        .draw_if_dirty_at(
            &mut terminal,
            &mut state,
            &theme,
            Some(t0 + Duration::from_millis(1)),
        )
        .expect("draw at row 0");

    let initial_selected = state
        .resolve_setting_picker()
        .expect("theme picker")
        .selected;
    assert_eq!(initial_selected, 0);
    let (lx, ly) = wheel_zone_center(&state, WheelZoneKind::List);
    let wheel_down = mouse_event(MouseEventKind::ScrollDown, lx, ly, KeyModifiers::NONE);
    let trailing_esc = Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    ));

    let mut queue = std::collections::VecDeque::from([
        wheel_down.clone(),
        wheel_down.clone(),
        wheel_down.clone(),
        wheel_down.clone(),
        trailing_esc.clone(),
    ]);
    let mut tick = 10u64;
    let outcome: Option<KeyOutcome> = driver
        .apply_event_with_coalescing(
            Some(wheel_down),
            &mut state,
            || {
                tick += 1;
                t0 + Duration::from_millis(tick)
            },
            || Ok::<Option<Event>, std::io::Error>(queue.pop_front()),
        )
        .expect("coalesce");

    assert_eq!(outcome, Some(KeyOutcome::Continue));
    assert!(
        queue.is_empty(),
        "coalescing must drain the wheel burst and stop on the trailing non-wheel event"
    );
    let picker_after = state.resolve_setting_picker().expect("theme picker");
    assert_eq!(
        picker_after.selected, 5,
        "all 5 queued ScrollDown ticks must advance in one coalesced pass"
    );
    assert_eq!(
        state.preview_theme_scheme().as_deref(),
        Some(picker_after.rows[5].value.display.as_str()),
        "coalesced wheel in theme picker must preview the final landed scheme"
    );

    let (drew_after, _) = driver
        .draw_if_dirty_at(
            &mut terminal,
            &mut state,
            &theme,
            Some(t0 + Duration::from_millis(20)),
        )
        .expect("single coalesced draw");
    assert!(drew_after, "coalesced burst must trigger one draw");
    let (drew_again, _) = driver
        .draw_if_dirty_at(
            &mut terminal,
            &mut state,
            &theme,
            Some(t0 + Duration::from_millis(21)),
        )
        .expect("no extra draw");
    assert!(
        !drew_again,
        "no second draw should happen without more input"
    );

    let stashed = driver.take_pending_event();
    assert_eq!(
        stashed,
        Some(trailing_esc),
        "non-wheel event encountered while draining wheel burst must be stashed for the next iteration"
    );
    assert_eq!(driver.take_pending_event(), None);
}

fn chdir_isolated_home() {
    fixtures::assert_isolated_test_home();
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("isolated HOME"));
    std::env::set_current_dir(&home).expect("chdir into isolated HOME");
}

fn build_fixture_in_isolated_home(item: &fixtures::PaletteFixture) -> PaletteState {
    if item.isolated_home {
        fixtures::assert_isolated_test_home();
        let home = rimz::disk::paths::rimz_home();
        if home.exists() {
            std::fs::remove_dir_all(&home).expect("reset isolated RIMZ_HOME");
        }
        std::fs::create_dir_all(&home).expect("recreate isolated RIMZ_HOME");
        if let Some(parent) = home.parent() {
            let run_dir = parent.join("run");
            if run_dir.exists() {
                std::fs::remove_dir_all(&run_dir).expect("reset isolated run dir");
            }
        }
    }
    (item.build)()
}

fn selected_row_hit_id(state: &PaletteState) -> Option<RowHitId> {
    if let Some(ask) = state.launch_ask() {
        return Some(RowHitId::LaunchAsk(ask.selected));
    }
    if let Some(refused) = state.launch_refused() {
        return refused
            .selected_option()
            .cloned()
            .map(RowHitId::LaunchRefused);
    }
    if let Some(outcome) = state.continue_outcome() {
        return outcome
            .selected_seat()
            .map(|seat| RowHitId::ContinueOutcome(seat.id()));
    }
    if let Some(actions) = state.card_actions() {
        return actions
            .selected_action()
            .map(|act| RowHitId::CardAction(act.kind));
    }
    if state.prompt_history().is_some() {
        return state
            .selected_prompt_history_entry()
            .map(|entry| RowHitId::PromptHistory(PromptHistoryId::from_entry(entry)));
    }
    if state.takeover().is_some() {
        return None;
    }
    if let Some(view) = state.resolve_setting_picker() {
        return view
            .selected_row()
            .map(|row| RowHitId::SettingPicker(view.setting.key, row.value.clone()));
    }
    if let Some(active) = state.command_field() {
        if active.is_text_editor() {
            return None;
        }
        let entries = state.entries();
        let (_, _, picker) = state.resolve_command_view(&entries);
        return picker?
            .selected_row()
            .map(|opt| RowHitId::CommandPicker(active.field_id.clone(), opt.id()));
    }
    if let Some(active) = state.field.as_ref() {
        if active.kind.is_text() {
            return None;
        }
        let entries = state.entries();
        let (_, picker) = state.resolve_new_draft_and_picker(&entries);
        let picker = picker?;
        let idx = picker.selected.unwrap_or(0);
        return picker
            .choices
            .get(idx)
            .cloned()
            .map(|choice| RowHitId::NewPicker(active.kind, choice));
    }
    let entries = state.entries();
    entries
        .get(state.selected)
        .map(|entry| RowHitId::Entry(entry.id.clone()))
}

fn navigate_arrows_to_row(
    state: &mut PaletteState,
    target: &RowHitId,
    prefer_up: bool,
    page_size: usize,
    t0: Instant,
) {
    if selected_row_hit_id(state).as_ref() == Some(target) {
        return;
    }
    let mut step = 0u64;
    let dirs = if prefer_up {
        [KeyCode::Up, KeyCode::Down]
    } else {
        [KeyCode::Down, KeyCode::Up]
    };
    for dir in dirs {
        for _ in 0..400 {
            let before = selected_row_hit_id(state);
            step += 1;
            let _ = state.handle_key_at(
                dir,
                KeyModifiers::NONE,
                page_size,
                Some(t0 + Duration::from_millis(step * 20)),
            );
            let after = selected_row_hit_id(state);
            if after.as_ref() == Some(target) {
                return;
            }
            if after == before {
                break;
            }
        }
    }
    panic!(
        "arrows could not reach target {target:?}; landed on {:?}",
        selected_row_hit_id(state)
    );
}

fn dispatched_effect_signature(state: &PaletteState, outcome: KeyOutcome) -> String {
    match outcome {
        KeyOutcome::Activate => {
            if state.mode() == Mode::Commands && state.takeover().is_none() {
                if let Some(exec) = state.selected_command_exec() {
                    return format!("CommandExec({exec:?})");
                }
                if !state.selected_is_continue_launch() {
                    return "ActivateNoop".to_owned();
                }
            } else if state.mode() == Mode::Keys && state.takeover().is_none() {
                return match state.selected_key_exec() {
                    Some((exec, hist)) => format!("KeyExec({exec:?}, {hist:?})"),
                    None => "ActivateNoop".to_owned(),
                };
            }
            match state.selected_action() {
                Some(action) => format!("Action({:?}, {:?})", action.effect, action.args),
                None => "ActivateNoop".to_owned(),
            }
        }
        other => format!("{other:?}"),
    }
}

fn takeover_signature(state: &PaletteState) -> String {
    if let Some(out) = state.output_view() {
        format!("Output({}, {:?})", out.command_path, out.args)
    } else if state.plan_view().is_some() {
        "Plan".to_owned()
    } else if let Some(ask) = state.launch_ask() {
        format!("LaunchAsk({:?})", ask.selected)
    } else if let Some(refused) = state.launch_refused() {
        format!("LaunchRefused({:?})", refused.selected_option())
    } else if let Some(outcome) = state.continue_outcome() {
        format!(
            "ContinueOutcome({:?})",
            outcome.selected_seat().map(|s| s.id())
        )
    } else if let Some(actions) = state.card_actions() {
        format!(
            "CardActions({:?})",
            actions.selected_action().map(|a| a.kind)
        )
    } else if state.prompt_editor().is_some() {
        "PromptEditor".to_owned()
    } else if state.prompt_history().is_some() {
        "PromptHistory".to_owned()
    } else {
        "None".to_owned()
    }
}

fn is_running_click_blocked(state: &PaletteState) -> bool {
    let in_launch_ask = state.launch_ask().is_some();
    (!in_launch_ask && (state.is_launching() || state.is_act_running() || state.is_checking()))
        || state
            .output_view()
            .is_some_and(|view| view.status.is_running())
}

#[test]
fn double_click_matches_arrows_and_enter_across_all_fixtures() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_MOUSE_PROP_DBLCLICK";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(
            "cli::palette::tests::mouse::double_click_matches_arrows_and_enter_across_all_fixtures",
            CASE_ENV,
            "1",
        );
        return;
    }
    chdir_isolated_home();

    let mut pairs_checked = 0usize;
    let mut rows_checked = 0usize;
    let mut flags_pairs_checked = 0usize;

    for item in fixtures::FIXTURES {
        let base = build_fixture_in_isolated_home(item);
        if is_running_click_blocked(&base) {
            continue;
        }
        let t0 = Instant::now() + Duration::from_secs(10);
        for &size in item.sizes {
            let (w, h) = size.dimensions();
            let page_size = usize::from(h.saturating_sub(4)).max(1);
            let mut probe = base.clone();
            let _ = fixtures::render_state_buffer_at(&mut probe, w, h, true, Some(t0), true);
            let rows = probe.frame_hits().list_rows.clone();
            if rows.is_empty() {
                continue;
            }
            pairs_checked += 1;

            if probe
                .command_field()
                .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
            {
                let mut mouse_state = probe.clone();
                let first = &rows[0];
                let (x, y) = (first.columns.start + 1, first.y);
                let initial_query = mouse_state.query.clone();
                assert_eq!(
                    send_left_click(&mut mouse_state, x, y, t0),
                    Some(KeyOutcome::Continue),
                    "{}@{} flags single click must toggle",
                    item.name,
                    size.label()
                );
                assert_ne!(mouse_state.query, initial_query);
                assert!(mouse_state.command_field().is_some());
                assert_eq!(
                    send_left_click(&mut mouse_state, x, y, t0 + Duration::from_millis(120)),
                    Some(KeyOutcome::Continue),
                    "{}@{} flags second click must toggle back",
                    item.name,
                    size.label()
                );
                assert_eq!(mouse_state.query, initial_query);
                assert!(mouse_state.command_field().is_some());

                let mut key_state = probe.clone();
                let _ = key_state.handle_key_at(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    page_size,
                    Some(t0 + Duration::from_millis(120)),
                );
                assert!(
                    key_state.command_field().is_none(),
                    "{}@{} flags Enter closes the picker",
                    item.name,
                    size.label()
                );
                flags_pairs_checked += 1;
                continue;
            }

            let initial_selected_pos =
                selected_row_hit_id(&probe).and_then(|sel| rows.iter().position(|r| r.id == sel));
            for (row_idx, row_hit) in rows.iter().take(5).enumerate() {
                rows_checked += 1;
                let ctx = format!(
                    "{}@{} row[{row_idx}]={:?}",
                    item.name,
                    size.label(),
                    row_hit.id
                );
                let prefer_up = initial_selected_pos.is_some_and(|sel_pos| row_idx < sel_pos);

                let mut key_state = probe.clone();
                navigate_arrows_to_row(&mut key_state, &row_hit.id, prefer_up, page_size, t0);
                let t_enter = t0 + Duration::from_secs(20);
                let key_outcome = key_state.handle_key_at(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    page_size,
                    Some(t_enter),
                );
                let key_effect = dispatched_effect_signature(&key_state, key_outcome);

                let mut mouse_state = probe.clone();
                let x = row_hit.columns.start + 1;
                let y = row_hit.y;
                let first_outcome = send_left_click(&mut mouse_state, x, y, t0);
                if first_outcome.is_some() {
                    let _ = fixtures::render_state_buffer_at(
                        &mut mouse_state,
                        w,
                        h,
                        true,
                        Some(t0),
                        true,
                    );
                }
                let mouse_outcome =
                    send_left_click(&mut mouse_state, x, y, t0 + Duration::from_millis(120));
                let mouse_effect = dispatched_effect_signature(
                    &mouse_state,
                    mouse_outcome.unwrap_or(KeyOutcome::Continue),
                );

                assert_eq!(
                    mouse_effect, key_effect,
                    "{ctx}: double-click effect must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.active_notice(),
                    key_state.active_notice(),
                    "{ctx}: double-click notice must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.mode(),
                    key_state.mode(),
                    "{ctx}: double-click mode must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.query, key_state.query,
                    "{ctx}: double-click query must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.selected, key_state.selected,
                    "{ctx}: double-click selected index must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.active_form_field(),
                    key_state.active_form_field(),
                    "{ctx}: double-click New form field must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.command_field().map(|f| (
                        &f.field_id,
                        &f.kind,
                        f.editing_new_worktree
                    )),
                    key_state.command_field().map(|f| (
                        &f.field_id,
                        &f.kind,
                        f.editing_new_worktree
                    )),
                    "{ctx}: double-click Commands form field must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.setting_picker().map(|p| p.setting.key),
                    key_state.setting_picker().map(|p| p.setting.key),
                    "{ctx}: double-click setting picker must match arrows+Enter"
                );
                assert_eq!(
                    takeover_signature(&mouse_state),
                    takeover_signature(&key_state),
                    "{ctx}: double-click takeover must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.is_checking(),
                    key_state.is_checking(),
                    "{ctx}: double-click checking state must match arrows+Enter"
                );
                assert_eq!(
                    mouse_state.is_launching(),
                    key_state.is_launching(),
                    "{ctx}: double-click launching state must match arrows+Enter"
                );
            }
        }
    }

    assert!(
        pairs_checked >= 150,
        "expected broad fixture coverage, checked {pairs_checked} fixture-size pairs"
    );
    assert!(
        rows_checked >= 500,
        "expected broad row coverage, checked {rows_checked} rows"
    );
    assert!(
        flags_pairs_checked >= 2,
        "expected Flags picker exception verified across flags fixtures, got {flags_pairs_checked}"
    );
}

fn assert_running_state_ignores_mouse_clicks(
    label: &str,
    mut state: PaletteState,
    w: u16,
    h: u16,
    t0: Instant,
) {
    let before = fixtures::render_state_buffer_at(&mut state, w, h, true, Some(t0), true);
    let hits = state.frame_hits().clone();
    let is_output_running = state
        .output_view()
        .is_some_and(|view| view.status.is_running());

    let mut points: Vec<(u16, u16)> = Vec::new();
    for tab in &hits.tabs {
        points.push((tab.columns.start, tab.y));
    }
    for crumb in &hits.breadcrumbs {
        points.push((crumb.columns.start, crumb.y));
    }
    for row in hits.list_rows.iter().take(10) {
        points.push((row.columns.start + 1, row.y));
    }
    for form in &hits.form_rows {
        points.push((form.columns.start + 1, form.rows.start));
    }
    if let Some(strip) = hits.strip {
        points.push((strip.rect.x + 1, strip.rect.y));
    }
    if let Some(input) = hits.input_field {
        points.push((input.rect.x, input.rect.y));
    }
    points.extend([
        (0, 0),
        (w / 4, 1.min(h.saturating_sub(1))),
        (w / 2, 1.min(h.saturating_sub(1))),
        (w / 4, h / 2),
        ((w * 3) / 4, h / 2),
        (w / 2, h.saturating_sub(1)),
    ]);

    for (idx, (x, y)) in points.into_iter().enumerate() {
        let t = t0 + Duration::from_millis((idx as u64 + 1) * 500);
        assert_eq!(
            send_left_click(&mut state, x, y, t),
            None,
            "{label}: left click at ({x},{y}) must be ignored"
        );
        assert_eq!(
            send_left_click(&mut state, x, y, t + Duration::from_millis(80)),
            None,
            "{label}: double click at ({x},{y}) must be ignored"
        );
        assert_eq!(
            send_right_click(&mut state, x, y, t + Duration::from_millis(160)),
            None,
            "{label}: right click at ({x},{y}) must be ignored"
        );
        if !is_output_running {
            assert_eq!(
                send_wheel(&mut state, x, y, true, t + Duration::from_millis(200)),
                None,
                "{label}: wheel down at ({x},{y}) must be ignored"
            );
            assert_eq!(
                send_wheel(&mut state, x, y, false, t + Duration::from_millis(240)),
                None,
                "{label}: wheel up at ({x},{y}) must be ignored"
            );
            assert_eq!(
                send_horiz_wheel(
                    &mut state,
                    x,
                    y,
                    true,
                    KeyModifiers::NONE,
                    t + Duration::from_millis(280),
                ),
                None,
                "{label}: wheel right at ({x},{y}) must be ignored"
            );
            assert_eq!(
                send_horiz_wheel(
                    &mut state,
                    x,
                    y,
                    false,
                    KeyModifiers::NONE,
                    t + Duration::from_millis(320),
                ),
                None,
                "{label}: wheel left at ({x},{y}) must be ignored"
            );
        }
    }

    let after = fixtures::render_state_buffer_at(
        &mut state,
        w,
        h,
        true,
        Some(t0 + Duration::from_secs(60)),
        true,
    );
    assert_eq!(
        after, before,
        "{label}: re-rendered buffer must be byte-identical after mouse probes"
    );
}

#[test]
fn running_states_ignore_all_clicks_right_clicks_and_breadcrumbs() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_MOUSE_PROP_RUNNING";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(
            "cli::palette::tests::mouse::running_states_ignore_all_clicks_right_clicks_and_breadcrumbs",
            CASE_ENV,
            "1",
        );
        return;
    }
    chdir_isolated_home();

    let mut matched_fixtures: HashSet<&'static str> = HashSet::new();

    for item in fixtures::FIXTURES {
        let base = build_fixture_in_isolated_home(item);
        if !is_running_click_blocked(&base) {
            continue;
        }
        matched_fixtures.insert(item.name);
        let t0 = Instant::now() + Duration::from_secs(10);
        for &size in item.sizes {
            let (w, h) = size.dimensions();
            assert_running_state_ignores_mouse_clicks(
                &format!("{}@{}", item.name, size.label()),
                base.clone(),
                w,
                h,
                t0,
            );
        }
    }

    for required in [
        "new.launching",
        "enter_checking",
        "agents.closed-reopening",
        "commands.act-running",
        "mouse.act-running",
        "output.running",
        "output.scrolled",
        "mouse.output-running-click",
    ] {
        assert!(
            matched_fixtures.contains(required),
            "running-state property test must cover fixture {required}; covered={matched_fixtures:?}"
        );
    }

    let t0 = Instant::now() + Duration::from_secs(10);
    let mut canceling_output = fixture_state("output.running");
    if let Some(view) = canceling_output.output_view_mut() {
        view.status = super::super::output::OutputStatus::Running {
            elapsed: Duration::from_secs(4),
            frame: 2,
        };
        view.canceling = true;
    }
    assert_running_state_ignores_mouse_clicks(
        "synthetic:output-canceling@100x30",
        canceling_output,
        100,
        30,
        t0,
    );

    let mut setting_write = fixture_state("commands.catalog");
    let theme_setting = QUICK_SETTINGS
        .iter()
        .find(|s| s.key == "theme.scheme")
        .expect("theme.scheme setting");
    setting_write.begin_setting_write(PendingSettingWrite {
        setting: theme_setting,
        display_value: "Catppuccin Mocha".to_owned(),
        is_unset: false,
    });
    assert!(setting_write.is_act_running());
    assert_running_state_ignores_mouse_clicks(
        "synthetic:setting-write@100x30",
        setting_write,
        100,
        30,
        t0,
    );

    let mut waiting_focus = fixture_state("agents.populated");
    let summary = LaunchingSummary::for_continue("forge".to_owned(), "main".to_owned());
    waiting_focus.begin_launch(summary);
    let report = ContinueReport {
        team: "forge".to_owned(),
        lane: "main".to_owned(),
        opener_label: "forge".to_owned(),
        kind: ContinueRunKind::Continue,
        seats: vec![ContinueSeatOutcome {
            seat: "forge.coder".to_owned(),
            focus_target: ContinueFocusTarget::team_seat("forge", "coder", "main"),
            kind: SeatOutcomeKind::Resumed,
        }],
        stop: ContinueStopKind::Completed,
    };
    waiting_focus.finish_launch_at(LaunchChildOutcome::ContinueClean(Box::new(report)), t0);
    assert!(
        waiting_focus.is_waiting_continue_focus(),
        "synthetic WaitingFocus state must enter WaitingFocus"
    );
    assert_running_state_ignores_mouse_clicks(
        "synthetic:waiting-continue-focus@100x30",
        waiting_focus,
        100,
        30,
        t0,
    );
}

#[test]
fn tab_select_event_switches_tabs_preserving_memory_and_same_tab_is_noop() {
    let t0 = Instant::now();
    let mut state = fixture_state("new.profiles");
    for ch in "brain --model neon".chars() {
        let _ = state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    let saved_new_query = state.query.clone();

    let mut driver = LoopDriver::new(false, t0);
    driver.dirty = false;
    driver.dirty_from_input = false;
    assert_eq!(
        driver.apply_palette_event_at(PaletteEvent::SelectTab(Mode::New), &mut state, Some(t0)),
        None,
        "selecting the active tab must be a no-op"
    );
    assert!(!driver.dirty);
    assert!(!driver.dirty_from_input);
    assert_eq!(state.query, saved_new_query);

    assert_eq!(
        driver.apply_palette_event_at(PaletteEvent::SelectTab(Mode::Cards), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert!(driver.dirty);
    assert!(driver.dirty_from_input);
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(state.query, "");

    for ch in "alpha".chars() {
        let _ = state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    assert_eq!(state.query, "alpha");

    assert_eq!(
        driver.apply_palette_event_at(PaletteEvent::SelectTab(Mode::New), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::New);
    assert_eq!(state.query, saved_new_query);

    assert_eq!(
        driver.apply_palette_event_at(PaletteEvent::SelectTab(Mode::Cards), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(state.query, "alpha");

    assert_eq!(
        driver.apply_palette_event_at(PaletteEvent::SelectTab(Mode::New), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    let _ = state.handle_key_at(KeyCode::Tab, KeyModifiers::NONE, 10, None);
    let _ = state.handle_key_at(KeyCode::Down, KeyModifiers::NONE, 10, None);
    assert!(state.field.is_some());
    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(Mode::New), 10, Some(t0)),
        None,
        "same-tab select must not close an open picker"
    );
    assert!(state.field.is_some());

    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(Mode::Keys), 10, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Keys);
    assert!(state.field.is_none());
    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(Mode::New), 10, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.query, saved_new_query);

    let _ = state.handle_key_at(KeyCode::BackTab, KeyModifiers::SHIFT, 10, None);
    for ch in "hello".chars() {
        let _ = state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, None);
    }
    assert!(state.prompt_editor().is_some());
    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(Mode::Commands), 10, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);
    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(Mode::New), 10, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert!(state.query.contains("hello"));

    let mut out_done = fixture_state("output.done");
    assert_eq!(
        out_done.handle_event(PaletteEvent::SelectTab(Mode::Cards), 10, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert!(out_done.output_view().is_none());
    assert_eq!(
        out_done.handle_event(PaletteEvent::SelectTab(Mode::Commands), 10, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert!(out_done.output_view().is_some());
}

#[test]
fn tab_select_event_is_dropped_while_running_or_asking() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_TAB_SELECT_BUSY";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(
            "cli::palette::tests::mouse::tab_select_event_is_dropped_while_running_or_asking",
            CASE_ENV,
            "1",
        );
        return;
    }
    chdir_isolated_home();
    let t0 = Instant::now();

    let mut idle = fixture_state("agents.populated");
    assert_eq!(
        idle.handle_event(PaletteEvent::SelectTab(Mode::Commands), 10, Some(t0)),
        Some(KeyOutcome::Continue),
        "idle palette must switch tabs on SelectTab"
    );
    assert_eq!(idle.mode(), Mode::Commands);

    let assert_dropped = |label: &str, mut state: PaletteState, target: Mode| {
        assert_ne!(state.mode(), target, "{label}: target must differ");
        let mode_before = state.mode();
        let query_before = state.query.clone();
        let selected_before = state.selected;
        let mut driver = LoopDriver::new(false, t0);
        driver.dirty = false;
        driver.dirty_from_input = false;
        assert_eq!(
            driver.apply_palette_event_at(PaletteEvent::SelectTab(target), &mut state, Some(t0)),
            None,
            "{label}: SelectTab must be dropped while busy"
        );
        assert!(!driver.dirty, "{label}: dropped SelectTab must not dirty");
        assert!(
            !driver.dirty_from_input,
            "{label}: dropped SelectTab must not mark input dirty"
        );
        assert_eq!(state.mode(), mode_before, "{label}: mode changed");
        assert_eq!(state.query, query_before, "{label}: query changed");
        assert_eq!(
            state.selected, selected_before,
            "{label}: selection changed"
        );
    };

    assert_dropped("new.launching", fixture_state("new.launching"), Mode::Cards);
    assert_dropped(
        "enter_checking",
        fixture_state("enter_checking"),
        Mode::Cards,
    );
    assert_dropped(
        "agents.closed-reopening",
        fixture_state("agents.closed-reopening"),
        Mode::Commands,
    );
    assert_dropped(
        "commands.act-running",
        fixture_state("commands.act-running"),
        Mode::Cards,
    );
    assert_dropped(
        "output.running",
        fixture_state("output.running"),
        Mode::Cards,
    );

    let mut canceling_output = fixture_state("output.running");
    if let Some(view) = canceling_output.output_view_mut() {
        view.status = super::super::output::OutputStatus::Running {
            elapsed: Duration::from_secs(4),
            frame: 2,
        };
        view.canceling = true;
    }
    assert_dropped("output-canceling", canceling_output, Mode::Cards);

    let mut setting_write = fixture_state("commands.catalog");
    let theme_setting = QUICK_SETTINGS
        .iter()
        .find(|s| s.key == "theme.scheme")
        .expect("theme.scheme setting");
    setting_write.begin_setting_write(PendingSettingWrite {
        setting: theme_setting,
        display_value: "Catppuccin Mocha".to_owned(),
        is_unset: false,
    });
    assert_dropped("setting-write", setting_write, Mode::Cards);

    let mut waiting_focus = fixture_state("agents.populated");
    let summary = LaunchingSummary::for_continue("forge".to_owned(), "main".to_owned());
    waiting_focus.begin_launch(summary);
    let report = ContinueReport {
        team: "forge".to_owned(),
        lane: "main".to_owned(),
        opener_label: "forge".to_owned(),
        kind: ContinueRunKind::Continue,
        seats: vec![ContinueSeatOutcome {
            seat: "forge.coder".to_owned(),
            focus_target: ContinueFocusTarget::team_seat("forge", "coder", "main"),
            kind: SeatOutcomeKind::Resumed,
        }],
        stop: ContinueStopKind::Completed,
    };
    waiting_focus.finish_launch_at(LaunchChildOutcome::ContinueClean(Box::new(report)), t0);
    assert_dropped("waiting-continue-focus", waiting_focus, Mode::Commands);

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
    assert_dropped("launch-ask", ask_state, Mode::Cards);
}

#[test]
fn reopen_tab_maps_flags_to_tab_only() {
    let args = |mode: SeedMode, new_worktree: bool, repeat: bool| PaletteArgs {
        mode,
        session_name: None,
        from_pane: None,
        focus_pane: None,
        popup: true,
        popup_child: false,
        client: None,
        new_worktree,
        repeat,
    };
    assert_eq!(reopen_tab(&args(SeedMode::Cards, false, true)), None);
    assert_eq!(
        reopen_tab(&args(SeedMode::Cards, false, false)),
        Some(Mode::Cards)
    );
    assert_eq!(
        reopen_tab(&args(SeedMode::Worktrees, false, false)),
        Some(Mode::Cards)
    );
    assert_eq!(
        reopen_tab(&args(SeedMode::Commands, false, false)),
        Some(Mode::Commands)
    );
    assert_eq!(
        reopen_tab(&args(SeedMode::New, false, false)),
        Some(Mode::New)
    );
    assert_eq!(
        reopen_tab(&args(SeedMode::New, true, false)),
        Some(Mode::New)
    );
    assert_eq!(
        reopen_tab(&args(SeedMode::Keys, false, false)),
        Some(Mode::Keys)
    );
}

#[test]
fn tab_select_endpoint_round_trip_stale_clear_live_no_clobber_and_absent_send() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixDatagram;

    let tmp = tempfile::Builder::new()
        .prefix("rzp-")
        .tempdir_in("/tmp")
        .expect("short tempdir");
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let runtime = rimz::RuntimePaths::under(workspace_id, tmp.path()).expect("runtime paths");
    let pane_a = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let pane_b = PaneId::from_parts(MuxName::Zellij, "terminal_12");
    let sock_path = runtime.palette_socket_path(&pane_a);
    let sock_b_path = runtime.palette_socket_path(&pane_b);
    assert_ne!(sock_path, sock_b_path);

    tab_select::send(&runtime, &pane_a, Mode::Commands);
    assert!(!sock_path.exists());

    let endpoint =
        TabSelectEndpoint::bind(&runtime, &pane_a).expect("endpoint binds in private sock dir");
    assert!(sock_path.exists());
    let mode = std::fs::metadata(&sock_path)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let endpoint_b = TabSelectEndpoint::bind(&runtime, &pane_b)
        .expect("second popup child binds its own pane socket");
    assert!(sock_b_path.exists());

    let raw_sender = UnixDatagram::unbound().expect("unbound sender");
    raw_sender
        .send_to(b"not json", &sock_path)
        .expect("send malformed datagram");
    tab_select::send(&runtime, &pane_a, Mode::Commands);
    let received = endpoint
        .take_latest()
        .expect("valid datagram arrives past malformed frame");
    assert_eq!(received, Mode::Commands);
    assert_eq!(endpoint.take_latest(), None);
    assert_eq!(
        endpoint_b.take_latest(),
        None,
        "datagram for pane A must not reach pane B"
    );

    let mut state = fixture_state("agents.populated");
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(received), 10, Some(Instant::now())),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);

    for tab in [Mode::Cards, Mode::Commands, Mode::New, Mode::Keys] {
        tab_select::send(&runtime, &pane_a, tab);
        assert_eq!(endpoint.take_latest(), Some(tab));
    }

    assert!(
        TabSelectEndpoint::bind(&runtime, &pane_a).is_none(),
        "second live binder on same pane must not clobber the active socket"
    );
    assert!(sock_path.exists());
    tab_select::send(&runtime, &pane_a, Mode::Keys);
    assert_eq!(endpoint.take_latest(), Some(Mode::Keys));

    drop(endpoint);
    assert!(!sock_path.exists(), "Drop must unlink owned socket");
    assert!(
        sock_b_path.exists(),
        "dropping pane A must leave surviving pane B's socket intact"
    );
    tab_select::send(&runtime, &pane_b, Mode::Commands);
    assert_eq!(
        endpoint_b.take_latest(),
        Some(Mode::Commands),
        "surviving second popup child must still receive tab switches"
    );
    drop(endpoint_b);
    assert!(!sock_b_path.exists());

    let stale = UnixDatagram::bind(&sock_path).expect("bind stale socket");
    drop(stale);
    assert!(sock_path.exists());
    let rebound = TabSelectEndpoint::bind(&runtime, &pane_a)
        .expect("bind must clear stale socket and succeed");
    tab_select::send(&runtime, &pane_a, Mode::New);
    assert_eq!(rebound.take_latest(), Some(Mode::New));
    drop(rebound);
    assert!(!sock_path.exists());
}

#[test]
fn zellij_plugin_pane_is_ignored_as_palette_opener() {
    let plugin = PaneId::from_parts(MuxName::Zellij, "plugin_3");
    let terminal = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let tmux = PaneId::from_parts(MuxName::Tmux, "%1");

    assert_eq!(accepted_opener(None), None);
    assert_eq!(
        accepted_opener(Some(plugin)),
        None,
        "Zellij plugin panes must be dropped as palette opener"
    );
    assert_eq!(accepted_opener(Some(terminal.clone())), Some(terminal));
    assert_eq!(accepted_opener(Some(tmux.clone())), Some(tmux));
}

#[test]
fn popup_child_without_from_pane_does_not_take_own_pane_as_opener() {
    let own = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let card = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let child_without_opener = PaletteArgs {
        mode: SeedMode::Keys,
        session_name: Some("room".to_owned()),
        from_pane: None,
        focus_pane: None,
        popup: false,
        popup_child: true,
        client: None,
        new_worktree: false,
        repeat: false,
    };
    let (opener, _) = resolve_palette_panes(&child_without_opener, Some(own.clone()));
    assert_eq!(
        opener, None,
        "popup child launched without --from-pane must keep no opener instead of taking its own pane"
    );

    let child_with_opener = PaletteArgs {
        from_pane: Some(card.clone()),
        ..child_without_opener
    };
    let (opener_with, _) = resolve_palette_panes(&child_with_opener, Some(own.clone()));
    assert_eq!(opener_with, Some(card));

    let in_terminal = PaletteArgs {
        popup_child: false,
        from_pane: None,
        ..child_with_opener
    };
    let (in_terminal_opener, _) = resolve_palette_panes(&in_terminal, Some(own.clone()));
    assert_eq!(in_terminal_opener, Some(own));
}

#[test]
fn tab_select_datagram_runs_ahead_of_queued_terminal_and_pending_events() {
    use std::collections::VecDeque;

    let tmp = tempfile::Builder::new()
        .prefix("rzb3-")
        .tempdir_in("/tmp")
        .expect("short tempdir");
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let runtime = rimz::RuntimePaths::under(workspace_id, tmp.path()).expect("runtime paths");
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let endpoint = TabSelectEndpoint::bind(&runtime, &pane_id).expect("bind endpoint");
    let t0 = Instant::now();
    let mut state = fixture_state("agents.populated");
    let mut driver = LoopDriver::new(false, t0);
    assert_eq!(state.mode(), Mode::Cards);

    let queued_keys = std::cell::RefCell::new(VecDeque::from([Event::Key(
        ratatui::crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
    )]));
    let mut sent_during_poll = false;
    for _ in 0..2 {
        let next = driver
            .next_palette_event(
                Duration::from_millis(50),
                state.drops_tab_select(),
                || endpoint.take_latest(),
                |_| -> std::io::Result<bool> {
                    if !sent_during_poll {
                        sent_during_poll = true;
                        tab_select::send(&runtime, &pane_id, Mode::Commands);
                    }
                    Ok(!queued_keys.borrow().is_empty())
                },
                || Ok(queued_keys.borrow_mut().pop_front().expect("queued key")),
            )
            .expect("poll next palette event");
        if let Some(ev) = next {
            let _ = driver.apply_palette_event_at(ev, &mut state, Some(t0));
        }
    }
    assert_eq!(
        state.mode(),
        Mode::Commands,
        "datagram arriving during poll must switch to Commands before the waking key runs"
    );
    assert_eq!(
        state.query, ">x",
        "key waking poll alongside a readable datagram must land on the new Commands tab"
    );
    assert!(queued_keys.borrow().is_empty());

    driver.pending_event = Some(Event::Key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('y'),
        KeyModifiers::NONE,
    )));
    tab_select::send(&runtime, &pane_id, Mode::Keys);
    for _ in 0..2 {
        let next = driver
            .next_palette_event(
                Duration::from_millis(50),
                state.drops_tab_select(),
                || endpoint.take_latest(),
                |_| -> std::io::Result<bool> { Ok(false) },
                || unreachable!("no terminal read needed for pending/datagram"),
            )
            .expect("poll pending vs datagram");
        if let Some(ev) = next {
            let _ = driver.apply_palette_event_at(ev, &mut state, Some(t0));
        }
    }
    assert_eq!(state.mode(), Mode::Keys);
    assert_eq!(
        state.query, "?y",
        "readable datagram must run ahead of a coalesced pending_event key"
    );
}

#[test]
fn tab_select_queued_while_busy_is_discarded_when_busy_ends() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_TAB_SELECT_BUSY_EXIT";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(
            "cli::palette::tests::mouse::tab_select_queued_while_busy_is_discarded_when_busy_ends",
            CASE_ENV,
            "1",
        );
        return;
    }
    chdir_isolated_home();

    let tmp = tempfile::Builder::new()
        .prefix("rzb4-")
        .tempdir_in("/tmp")
        .expect("short tempdir");
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let runtime = rimz::RuntimePaths::under(workspace_id, tmp.path()).expect("runtime paths");
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let endpoint = TabSelectEndpoint::bind(&runtime, &pane_id).expect("bind endpoint");
    let t0 = Instant::now();

    let assert_discarded_after_busy =
        |label: &str,
         mut state: PaletteState,
         target: Mode,
         end_busy: &dyn Fn(&mut PaletteState)| {
            assert!(
                state.drops_tab_select(),
                "{label}: fixture must start in a busy/asking state"
            );
            let mode_before = state.mode();
            assert_ne!(mode_before, target);
            let mut driver = LoopDriver::new(false, t0);
            let idle = driver
                .next_palette_event(
                    Duration::from_millis(50),
                    state.drops_tab_select(),
                    || endpoint.take_latest(),
                    |_| -> std::io::Result<bool> { Ok(false) },
                    || unreachable!(),
                )
                .unwrap();
            assert!(idle.is_none(), "{label}: idle busy poll");

            tab_select::send(&runtime, &pane_id, target);
            end_busy(&mut state);
            assert!(
                !state.drops_tab_select(),
                "{label}: state must no longer be busy after transition"
            );

            let after = driver
                .next_palette_event(
                    Duration::from_millis(50),
                    state.drops_tab_select(),
                    || endpoint.take_latest(),
                    |_| -> std::io::Result<bool> { Ok(false) },
                    || unreachable!(),
                )
                .unwrap();
            assert!(
                after.is_none(),
                "{label}: datagram queued while busy must be discarded when busy ends, got {after:?}"
            );
            assert_eq!(
                state.mode(),
                mode_before,
                "{label}: mode must remain unchanged"
            );
        };

    assert_discarded_after_busy(
        "output.running",
        fixture_state("output.running"),
        Mode::Cards,
        &|state| {
            use std::os::unix::process::ExitStatusExt as _;
            if let Some(view) = state.output_view_mut() {
                view.status = super::super::output::OutputStatus::Exited {
                    code: Some(0),
                    elapsed: Duration::from_secs(1),
                };
            }
            state.finish_output_view_run(rimz::proc::stream::EndKind::Exited(
                std::process::ExitStatus::from_raw(0),
            ));
        },
    );

    assert_discarded_after_busy(
        "commands.act-running",
        fixture_state("commands.act-running"),
        Mode::Cards,
        &|state| {
            state.finish_act(ActOutcome::Failed {
                notice: "failed".to_owned(),
            });
        },
    );

    assert_discarded_after_busy(
        "new.launching",
        fixture_state("new.launching"),
        Mode::Cards,
        &|state| {
            state.finish_launch_at(
                LaunchChildOutcome::Failed {
                    exit_code: Some(1),
                    stderr: "launch failed".to_owned(),
                },
                t0,
            );
        },
    );

    assert_discarded_after_busy(
        "enter_checking",
        fixture_state("enter_checking"),
        Mode::Cards,
        &|state| {
            let _ = state.handle_key_at(KeyCode::Esc, KeyModifiers::NONE, 10, Some(t0));
        },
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
    assert_discarded_after_busy("launch-ask", ask_state, Mode::Cards, &|state| {
        let _ = state.handle_key_at(KeyCode::Esc, KeyModifiers::NONE, 10, Some(t0));
    });

    let mut small_state = fixture_state("agents.populated");
    let _ = small_state.handle_event(Event::Resize(30, 6), 10, Some(t0));
    assert_discarded_after_busy(
        "viewport-too-small",
        small_state,
        Mode::Commands,
        &|state| {
            let _ = state.handle_event(Event::Resize(100, 30), 10, Some(t0));
        },
    );
}

const RIMZ_KEYMAP: &str = "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\n";
const TMUX_KEYMAP: &str = "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"tmux\"\n";

fn with_room_keys(mut state: PaletteState, config: &str) -> PaletteState {
    let machine: MachineConfig = toml::from_str(config).expect("room keymap config");
    state.with_keys_data(KeysData::from_machine(&machine));
    state
}

fn press_at(
    state: &mut PaletteState,
    code: KeyCode,
    modifiers: KeyModifiers,
    now: Option<Instant>,
) -> Option<KeyOutcome> {
    state.handle_event(
        Event::Key(ratatui::crossterm::event::KeyEvent::new(code, modifiers)),
        10,
        now,
    )
}

fn press(state: &mut PaletteState, code: KeyCode, modifiers: KeyModifiers) -> Option<KeyOutcome> {
    press_at(state, code, modifiers, None)
}

fn type_keys(state: &mut PaletteState, text: &str) {
    for ch in text.chars() {
        press(state, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

fn notice_and_footer(state: &mut PaletteState, width: u16, height: u16) -> (String, String) {
    let text = fixtures::buffer_text(&fixtures::render_state_buffer(state, width, height, true));
    let rows: Vec<&str> = text.lines().collect();
    (
        rows[rows.len() - 2].to_owned(),
        rows[rows.len() - 1].to_owned(),
    )
}

fn agents_fail(config: &str) -> PaletteState {
    let mut state = with_room_keys(fixture_state("agents.inbox-shared-role"), config);
    type_keys(&mut state, "fail");
    state
}

#[test]
fn room_palette_chords_switch_tabs_keeping_memory() {
    let mut state = agents_fail(RIMZ_KEYMAP);
    let selected = state.selected;
    assert_eq!(
        press(&mut state, KeyCode::Char('/'), KeyModifiers::ALT),
        None,
        "the current tab's chord is a no-op"
    );
    assert_eq!((state.mode(), state.query.as_str()), (Mode::Cards, "fail"));

    assert_eq!(
        press(
            &mut state,
            KeyCode::Char('P'),
            KeyModifiers::ALT | KeyModifiers::SHIFT
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);
    assert_eq!(
        press(&mut state, KeyCode::Char('n'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::New);
    assert_eq!(
        press(&mut state, KeyCode::Char('/'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        (state.mode(), state.query.as_str(), state.selected),
        (Mode::Cards, "fail", selected),
        "Agents comes back as it was left"
    );
}

#[test]
fn room_prefix_then_key_switches_tabs_and_lists_the_tab_keys() {
    let mut state = agents_fail(RIMZ_KEYMAP);
    assert_eq!(
        press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    let (notice, footer) = notice_and_footer(&mut state, 100, 30);
    assert_eq!(notice, " Alt+p, then  / Agents   p Commands   ? Keys");
    assert!(
        footer.starts_with(" $ rimz pane focus @fail-agent") && footer.ends_with("  esc cancel"),
        "prefix footer keeps the command and offers only esc cancel: {footer:?}"
    );
    assert_eq!(
        press(&mut state, KeyCode::Char('?'), KeyModifiers::NONE),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Keys);
    press(&mut state, KeyCode::Char('/'), KeyModifiers::ALT);
    assert_eq!((state.mode(), state.query.as_str()), (Mode::Cards, "fail"));

    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    assert_eq!(
        state.mode(),
        Mode::Commands,
        "the prefix chord again acts as the prefix table says"
    );
    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    assert_eq!(
        press(&mut state, KeyCode::Char('n'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        state.mode(),
        Mode::New,
        "a normal-mode chord fills a key the prefix table leaves free"
    );

    let mut tmux = agents_fail(TMUX_KEYMAP);
    assert_eq!(
        press(&mut tmux, KeyCode::Char('b'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Continue)
    );
    let (notice, footer) = notice_and_footer(&mut tmux, 60, 16);
    assert_eq!(notice, " Ctrl+b, then  w Agents  N New  : Commands  ? Keys");
    assert!(footer.ends_with("  esc cancel"), "{footer:?}");
    press(&mut tmux, KeyCode::Char('?'), KeyModifiers::NONE);
    assert_eq!(tmux.mode(), Mode::Keys);
    press(&mut tmux, KeyCode::Char('b'), KeyModifiers::CONTROL);
    press(&mut tmux, KeyCode::Char('f'), KeyModifiers::NONE);
    assert_eq!((tmux.mode(), tmux.query.as_str()), (Mode::Cards, "fail"));
}

#[test]
fn room_keys_the_palette_does_not_act_on_are_consumed_with_a_notice() {
    let mut state = agents_fail(RIMZ_KEYMAP);
    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    assert_eq!(
        press(&mut state, KeyCode::Char('z'), KeyModifiers::NONE),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.query, "fail", "the follow-up key is not typed");
    let (notice, footer) = notice_and_footer(&mut state, 100, 30);
    assert_eq!(notice, " Alt+p z works outside the palette");
    assert!(
        footer.ends_with("⏎ go to pane  ⇥ actions  esc close"),
        "{footer:?}"
    );
    type_keys(&mut state, "x");
    assert_eq!(state.query, "failx");
    let (notice, _) = notice_and_footer(&mut state, 100, 30);
    assert!(
        !notice.contains("works outside"),
        "the notice lasts until the next key: {notice:?}"
    );

    assert_eq!(
        press(&mut state, KeyCode::Char('z'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.query, "failx");
    let (notice, _) = notice_and_footer(&mut state, 100, 30);
    assert_eq!(notice, " Alt+z works outside the palette");

    let mut tmux = agents_fail(TMUX_KEYMAP);
    press(&mut tmux, KeyCode::Char('b'), KeyModifiers::CONTROL);
    press(&mut tmux, KeyCode::Char('x'), KeyModifiers::NONE);
    let (notice, footer) = notice_and_footer(&mut tmux, 60, 16);
    assert_eq!(notice, " Ctrl+b x works outside the palette");
    assert!(footer.ends_with("⏎ go to pane"), "{footer:?}");
    press(&mut tmux, KeyCode::Char('b'), KeyModifiers::CONTROL);
    press(&mut tmux, KeyCode::Char('b'), KeyModifiers::CONTROL);
    let (notice, _) = notice_and_footer(&mut tmux, 60, 16);
    assert_eq!(notice, " Ctrl+b Ctrl+b works outside the palette");
    assert_eq!((tmux.mode(), tmux.query.as_str()), (Mode::Cards, "fail"));
}

#[test]
fn room_prefix_cancels_on_esc_paste_and_click_without_side_effects() {
    let mut state = agents_fail(RIMZ_KEYMAP);
    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    assert_eq!(
        press(&mut state, KeyCode::Esc, KeyModifiers::NONE),
        Some(KeyOutcome::Continue)
    );
    assert!(
        state.room_prefix_hint().is_none(),
        "Esc cancels the prefix without closing"
    );
    let (notice, _) = notice_and_footer(&mut state, 100, 30);
    assert!(!notice.contains("then"), "{notice:?}");
    type_keys(&mut state, "?");
    assert_eq!(state.query, "fail?");
    press(&mut state, KeyCode::Backspace, KeyModifiers::NONE);

    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    state.handle_event(Event::Paste("x".to_owned()), 10, None);
    assert_eq!(
        state.query, "failx",
        "a paste cancels the prefix, then pastes"
    );
    type_keys(&mut state, "?");
    assert_eq!(state.query, "failx?");

    let t0 = Instant::now();
    let _ = fixtures::render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    press(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    let (tab_x, tab_y) = state
        .frame_hits()
        .tabs
        .iter()
        .find(|tab| tab.mode == Mode::Commands)
        .map(|tab| (tab.columns.start, tab.y))
        .expect("Commands tab hit");
    send_left_click(&mut state, tab_x, tab_y, t0 + Duration::from_secs(1));
    assert_eq!(
        state.mode(),
        Mode::Commands,
        "a click cancels the prefix, then acts"
    );
    type_keys(&mut state, "?");
    assert!(state.query.ends_with('?'), "{:?}", state.query);
}

#[test]
fn room_prefix_never_answers_the_launch_ask() {
    let t0 = Instant::now();
    let at = |ms: u64| Some(t0 + Duration::from_millis(ms));
    let mut state = with_room_keys(
        PaletteState::new(Mode::Cards, None, "rimz-7552"),
        TMUX_KEYMAP,
    );
    state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    let pending = |state: &PaletteState| {
        state
            .launch_ask()
            .map(|ask| ask.pending_accept_at.is_some())
    };

    assert_eq!(
        press_at(
            &mut state,
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
            at(300)
        ),
        None
    );
    assert_eq!(
        press_at(&mut state, KeyCode::Char('y'), KeyModifiers::NONE, at(400)),
        None
    );
    assert_eq!(pending(&state), Some(false), "a swallowed y never answers");
    assert!(!state.tick_launch_ask(t0 + Duration::from_secs(2)));

    press_at(&mut state, KeyCode::Char('y'), KeyModifiers::NONE, at(500));
    assert_eq!(pending(&state), Some(true));
    assert_eq!(
        press_at(
            &mut state,
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
            at(502)
        ),
        None
    );
    assert_eq!(
        pending(&state),
        Some(false),
        "a consumed chord after y cancels the timed yes"
    );
    assert!(!state.tick_launch_ask(t0 + Duration::from_secs(2)));
    assert_eq!(
        press_at(&mut state, KeyCode::Char('n'), KeyModifiers::NONE, at(600)),
        None
    );
    assert!(
        state.launch_ask().is_some(),
        "non-Esc key after the dropped prefix is still swallowed"
    );

    assert_eq!(
        press_at(
            &mut state,
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
            at(650)
        ),
        None
    );
    assert_eq!(
        press_at(&mut state, KeyCode::Esc, KeyModifiers::NONE, at(700)),
        Some(KeyOutcome::AnswerLaunch(false)),
        "Esc after a dropped prefix must still decline the launch ask"
    );
    assert!(state.launch_ask().is_none());

    state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    press_at(
        &mut state,
        KeyCode::Char('b'),
        KeyModifiers::CONTROL,
        at(750),
    );
    assert!(state.close_takeover(), "the ask ends between the two keys");
    assert_eq!(
        press_at(&mut state, KeyCode::Char('?'), KeyModifiers::NONE, at(800)),
        None
    );
    assert_eq!((state.mode(), state.query.as_str()), (Mode::Cards, ""));

    state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    press_at(
        &mut state,
        KeyCode::Char('b'),
        KeyModifiers::CONTROL,
        at(850),
    );
    assert!(state.close_takeover(), "the ask ends before Esc");
    assert_eq!(
        press_at(&mut state, KeyCode::Esc, KeyModifiers::NONE, at(900)),
        Some(KeyOutcome::Close),
        "Esc after a silent prefix acts as if no prefix had been pressed"
    );

    state.open_launch_ask_at(
        LaunchAsk::UnmanagedCheckout {
            name: "scratch".to_owned(),
            path: "/tmp/scratch".to_owned(),
            text: "Create a worktree for scratch?".to_owned(),
        },
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    for (code, modifiers, ms) in [
        (KeyCode::Char('j'), KeyModifiers::NONE, 1000),
        (KeyCode::Char('b'), KeyModifiers::CONTROL, 1001),
        (KeyCode::Char('y'), KeyModifiers::NONE, 1002),
        (KeyCode::Enter, KeyModifiers::NONE, 1003),
    ] {
        press_at(&mut state, code, modifiers, at(ms));
    }
    assert!(
        state.launch_ask().is_some(),
        "a room key inside a key burst must not let its Enter answer yes"
    );
}

#[test]
fn ctrl_c_closes_and_silent_prefix_passes_esc_across_states() {
    let t0 = Instant::now();
    let ask = || LaunchAsk::UnmanagedCheckout {
        name: "scratch".to_owned(),
        path: "/tmp/scratch".to_owned(),
        text: "Create a worktree for scratch?".to_owned(),
    };

    let mut visible = agents_fail(RIMZ_KEYMAP);
    assert_eq!(
        press(&mut visible, KeyCode::Char('p'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert!(visible.room_prefix_hint().is_some());
    assert_eq!(
        press(&mut visible, KeyCode::Esc, KeyModifiers::NONE),
        Some(KeyOutcome::Continue),
        "visible prefix is still only canceled by Esc"
    );
    assert!(visible.room_prefix_hint().is_none());
    assert_eq!(
        press(&mut visible, KeyCode::Char('p'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        press(&mut visible, KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Close),
        "Ctrl-c after a visible room prefix must close"
    );

    let mut bound_ctrl_c = agents_fail(
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\n[keys.bind.normal]\n\"Ctrl+c\" = \"pane.close\"\n[keys.bind.prefix]\n\"Ctrl+c\" = \"pane.close\"\n",
    );
    assert_eq!(
        press(&mut bound_ctrl_c, KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Close),
        "Ctrl-c closes even if bound in normal mode"
    );
    assert_eq!(
        press(&mut bound_ctrl_c, KeyCode::Char('p'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        press(&mut bound_ctrl_c, KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Close),
        "Ctrl-c closes even if bound in prefix mode"
    );

    let mut went_silent = agents_fail(RIMZ_KEYMAP);
    assert_eq!(
        press(&mut went_silent, KeyCode::Char('p'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    went_silent.open_launch_ask_at(ask(), &["agents".to_owned(), "launch".to_owned()], Some(t0));
    assert_eq!(
        press_at(
            &mut went_silent,
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            Some(t0 + Duration::from_millis(300))
        ),
        None,
        "prefix that went silent still swallows non-Esc keys"
    );
    assert!(went_silent.launch_ask().is_some());
    assert_eq!(
        press(&mut went_silent, KeyCode::Char('p'), KeyModifiers::ALT),
        None
    );
    assert_eq!(
        press(&mut went_silent, KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Close),
        "Ctrl-c after a dropped prefix on a launch ask must close"
    );

    let mut went_silent_esc = agents_fail(RIMZ_KEYMAP);
    assert_eq!(
        press(&mut went_silent_esc, KeyCode::Char('p'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    went_silent_esc.open_launch_ask_at(
        ask(),
        &["agents".to_owned(), "launch".to_owned()],
        Some(t0),
    );
    assert_eq!(
        press(&mut went_silent_esc, KeyCode::Esc, KeyModifiers::NONE),
        Some(KeyOutcome::AnswerLaunch(false)),
        "Esc after a prefix that went silent must decline the ask"
    );

    let mut launching =
        with_room_keys(PaletteState::new(Mode::New, None, "rimz-7552"), TMUX_KEYMAP);
    launching.begin_launch(LaunchingSummary {
        profile: "brainstormer".to_owned(),
        model: None,
        place: "main".to_owned(),
        short_place: "main".to_owned(),
        verb: super::super::new_draft::LaunchingVerb::Launch,
        splits_pane: false,
    });
    assert_eq!(
        press(&mut launching, KeyCode::Char('b'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(
        press(&mut launching, KeyCode::Char('x'), KeyModifiers::NONE),
        None
    );
    assert_eq!(launching.active_notice(), None);
    assert_eq!(
        press(&mut launching, KeyCode::Char('b'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(
        press(&mut launching, KeyCode::Esc, KeyModifiers::NONE),
        Some(KeyOutcome::Continue),
        "Esc after a dropped prefix while launching must show the launch notice"
    );
    assert_eq!(
        launching.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "still launching; ^c closes and lets it finish".to_owned(),
        })
    );
    assert_eq!(
        press(&mut launching, KeyCode::Char('b'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(
        press(&mut launching, KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Close),
        "Ctrl-c after a dropped prefix while launching must close"
    );

    let mut running_output = with_room_keys(fixture_state("output.running"), TMUX_KEYMAP);
    assert_eq!(
        press(
            &mut running_output,
            KeyCode::Char('b'),
            KeyModifiers::CONTROL
        ),
        None
    );
    assert_eq!(
        press(&mut running_output, KeyCode::Char('j'), KeyModifiers::NONE),
        None
    );
    assert_eq!(
        press(
            &mut running_output,
            KeyCode::Char('b'),
            KeyModifiers::CONTROL
        ),
        None
    );
    assert_eq!(
        press(&mut running_output, KeyCode::Esc, KeyModifiers::NONE),
        Some(KeyOutcome::CancelOutput),
        "Esc after a dropped prefix on running output must cancel"
    );
    assert_eq!(
        press(
            &mut running_output,
            KeyCode::Char('b'),
            KeyModifiers::CONTROL
        ),
        None
    );
    assert_eq!(
        press(
            &mut running_output,
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        ),
        Some(KeyOutcome::Close),
        "Ctrl-c after a dropped prefix on running output must close"
    );

    let mut small = agents_fail(TMUX_KEYMAP);
    let _ = small.handle_event(Event::Resize(30, 6), 10, Some(t0));
    assert_eq!(
        press(&mut small, KeyCode::Char('b'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(
        press(&mut small, KeyCode::Esc, KeyModifiers::NONE),
        Some(KeyOutcome::Close),
        "Esc after a dropped prefix below 32x8 must close"
    );
    assert_eq!(
        press(&mut small, KeyCode::Char('b'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(
        press(&mut small, KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Close),
        "Ctrl-c after a dropped prefix below 32x8 must close"
    );
}

#[test]
fn room_keymap_decides_which_chords_the_palette_answers() {
    let mut native = agents_fail("[room]\nstyle = \"native\"\n");
    press(
        &mut native,
        KeyCode::Char('P'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    );
    assert_eq!(
        (native.mode(), native.query.as_str()),
        (Mode::Cards, "fail"),
        "native style binds no palette keys"
    );

    let mut unloaded = fixture_state("agents.inbox-shared-role");
    type_keys(&mut unloaded, "fail");
    press(
        &mut unloaded,
        KeyCode::Char('P'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    );
    press(&mut unloaded, KeyCode::Char('p'), KeyModifiers::ALT);
    type_keys(&mut unloaded, "?");
    assert_eq!(
        (unloaded.mode(), unloaded.query.as_str()),
        (Mode::Cards, "fail?"),
        "a key before the keymap loads behaves as today"
    );

    let mut custom = agents_fail(
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\n[keys.bind.normal]\n\"Alt+o\" = \"palette.cards\"\n",
    );
    press(
        &mut custom,
        KeyCode::Char('P'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    );
    assert_eq!(custom.mode(), Mode::Commands);
    assert_eq!(
        press(&mut custom, KeyCode::Char('o'), KeyModifiers::ALT),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        (custom.mode(), custom.query.as_str()),
        (Mode::Cards, "fail")
    );

    let mut editor = with_room_keys(
        fixture_state("new.prompt"),
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\nprefix = \"Ctrl+a\"\n",
    );
    let before = editor.prompt_editor().expect("prompt editor").area.cursor();
    press(&mut editor, KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert_eq!(
        press(&mut editor, KeyCode::Char('a'), KeyModifiers::CONTROL),
        Some(KeyOutcome::Continue)
    );
    let (notice, _) = notice_and_footer(&mut editor, 100, 30);
    assert!(notice.starts_with(" Ctrl+a, then  / Agents"), "{notice:?}");
    press(&mut editor, KeyCode::Esc, KeyModifiers::NONE);
    let area = &editor
        .prompt_editor()
        .expect("Esc cancels only the prefix")
        .area;
    assert_eq!(
        area.cursor(),
        before,
        "the room prefix wins over the editor's line start"
    );
    assert_ne!(
        press(&mut editor, KeyCode::Char('e'), KeyModifiers::CONTROL),
        Some(KeyOutcome::OpenExternalEditor),
        "a consumed chord disarms a pending Ctrl+x"
    );

    let mut upper =
        agents_fail("[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\nprefix = \"Ctrl+B\"\n");
    press(&mut upper, KeyCode::Char('b'), KeyModifiers::CONTROL);
    let (notice, _) = notice_and_footer(&mut upper, 100, 30);
    assert!(
        notice.starts_with(" Ctrl+b, then  / Agents"),
        "a prefix written Ctrl+B is the key a terminal sends as Ctrl+b: {notice:?}"
    );
    press(&mut upper, KeyCode::Char('?'), KeyModifiers::NONE);
    assert_eq!(upper.mode(), Mode::Keys);

    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("config.toml");
    let env = BTreeMap::from([(
        "RIMZ_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    rimz::utils::env::with_frame(env, dir.path().to_path_buf(), || {
        const SAVED: &str = "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\n";
        std::fs::write(&config_path, SAVED).expect("write saved config");
        let mut state = PaletteState::new(Mode::Commands, None, "rimz-7552");
        state.ensure_commands_loaded(jiff::Timestamp::now());

        std::fs::write(
            &config_path,
            format!("{SAVED}[keys.bind.normal]\n\"Alt+o\" = \"palette.cards\"\n"),
        )
        .expect("bind Alt+o");
        state.set_query(">reload".to_owned());
        state.open_output_view_from_commands(vec!["reload".to_owned()], true, false);
        state.output_view_mut().expect("output view").status =
            super::super::output::OutputStatus::Exited {
                code: Some(1),
                elapsed: Duration::from_millis(50),
            };
        {
            use std::os::unix::process::ExitStatusExt as _;
            state.finish_output_view_run(rimz::proc::stream::EndKind::Exited(
                std::process::ExitStatus::from_raw(1 << 8),
            ));
        }
        press(&mut state, KeyCode::Esc, KeyModifiers::NONE);
        press(&mut state, KeyCode::Char('o'), KeyModifiers::ALT);
        assert_eq!(
            state.mode(),
            Mode::Cards,
            "after a reload re-reads saved keys, the popup answers the newly saved chord"
        );

        std::fs::write(
            &config_path,
            format!(
                "{SAVED}[keys.bind.normal]\n\"Alt+o\" = \"palette.cards\"\n\"Alt+i\" = \"keys.help\"\n"
            ),
        )
        .expect("bind Alt+i");
        state.begin_setting_write(super::super::settings::PendingSettingWrite {
            setting: super::super::settings::setting_by_key("theme.scheme").expect("theme.scheme"),
            display_value: "default".to_owned(),
            is_unset: true,
        });
        state.finish_act(ActOutcome::Success);
        press(&mut state, KeyCode::Char('i'), KeyModifiers::ALT);
        assert_eq!(
            state.mode(),
            Mode::Keys,
            "after a settings write, the popup answers the newly saved chord"
        );
    });
}

#[test]
fn new_picker_double_click_tracks_cursor_across_longer_and_shorter_values() {
    let t0 = Instant::now();
    let mut state = fixture_state("new.profiles");
    for ch in "brain --model neon".chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    assert_eq!(state.query, "+brain --model neon");
    assert_eq!(state.cursor, state.query.len());

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (mx, my) = form_row_center(&state, &FormRowTarget::NewField(FormField::Model));
    assert_eq!(
        send_left_click(&mut state, mx, my, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.active_form_field(), Some(FormField::Model));

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let haiku_idx = state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| {
            matches!(
                &r.id,
                RowHitId::NewPicker(FormField::Model, PickerChoice::ModelEntry(name))
                    if name == "haiku"
            )
        })
        .expect("haiku model row");
    let (hx, hy) = row_center(&state, haiku_idx);
    assert_eq!(
        send_left_click(&mut state, hx, hy, t0 + Duration::from_millis(50)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_left_click(&mut state, hx, hy, t0 + Duration::from_millis(150)),
        Some(KeyOutcome::Continue)
    );
    assert!(state.field.is_none());
    assert_eq!(state.query, "+brain --model haiku");
    assert_eq!(
        state.cursor,
        state.query.len(),
        "double-clicking a longer model value must move cursor to end of replacement token"
    );
    let after_haiku = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let haiku_input: String = (0..100).map(|x| after_haiku[(x, 1)].symbol()).collect();
    assert!(
        haiku_input.contains("+ brain --model haiku█"),
        "rendered input line must show cursor after replacement token: {haiku_input:?}"
    );
    assert!(
        state.footer().contains("--model haiku"),
        "footer must carry the committed model: {}",
        state.footer()
    );

    let (mx2, my2) = form_row_center(&state, &FormRowTarget::NewField(FormField::Model));
    assert_eq!(
        send_left_click(&mut state, mx2, my2, t0 + Duration::from_millis(800)),
        Some(KeyOutcome::Continue)
    );
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let neon_idx = state
        .frame_hits()
        .list_rows
        .iter()
        .position(|r| {
            matches!(
                &r.id,
                RowHitId::NewPicker(FormField::Model, PickerChoice::ModelEntry(name))
                    if name == "neon"
            )
        })
        .expect("neon model row");
    let (nx, ny) = row_center(&state, neon_idx);
    assert_eq!(
        send_left_click(&mut state, nx, ny, t0 + Duration::from_millis(850)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        send_left_click(&mut state, nx, ny, t0 + Duration::from_millis(950)),
        Some(KeyOutcome::Continue)
    );
    assert!(state.field.is_none());
    assert_eq!(state.query, "+brain --model neon");
    assert_eq!(state.cursor, state.query.len());
    let after_neon = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let neon_input: String = (0..100).map(|x| after_neon[(x, 1)].symbol()).collect();
    assert!(
        neon_input.contains("+ brain --model neon█"),
        "rendered input line must show cursor after shorter replacement token: {neon_input:?}"
    );
}

#[test]
fn tab_row_tiles_gaplessly_and_shrinks_inactive_tabs_below_full_width() {
    let t0 = Instant::now();
    let full_widths = [
        (Mode::Cards, "Agents", "A", 8u16, 9u16),
        (Mode::New, "+ New", "+", 7u16, 8u16),
        (Mode::Commands, "> Commands", ">", 12u16, 13u16),
        (Mode::Keys, "? Keys", "?", 8u16, 8u16),
    ];

    for width in [100u16, 60, 39] {
        let mut state = fixture_state("agents.populated");
        let buf = fixtures::render_state_buffer(&mut state, width, 16, true);
        let row0: String = (0..39).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(
            row0, " [Agents]  + New   > Commands   ? Keys ",
            "width {width} must draw full-width tab spacing with one gap cell between tabs"
        );
        let tabs = &state.frame_hits().tabs;
        assert_eq!(tabs.len(), 4, "width {width} must draw all 4 tabs");
        for (hit, (mode, label, _, _, expected_hit_w)) in tabs.iter().zip(full_widths) {
            assert_eq!(hit.mode, mode);
            assert_eq!(hit.y, 0);
            assert_eq!(
                hit.columns.end - hit.columns.start,
                expected_hit_w,
                "width {width} tab {label} must span text + padding + trailing gap (if not last)"
            );
            assert!(
                find_text_cell_on_row(&buf, 0, label).is_some(),
                "width {width} must render full label {label}"
            );
        }
        for pair in tabs.windows(2) {
            assert_eq!(
                pair[0].columns.end, pair[1].columns.start,
                "width {width} tabs must tile without dead cells: {tabs:?}"
            );
        }
        assert_eq!(
            state.frame_hits().hit_at(0, 0),
            None,
            "width {width} left margin cell must stay inert"
        );
        if width > 39 {
            assert_eq!(
                state.frame_hits().hit_at(tabs[3].columns.end, 0),
                None,
                "width {width} cell after last tab must stay inert"
            );
        }
        let gap_after_agents = tabs[0].columns.end - 1;
        let gap_after_new = tabs[1].columns.end - 1;
        let gap_after_commands = tabs[2].columns.end - 1;
        assert_eq!(
            state.frame_hits().hit_at(gap_after_agents, 0),
            Some(HitTarget::Tab(Mode::Cards))
        );
        assert_eq!(
            send_left_click(&mut state, gap_after_new, 0, t0),
            Some(KeyOutcome::Continue),
            "width {width} gap after + New must switch to New"
        );
        assert_eq!(state.mode(), Mode::New);
        let _ = fixtures::render_state_buffer(&mut state, width, 16, true);
        assert_eq!(
            send_left_click(
                &mut state,
                gap_after_agents,
                0,
                t0 + Duration::from_millis(50)
            ),
            Some(KeyOutcome::Continue),
            "width {width} gap after Agents must switch to Agents"
        );
        assert_eq!(state.mode(), Mode::Cards);
        let _ = fixtures::render_state_buffer(&mut state, width, 16, true);
        assert_eq!(
            send_left_click(
                &mut state,
                gap_after_commands,
                0,
                t0 + Duration::from_millis(100)
            ),
            Some(KeyOutcome::Continue),
            "width {width} gap after > Commands must switch to Commands"
        );
        assert_eq!(state.mode(), Mode::Commands);
    }

    for width in [38u16, 35, 32] {
        for (active_mode, active_label, _, active_w, _) in full_widths {
            let mut state = PaletteState::new(active_mode, Some(pane(1)), "rimz-7552");
            let buf = fixtures::render_state_buffer(&mut state, width, 8, true);
            let tabs = &state.frame_hits().tabs;
            assert_eq!(
                tabs.len(),
                4,
                "width {width} active {active_mode:?} must draw all 4 tabs"
            );
            for (hit, (mode, full, short, full_w, _)) in tabs.iter().zip(full_widths) {
                assert_eq!(hit.mode, mode);
                let expected_w = if mode == active_mode { full_w } else { 3 };
                assert_eq!(
                    hit.columns.end - hit.columns.start,
                    expected_w,
                    "width {width} active {active_mode:?} tab {mode:?} target width"
                );
                let cell_text: String = (hit.columns.start..hit.columns.end)
                    .map(|x| buf[(x, 0)].symbol())
                    .collect();
                if mode == active_mode {
                    assert_eq!(cell_text, format!("[{full}]"));
                } else {
                    assert_eq!(cell_text, format!(" {short} "));
                }
            }
            for pair in tabs.windows(2) {
                assert_eq!(
                    pair[0].columns.end, pair[1].columns.start,
                    "width {width} active {active_mode:?} shrunk tabs must tile without gaps: {tabs:?}"
                );
            }
            assert!(find_text_cell_on_row(&buf, 0, &format!("[{active_label}]")).is_some());
            assert_eq!(
                tabs.iter()
                    .find(|t| t.mode == active_mode)
                    .map(|t| t.columns.end - t.columns.start),
                Some(active_w)
            );
        }
    }

    let mut narrow = fixture_state("agents.populated");
    let buf32 = fixtures::render_state_buffer(&mut narrow, 32, 8, true);
    let keys_hit = narrow
        .frame_hits()
        .tabs
        .iter()
        .find(|t| t.mode == Mode::Keys)
        .expect("Keys tab hit at 32 columns")
        .clone();
    assert_eq!(keys_hit.columns.end - keys_hit.columns.start, 3);
    assert_eq!(buf32[(keys_hit.columns.start, 0)].symbol(), " ");
    assert_eq!(buf32[(keys_hit.columns.start + 1, 0)].symbol(), "?");
    assert_eq!(buf32[(keys_hit.columns.start + 2, 0)].symbol(), " ");

    let active_hit = narrow.frame_hits().tabs[0].clone();
    assert_eq!(
        send_left_click(&mut narrow, active_hit.columns.start + 1, 0, t0),
        None,
        "clicking active tab at 32 columns must do nothing"
    );
    if let Some((rx, ry)) = find_text_cell_on_row(&buf32, 0, "rimz-7552") {
        assert_eq!(
            send_left_click(&mut narrow, rx, ry, t0 + Duration::from_millis(50)),
            None,
            "room name at 32 columns must remain inert"
        );
    }
    for col in keys_hit.columns.clone() {
        let mut click_case = fixture_state("agents.populated");
        let _ = fixtures::render_state_buffer(&mut click_case, 32, 8, true);
        assert_eq!(
            send_left_click(&mut click_case, col, 0, t0 + Duration::from_millis(100)),
            Some(KeyOutcome::Continue),
            "clicking cell {col} of 3-cell shrunk Keys target at 32 cols must switch to Keys"
        );
        assert_eq!(click_case.mode(), Mode::Keys);
    }
}

#[test]
fn input_line_click_places_cursor_at_clicked_cell_and_preserves_non_movable_fields() {
    let t0 = Instant::now();

    let mut state = fixture_state("agents.populated");
    state.set_query("alpha beta".to_owned());
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (a_x, y) = find_text_cell_on_row(&buf, 1, "alpha beta").expect("query on row 1");
    assert_eq!(state.cursor, "alpha beta".len());

    assert_eq!(
        send_left_click(&mut state, a_x, y, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.cursor, 0, "click on first char must put cursor at 0");

    let buf_after_zero = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (p_x, _) = find_text_cell_on_row(&buf_after_zero, 1, "pha").expect("pha after cursor");
    assert_eq!(
        send_left_click(&mut state, p_x, y, t0 + Duration::from_millis(50)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        state.cursor, 2,
        "click after block cursor must account for cursor cell and land before 'p'"
    );

    let buf_mid = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let (block_x, _) = find_text_cell_on_row(&buf_mid, 1, "█").expect("block cursor");
    assert_eq!(
        send_left_click(&mut state, block_x, y, t0 + Duration::from_millis(100)),
        None,
        "clicking directly on the current cursor cell while typing must be a no-op"
    );
    assert_eq!(state.cursor, 2);

    assert_eq!(
        send_left_click(&mut state, block_x - 1, y, t0 + Duration::from_millis(150)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        state.cursor, 1,
        "clicking cell before cursor lands before 'l'"
    );

    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert_eq!(
        send_left_click(&mut state, a_x + 30, y, t0 + Duration::from_millis(200)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        state.cursor,
        state.query.len(),
        "clicking past end of query must place cursor at end"
    );

    let mut new_state = fixture_state("new.profiles");
    new_state.set_query("+brain --model neon".to_owned());
    let new_buf = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let (m_x, _) = find_text_cell_on_row(&new_buf, 1, "model").expect("model token");
    assert_eq!(
        send_left_click(&mut new_state, m_x, 1, t0 + Duration::from_millis(300)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        new_state.cursor,
        "+brain --".len(),
        "sigil offset must align click on --model to 'm'"
    );
    let _ = fixtures::render_state_buffer(&mut new_state, 100, 30, true);
    let (plus_x, _) = find_text_cell_on_row(&new_buf, 1, "+").expect("+ sigil");
    assert_eq!(
        send_left_click(&mut new_state, plus_x, 1, t0 + Duration::from_millis(350)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        new_state.cursor, 1,
        "clicking sigil must clamp cursor to start of editable text after prefix"
    );

    let mut wt = fixture_state("new.profiles");
    wt.seed_new_worktree();
    assert_eq!(wt.query, "+ -w --from-trunk");
    assert_eq!(wt.cursor, 1);
    let wt_buf = fixtures::render_state_buffer(&mut wt, 100, 30, true);
    let (f_x, _) = find_text_cell_on_row(&wt_buf, 1, "from-trunk").expect("from-trunk");
    assert_eq!(
        send_left_click(&mut wt, f_x, 1, t0 + Duration::from_millis(400)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(wt.cursor, "+ -w --".len());

    let mut wide = fixture_state("agents.populated");
    wide.set_query("漢a字b".to_owned());
    let wide_buf = fixtures::render_state_buffer(&mut wide, 100, 30, true);
    let (han_x, _) = find_text_cell_on_row(&wide_buf, 1, "漢").expect("wide char");
    assert_eq!(
        send_left_click(&mut wide, han_x + 1, 1, t0 + Duration::from_millis(450)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        wide.cursor, 0,
        "clicking second cell of wide char must map to start of cluster"
    );
    let wide_buf2 = fixtures::render_state_buffer(&mut wide, 100, 30, true);
    let (zi_x, _) = find_text_cell_on_row(&wide_buf2, 1, "字").expect("second wide char");
    assert_eq!(
        send_left_click(&mut wide, zi_x, 1, t0 + Duration::from_millis(500)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(wide.cursor, "漢a".len());

    let zwj = "\u{1F469}\u{200D}\u{1F4BB}";
    let mut joined = fixture_state("agents.populated");
    joined.set_query(format!("{zwj}ab"));
    let joined_buf = fixtures::render_state_buffer(&mut joined, 100, 30, true);
    let (a_before_cursor_x, _) =
        find_text_cell_on_row(&joined_buf, 1, "ab").expect("ab before the cursor");
    assert_eq!(
        send_left_click(
            &mut joined,
            a_before_cursor_x,
            1,
            t0 + Duration::from_millis(510)
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        joined.cursor,
        zwj.len(),
        "a click on `a` after a ZWJ emoji before the cursor lands before `a`"
    );
    let joined_buf = fixtures::render_state_buffer(&mut joined, 100, 30, true);
    let (emoji_x, _) = find_text_cell_on_row(&joined_buf, 1, zwj).expect("ZWJ emoji");
    assert_eq!(
        send_left_click(&mut joined, emoji_x + 1, 1, t0 + Duration::from_millis(520)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(joined.cursor, 0);
    let joined_buf = fixtures::render_state_buffer(&mut joined, 100, 30, true);
    let (a_after_cursor_x, _) =
        find_text_cell_on_row(&joined_buf, 1, "ab").expect("ab after the cursor");
    assert_eq!(
        send_left_click(
            &mut joined,
            a_after_cursor_x,
            1,
            t0 + Duration::from_millis(530)
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        joined.cursor,
        zwj.len(),
        "a click on `a` after a ZWJ emoji after the cursor lands before `a`"
    );

    let mut scrolled = fixture_state("agents.populated");
    let long_q = "0123456789abcdefghijklmnopqrstuvwxyz0123456789";
    scrolled.set_query(long_q.to_owned());
    let scroll_buf = fixtures::render_state_buffer(&mut scrolled, 32, 8, true);
    let (ell_x, _) = find_text_cell_on_row(&scroll_buf, 1, "…").expect("scrolled ellipsis");
    let (z_x, _) = find_text_cell_on_row(&scroll_buf, 1, "z").expect("visible char after scroll");
    assert_eq!(
        send_left_click(&mut scrolled, z_x, 1, t0 + Duration::from_millis(550)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        scrolled.cursor,
        long_q.find('z').expect("z offset"),
        "clicking visible char in horizontally scrolled query must account for scroll offset and ellipsis"
    );
    let _ = fixtures::render_state_buffer(&mut scrolled, 32, 8, true);
    assert!(scrolled.query.is_char_boundary(scrolled.cursor));
    assert!(ell_x < z_x);

    let (block_x, _) = find_text_cell_on_row(&scroll_buf, 1, "█").expect("block cursor");
    let suffix_cells = usize::from(block_x - ell_x - 1);
    let edge_q = format!("{}{zwj}{}", "0".repeat(20), "t".repeat(suffix_cells - 2));
    let mut edge = fixture_state("agents.populated");
    edge.set_query(edge_q.clone());
    let edge_buf = fixtures::render_state_buffer(&mut edge, 32, 8, true);
    let (edge_ell_x, _) = find_text_cell_on_row(&edge_buf, 1, "…").expect("scrolled ellipsis");
    let first_visible = edge_buf[(edge_ell_x + 1, 1)].symbol().to_owned();
    assert_eq!(
        send_left_click(
            &mut edge,
            edge_ell_x + 1,
            1,
            t0 + Duration::from_millis(560)
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        (first_visible.as_str(), edge.cursor),
        (zwj, 20),
        "a scroll edge inside a ZWJ emoji keeps the whole grapheme and a click lands before it in {edge_q:?}"
    );

    let mut picker = fixture_state("new.profiles");
    picker.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(picker.field.is_some());
    let picker_buf = fixtures::render_state_buffer(&mut picker, 100, 30, true);
    assert!(picker.frame_hits().input_field.is_none());
    let (col_x, _) = find_text_cell_on_row(&picker_buf, 1, "model:").expect("model crumb");
    assert_eq!(
        send_left_click(&mut picker, col_x + 7, 1, t0 + Duration::from_millis(650)),
        None,
        "non-movable picker field click keeps no-op behaviour"
    );
}

#[test]
fn below_minimum_size_ignores_keys_and_paste_keeps_esc_and_ctrl_c_and_preserves_state_on_grow() {
    let t0 = Instant::now();
    let mut state = fixture_state("agents.populated");
    state.set_query("pal".to_owned());
    let before_buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let before_screen = fixtures::buffer_text(&before_buf);
    let before_selected = state.selected;
    let before_query = state.query.clone();
    let before_cursor = state.cursor;

    for (w, h) in [(31u16, 8u16), (32, 7), (30, 6)] {
        let mut driver = LoopDriver::new(false, t0);
        driver.dirty = false;
        driver.dirty_from_input = false;
        assert_eq!(
            driver.apply_event_at(Some(Event::Resize(w, h)), &mut state, Some(t0)),
            None
        );
        let _ = fixtures::render_state_buffer(&mut state, w, h, true);
        driver.dirty = false;
        driver.dirty_from_input = false;

        for (code, mods) in [
            (KeyCode::Char('x'), KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::BackTab, KeyModifiers::SHIFT),
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Down, KeyModifiers::NONE),
            (KeyCode::Up, KeyModifiers::NONE),
            (KeyCode::Backspace, KeyModifiers::NONE),
            (KeyCode::Char('u'), KeyModifiers::CONTROL),
        ] {
            let key_event = Event::Key(ratatui::crossterm::event::KeyEvent::new(code, mods));
            assert_eq!(
                driver.apply_event_at(Some(key_event), &mut state, Some(t0)),
                None,
                "size {w}x{h} must ignore {code:?} {mods:?}"
            );
            assert!(
                !driver.dirty && !driver.dirty_from_input,
                "ignored key {code:?} below 32x8 must not mark driver dirty"
            );
        }
        assert_eq!(
            driver.apply_event_at(
                Some(Event::Paste("injected".to_owned())),
                &mut state,
                Some(t0),
            ),
            None
        );
        assert!(
            !driver.dirty && !driver.dirty_from_input,
            "paste below 32x8 must not mark driver dirty"
        );
        assert_eq!(send_left_click(&mut state, 2, 0, t0), None);
        assert_eq!(send_wheel(&mut state, 2, 3, true, t0), None);
        assert_eq!(
            driver.apply_palette_event_at(
                PaletteEvent::SelectTab(Mode::Commands),
                &mut state,
                Some(t0),
            ),
            None,
            "size {w}x{h} must drop tab-select requests"
        );
        assert!(
            !driver.dirty && !driver.dirty_from_input,
            "dropped tab-select below 32x8 must not mark driver dirty"
        );
        assert_eq!(
            state.mode(),
            Mode::Cards,
            "size {w}x{h} must not switch tabs"
        );

        assert_eq!(state.query, before_query, "size {w}x{h} changed query");
        assert_eq!(state.cursor, before_cursor, "size {w}x{h} changed cursor");
        assert_eq!(
            state.selected, before_selected,
            "size {w}x{h} changed selection"
        );
        assert!(state.card_actions().is_none());
        assert_eq!(state.notice, None);
    }

    assert_eq!(
        state.handle_event(Event::Resize(100, 30), 10, Some(t0)),
        None
    );
    let after_grow_buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert_eq!(
        fixtures::buffer_text(&after_grow_buf),
        before_screen,
        "growing back from below 32x8 must restore exact frame and state"
    );
    assert_eq!(
        state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Char('e'),
                KeyModifiers::NONE,
            )),
            10,
            Some(t0),
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.query, "pale");
    assert_eq!(
        state.handle_event(PaletteEvent::SelectTab(Mode::Commands), 10, Some(t0)),
        Some(KeyOutcome::Continue),
        "growing back to 32x8 or larger must accept tab-select requests again"
    );
    assert_eq!(state.mode(), Mode::Commands);

    let mut esc_state = fixture_state("agents.populated");
    esc_state.set_query("pal".to_owned());
    let _ = fixtures::render_state_buffer(&mut esc_state, 30, 6, true);
    assert_eq!(
        esc_state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Char('j'),
                KeyModifiers::NONE,
            )),
            10,
            Some(t0),
        ),
        None,
        "j must still be ignored below 32x8"
    );
    assert_eq!(
        esc_state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )),
            10,
            Some(t0),
        ),
        Some(KeyOutcome::Close),
        "one Esc below 32x8 must close the palette"
    );

    let mut ctrl_c_state = fixture_state("agents.populated");
    let _ = fixtures::render_state_buffer(&mut ctrl_c_state, 30, 6, true);
    assert_eq!(
        ctrl_c_state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            )),
            10,
            Some(t0),
        ),
        Some(KeyOutcome::Close),
        "Ctrl-c below 32x8 must close palette"
    );

    let mut act_state = fixture_state("commands.act-running");
    assert!(act_state.is_act_running());
    let _ = fixtures::render_state_buffer(&mut act_state, 30, 6, true);
    assert!(
        act_state.is_act_running(),
        "shrinking below 32x8 must not interrupt a running act"
    );
    assert_eq!(
        act_state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
            )),
            10,
            Some(t0),
        ),
        None
    );
    assert!(act_state.is_act_running());
    assert_eq!(
        act_state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )),
            10,
            Some(t0),
        ),
        Some(KeyOutcome::CancelAct),
        "Esc below 32x8 while act runs must still cancel the act"
    );

    let mut loading_state = fixture_state("new.loading");
    assert!(loading_state.launch_state().is_loading());
    let _ = fixtures::render_state_buffer(&mut loading_state, 30, 6, true);
    assert!(
        loading_state.launch_state().is_loading(),
        "shrinking below 32x8 must not interrupt loading"
    );
    assert_eq!(
        loading_state.handle_event(
            Event::Key(ratatui::crossterm::event::KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
            )),
            10,
            Some(t0),
        ),
        None
    );
    assert_eq!(loading_state.query, "+");
    assert!(loading_state.launch_state().is_loading());
}

#[test]
fn click_at_or_left_of_first_option_with_no_profile_places_cursor_before_space() {
    let t0 = Instant::now();

    let mut typing_end = fixture_state("new.profiles");
    typing_end.set_query("+ --new-pane".to_owned());
    assert_eq!(typing_end.cursor, "+ --new-pane".len());
    let buf = fixtures::render_state_buffer(&mut typing_end, 100, 30, true);
    let (flag_x, _) = find_text_cell_on_row(&buf, 1, "--new-pane").expect("flag token");
    assert_eq!(
        send_left_click(&mut typing_end, flag_x, 1, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        typing_end.cursor, 1,
        "clicking the first flag with no profile must put cursor before the leading space"
    );
    typing_end.handle_key(KeyCode::Char('b'), KeyModifiers::NONE, 10);
    assert_eq!(typing_end.query, "+b --new-pane");

    let mut typing_front = fixture_state("new.profiles");
    typing_front.set_query("+ --new-pane".to_owned());
    typing_front.cursor = 1;
    let buf_front = fixtures::render_state_buffer(&mut typing_front, 100, 30, true);
    let (flag_x_front, _) = find_text_cell_on_row(&buf_front, 1, "--new-pane").expect("flag");
    assert_eq!(
        send_left_click(
            &mut typing_front,
            flag_x_front,
            1,
            t0 + Duration::from_millis(50)
        ),
        None
    );
    assert_eq!(typing_front.cursor, 1);
    assert_eq!(
        send_left_click(
            &mut typing_front,
            flag_x_front + 1,
            1,
            t0 + Duration::from_millis(100),
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        typing_front.cursor, 3,
        "clicking inside the flag past its first character must move cursor there"
    );

    let mut no_space = fixture_state("new.profiles");
    no_space.set_query("+--new-pane".to_owned());
    let no_space_buf = fixtures::render_state_buffer(&mut no_space, 100, 30, true);
    let (dash_x, _) = find_text_cell_on_row(&no_space_buf, 1, "--new-pane").expect("flag");
    assert_eq!(
        send_left_click(&mut no_space, dash_x, 1, t0 + Duration::from_millis(200)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(no_space.query, "+ --new-pane");
    assert_eq!(no_space.cursor, 1);
    for ch in "debugger".chars() {
        no_space.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
    assert_eq!(no_space.query, "+debugger --new-pane");

    let mut pasted = fixture_state("new.profiles");
    pasted.set_query("+rimz agents launch --new-pane".to_owned());
    let pasted_buf = fixtures::render_state_buffer(&mut pasted, 100, 30, true);
    let (pasted_x, _) = find_text_cell_on_row(&pasted_buf, 1, "--new-pane").expect("flag");
    assert_eq!(
        send_left_click(&mut pasted, pasted_x, 1, t0 + Duration::from_millis(250)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(pasted.query, "+ --new-pane");
    assert_eq!(pasted.cursor, 1);
}

#[test]
fn esc_hold_pairs_alt_chords_and_preserves_other_events() {
    use ratatui::crossterm::event::KeyEvent;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    let t0 = Instant::now();
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let hold_window = Duration::from_millis(30);
    let main_timeout = Duration::from_millis(50);

    let mut driver = LoopDriver::new(false, t0);
    let queue = RefCell::new(VecDeque::from([
        esc.clone(),
        Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
    ]));
    let mut polls = Vec::new();
    let paired = driver
        .next_palette_event(
            main_timeout,
            false,
            || None,
            |wait| -> std::io::Result<bool> {
                polls.push(wait);
                Ok(!queue.borrow().is_empty())
            },
            || Ok(queue.borrow_mut().pop_front().expect("queued event")),
        )
        .expect("pair alt+j");
    assert_eq!(polls, vec![main_timeout, hold_window]);
    assert_eq!(
        paired,
        Some(PaletteEvent::Terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::ALT,
        ))))
    );
    let mut state = with_room_keys(fixture_state("agents.populated"), RIMZ_KEYMAP);
    assert_eq!(
        driver.apply_palette_event_at(paired.expect("alt+j"), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.query, "");
    let (notice, _) = notice_and_footer(&mut state, 100, 30);
    assert!(
        notice.contains("Alt+j works outside the palette"),
        "split Alt+j must resolve as Alt+j without closing or typing: {notice:?}"
    );

    let shift_queue = RefCell::new(VecDeque::from([
        esc.clone(),
        Event::Key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT)),
    ]));
    let shift_paired = driver
        .next_palette_event(
            main_timeout,
            false,
            || None,
            |_| -> std::io::Result<bool> { Ok(!shift_queue.borrow().is_empty()) },
            || Ok(shift_queue.borrow_mut().pop_front().expect("queued event")),
        )
        .expect("pair alt+J");
    assert_eq!(
        shift_paired,
        Some(PaletteEvent::Terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('J'),
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        ))))
    );
    assert_eq!(
        driver.apply_palette_event_at(shift_paired.expect("alt+J"), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.query, "");
    let (shift_notice, _) = notice_and_footer(&mut state, 100, 30);
    assert!(
        shift_notice.contains("Alt+J works outside the palette"),
        "split Esc + Shift+J must resolve as Alt+J: {shift_notice:?}"
    );

    let tab_queue = RefCell::new(VecDeque::from([
        esc.clone(),
        Event::Key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT)),
    ]));
    let tab_paired = driver
        .next_palette_event(
            main_timeout,
            false,
            || None,
            |_| -> std::io::Result<bool> { Ok(!tab_queue.borrow().is_empty()) },
            || Ok(tab_queue.borrow_mut().pop_front().expect("queued event")),
        )
        .expect("pair alt+P");
    assert_eq!(
        driver.apply_palette_event_at(tab_paired.expect("alt+P"), &mut state, Some(t0)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);

    let timeout_queue = RefCell::new(VecDeque::from([esc.clone()]));
    let mut timeout_polls = Vec::new();
    let lone = driver
        .next_palette_event(
            main_timeout,
            false,
            || None,
            |wait| -> std::io::Result<bool> {
                timeout_polls.push(wait);
                Ok(!timeout_queue.borrow().is_empty())
            },
            || Ok(timeout_queue.borrow_mut().pop_front().expect("queued esc")),
        )
        .expect("lone esc timeout");
    assert_eq!(timeout_polls, vec![main_timeout, hold_window]);
    assert_eq!(lone, Some(PaletteEvent::Terminal(esc.clone())));
    let mut closing = fixture_state("agents.populated");
    assert_eq!(
        driver.apply_palette_event_at(lone.expect("lone esc"), &mut closing, Some(t0)),
        Some(KeyOutcome::Close)
    );

    let double_esc_queue = RefCell::new(VecDeque::from([
        esc.clone(),
        esc.clone(),
        Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
    ]));
    let first_esc = driver
        .next_palette_event(
            main_timeout,
            false,
            || None,
            |_| -> std::io::Result<bool> { Ok(!double_esc_queue.borrow().is_empty()) },
            || {
                Ok(double_esc_queue
                    .borrow_mut()
                    .pop_front()
                    .expect("queued event"))
            },
        )
        .expect("first of two Escs");
    assert_eq!(first_esc, Some(PaletteEvent::Terminal(esc.clone())));
    let mut second_polls = Vec::new();
    let second_paired = driver
        .next_palette_event(
            main_timeout,
            false,
            || None,
            |wait| -> std::io::Result<bool> {
                second_polls.push(wait);
                Ok(!double_esc_queue.borrow().is_empty())
            },
            || Ok(double_esc_queue.borrow_mut().pop_front().expect("queued j")),
        )
        .expect("second Esc parked then held");
    assert_eq!(second_polls, vec![hold_window]);
    assert_eq!(
        second_paired,
        Some(PaletteEvent::Terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::ALT,
        ))))
    );

    let mouse = mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        4,
        2,
        KeyModifiers::NONE,
    );
    let paste = Event::Paste("hello".to_owned());
    let resize = Event::Resize(80, 24);
    let whole_alt_chord = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
    for trailing in [mouse, paste, resize, whole_alt_chord] {
        let q = RefCell::new(VecDeque::from([esc.clone(), trailing.clone()]));
        let first = driver
            .next_palette_event(
                main_timeout,
                false,
                || None,
                |_| -> std::io::Result<bool> { Ok(!q.borrow().is_empty()) },
                || Ok(q.borrow_mut().pop_front().expect("queued event")),
            )
            .expect("esc before an event it cannot pair with");
        assert_eq!(first, Some(PaletteEvent::Terminal(esc.clone())));
        let next = driver
            .next_palette_event(
                main_timeout,
                false,
                || None,
                |_| -> std::io::Result<bool> { Ok(false) },
                || unreachable!("parked event must be returned without polling"),
            )
            .expect("parked event");
        assert_eq!(next, Some(PaletteEvent::Terminal(trailing)));
    }
}

#[test]
fn esc_hold_covers_wheel_coalesced_esc_and_ends_paste_burst() {
    use ratatui::crossterm::event::KeyEvent;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    let t0 = Instant::now();
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, false);
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let hold_window = Duration::from_millis(30);
    let main_timeout = Duration::from_millis(50);

    let mut idle = fixture_state("agents.populated");
    let mut idle_driver = LoopDriver::new(false, t0);
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("term");
    let _ = idle_driver
        .draw_if_dirty_at(&mut term, &mut idle, &theme, Some(t0))
        .expect("draw idle");
    let (lx, ly) = wheel_zone_center(&idle, WheelZoneKind::List);
    let wheel = mouse_event(MouseEventKind::ScrollDown, lx, ly, KeyModifiers::NONE);
    let mut wheel_queue = VecDeque::from([esc.clone()]);
    let _ = idle_driver
        .apply_event_with_coalescing(
            Some(wheel.clone()),
            &mut idle,
            || t0 + Duration::from_millis(5),
            || Ok::<Option<Event>, std::io::Error>(wheel_queue.pop_front()),
        )
        .expect("coalesce idle esc");
    let idle_after = RefCell::new(VecDeque::from([Event::Key(KeyEvent::new(
        KeyCode::Char('j'),
        KeyModifiers::NONE,
    ))]));
    let mut idle_polls = Vec::new();
    let idle_event = idle_driver
        .next_palette_event(
            main_timeout,
            idle.drops_tab_select(),
            || None,
            |wait| -> std::io::Result<bool> {
                idle_polls.push(wait);
                Ok(!idle_after.borrow().is_empty())
            },
            || Ok(idle_after.borrow_mut().pop_front().expect("j")),
        )
        .expect("hold wheel-parked esc");
    assert_eq!(idle_polls, vec![hold_window]);
    assert_eq!(
        idle_event,
        Some(PaletteEvent::Terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::ALT,
        ))))
    );
    assert_eq!(
        idle_driver.apply_palette_event_at(
            idle_event.expect("alt+j"),
            &mut idle,
            Some(t0 + Duration::from_millis(15)),
        ),
        Some(KeyOutcome::Continue)
    );

    let mut busy = fixture_state("commands.act-running");
    let mut busy_driver = LoopDriver::new(false, t0);
    let _ = busy_driver
        .draw_if_dirty_at(&mut term, &mut busy, &theme, Some(t0))
        .expect("draw busy");
    let mut busy_queue = VecDeque::from([esc.clone()]);
    let busy_wheel_outcome = busy_driver
        .apply_event_with_coalescing(
            Some(wheel),
            &mut busy,
            || t0 + Duration::from_millis(5),
            || Ok::<Option<Event>, std::io::Error>(busy_queue.pop_front()),
        )
        .expect("coalesce busy esc");
    assert_eq!(busy_wheel_outcome, None);
    let busy_after = RefCell::new(VecDeque::from([Event::Key(KeyEvent::new(
        KeyCode::Char('j'),
        KeyModifiers::NONE,
    ))]));
    let busy_event = busy_driver
        .next_palette_event(
            main_timeout,
            busy.drops_tab_select(),
            || None,
            |_| -> std::io::Result<bool> { Ok(!busy_after.borrow().is_empty()) },
            || Ok(busy_after.borrow_mut().pop_front().expect("j")),
        )
        .expect("hold busy wheel-parked esc");
    assert_eq!(
        busy_driver.apply_palette_event_at(
            busy_event.expect("alt+j"),
            &mut busy,
            Some(t0 + Duration::from_millis(15)),
        ),
        None,
        "split Alt+j after wheel while busy must not cancel the running action"
    );

    let mut picker_state = fixture_state("new.profiles");
    let mut picker_driver = LoopDriver::new(false, t0);
    let _ = picker_driver
        .draw_if_dirty_at(&mut term, &mut picker_state, &theme, Some(t0))
        .expect("draw new");
    for (idx, ch) in "brain".chars().enumerate() {
        let _ = picker_driver.apply_event_at(
            Some(Event::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            ))),
            &mut picker_state,
            Some(t0 + Duration::from_millis(idx as u64 * 20)),
        );
    }
    let _ = picker_driver.apply_event_at(
        Some(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))),
        &mut picker_state,
        Some(t0 + Duration::from_millis(120)),
    );
    assert!(picker_state.field.is_some());
    let _ = picker_driver.apply_event_at(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Char('n'),
            KeyModifiers::NONE,
        ))),
        &mut picker_state,
        Some(t0 + Duration::from_millis(140)),
    );
    let esc_only = RefCell::new(VecDeque::from([esc.clone()]));
    let held_esc = picker_driver
        .next_palette_event(
            main_timeout,
            picker_state.drops_tab_select(),
            || None,
            |_| -> std::io::Result<bool> { Ok(!esc_only.borrow().is_empty()) },
            || Ok(esc_only.borrow_mut().pop_front().expect("esc")),
        )
        .expect("held esc");
    let _ = picker_driver
        .apply_event_with_coalescing(
            match held_esc {
                Some(PaletteEvent::Terminal(event)) => Some(event),
                _ => None,
            },
            &mut picker_state,
            || t0 + Duration::from_millis(172),
            || Ok::<Option<Event>, std::io::Error>(None),
        )
        .expect("apply held esc");
    assert!(
        picker_state.field.is_none(),
        "held Esc must cancel the model picker"
    );
    let enter_outcome = picker_driver.apply_event_at(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ))),
        &mut picker_state,
        Some(t0 + Duration::from_millis(174)),
    );
    assert_eq!(
        enter_outcome,
        Some(KeyOutcome::Activate),
        "Enter 2 ms after a held Esc must activate, not trigger paste burst"
    );
    assert!(
        picker_state.prompt_editor().is_none(),
        "Enter after a held Esc must not open the prompt editor as a paste burst"
    );

    let mut prefix_state = with_room_keys(fixture_state("new.profiles"), RIMZ_KEYMAP);
    let mut prefix_driver = LoopDriver::new(false, t0);
    let _ = prefix_driver.apply_event_at(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
        ))),
        &mut prefix_state,
        Some(t0),
    );
    let _ = prefix_driver.apply_event_at(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::ALT,
        ))),
        &mut prefix_state,
        Some(t0 + Duration::from_millis(2)),
    );
    assert!(prefix_state.room_prefix_hint().is_some());
    let prefix_esc_queue = RefCell::new(VecDeque::from([esc]));
    let prefix_held = prefix_driver
        .next_palette_event(
            main_timeout,
            prefix_state.drops_tab_select(),
            || None,
            |_| -> std::io::Result<bool> { Ok(!prefix_esc_queue.borrow().is_empty()) },
            || Ok(prefix_esc_queue.borrow_mut().pop_front().expect("esc")),
        )
        .expect("held esc after prefix");
    let _ = prefix_driver.apply_palette_event_at(
        prefix_held.expect("esc"),
        &mut prefix_state,
        Some(t0 + Duration::from_millis(34)),
    );
    assert!(prefix_state.room_prefix_hint().is_none());
    let after_prefix_enter = prefix_driver.apply_event_at(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ))),
        &mut prefix_state,
        Some(t0 + Duration::from_millis(36)),
    );
    assert_eq!(
        after_prefix_enter,
        Some(KeyOutcome::Activate),
        "Enter right after a held Esc cancels a visible room prefix must not count as a paste burst"
    );
}
