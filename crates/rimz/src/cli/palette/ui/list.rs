use std::collections::HashMap;

use jiff::Timestamp;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use rimz::agents::ModelCatalog;
use rimz::config::GlyphRole;
use rimz::config::keys::KeyMode;
use rimz::store::snapshot::{InboxTier, SidebarWorktreeKind, WorktreeMarker};
use unicode_width::UnicodeWidthStr;

use super::{
    FrameView, PaletteTheme, StyledSeg, put_char, put_highlighted, put_str, put_styled_segments,
    put_truncated, wrap_backtick_lines, wrap_lines,
};
use crate::cli::palette::Mode;
use crate::cli::palette::actions::{ActionTarget, CardActionsState};
use crate::cli::palette::command_form::{CommandPickerOption, CommandPickerView, HeadingNote};
use crate::cli::palette::commands::{CommandRowData, CommandRowKind};
use crate::cli::palette::keys::{KeyGroup, KeyRowData, KeyRowKind, native_style_note_lines};
use crate::cli::palette::launch::{
    ContinueHeadingTone, Profile, RecentDisplay, RecentRow, SeatOutcomeKind, Team, split_new_query,
};
use crate::cli::palette::model::{
    AgentQualifier, AskChoice, Candidate, ClosedRow, ClosedState, CommandGroup,
    ContinueOutcomeState, Entry, LaunchAskState, LaunchRefusedState, ListMessageTone, MatchField,
    MatchHighlight, NewRowRef, NewSection, PaletteState, RoomGroup, closed_search_address,
    format_closed_age, format_row_age,
};
use crate::cli::palette::mouse::{FrameHits, ListRowHit, RowHitId};
use crate::cli::palette::picker::{ModelTag, PickerDisplayRow, PickerView};
use crate::cli::palette::score::{
    CardField, ClosedField, ProfileField, RecentField, TeamField, description_excerpt,
};
use crate::cli::palette::settings::{SettingPickerRow, SettingPickerView, scheme_swatch};

enum ListRow<'a> {
    Header {
        label: String,
        right: Option<String>,
    },
    CommandTargetHeader(ActionTarget),
    WorktreeHeader {
        group: &'a RoomGroup,
        above_count: usize,
    },
    Agent {
        entry_idx: usize,
        card: &'a Candidate,
        highlight: Option<&'a MatchHighlight>,
        qualifier: AgentQualifier,
    },
    Closed {
        entry_idx: usize,
        row: &'a ClosedRow,
        highlight: Option<&'a MatchHighlight>,
        qualifier: AgentQualifier,
    },
    ClosedNote {
        text: String,
        alarm: bool,
    },
    Blank,
    RowlessGroup {
        entry_idx: usize,
    },
    Command {
        entry_idx: usize,
        entry: &'a Entry,
    },
    Recent {
        entry_idx: usize,
        row: &'a RecentRow,
        profile: &'a Profile,
        display: &'a RecentDisplay,
        now: Timestamp,
        has_any_stats: bool,
        highlight: Option<&'a MatchHighlight>,
    },
    Profile {
        entry_idx: usize,
        profile: &'a Profile,
        catalog: &'a ModelCatalog,
        highlight: Option<&'a MatchHighlight>,
    },
    Team {
        entry_idx: usize,
        team: &'a Team,
        live_count: usize,
        highlight: Option<&'a MatchHighlight>,
    },
    KeyHeader {
        label: String,
        right: Option<String>,
    },
    KeyNote {
        text: String,
    },
    Key {
        entry_idx: usize,
        entry: &'a Entry,
    },
}

impl ListRow<'_> {
    fn is_non_selectable(&self) -> bool {
        matches!(
            self,
            Self::Header { .. }
                | Self::CommandTargetHeader(_)
                | Self::WorktreeHeader { .. }
                | Self::ClosedNote { .. }
                | Self::Blank
                | Self::KeyHeader { .. }
                | Self::KeyNote { .. }
        )
    }

    fn entry_idx(&self) -> Option<usize> {
        match self {
            Self::Agent { entry_idx, .. }
            | Self::Closed { entry_idx, .. }
            | Self::RowlessGroup { entry_idx }
            | Self::Command { entry_idx, .. }
            | Self::Recent { entry_idx, .. }
            | Self::Profile { entry_idx, .. }
            | Self::Team { entry_idx, .. }
            | Self::Key { entry_idx, .. } => Some(*entry_idx),
            Self::Header { .. }
            | Self::CommandTargetHeader(_)
            | Self::WorktreeHeader { .. }
            | Self::ClosedNote { .. }
            | Self::Blank
            | Self::KeyHeader { .. }
            | Self::KeyNote { .. } => None,
        }
    }

    fn is_selected(&self, selected: usize) -> bool {
        self.entry_idx() == Some(selected)
    }
}

pub(super) fn render_list(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PaletteState,
    view: &FrameView<'_>,
    compact_headers: bool,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }

    if let Some(setting_picker) = view.setting_picker {
        render_setting_picker_list(buf, area, state, setting_picker, theme, hits);
        return;
    }

    if let Some(message) = view.list_message {
        let style = match message.tone {
            ListMessageTone::Muted => theme.muted(),
            ListMessageTone::Warn => theme.warn(),
            ListMessageTone::Alarm => theme.alarm(),
        };
        let content_w = usize::from(area.width).saturating_sub(3);
        for (idx, line) in wrap_lines(&message.text, content_w)
            .into_iter()
            .take(viewport_h)
            .enumerate()
        {
            put_str(
                buf,
                area.x + 2,
                area.y + idx as u16,
                area.right() - 1,
                &line,
                style,
            );
        }
        return;
    }

    if let Some(cmd_picker) = view.command_picker {
        render_command_picker_list(buf, area, state, cmd_picker, theme, hits);
        return;
    }

    if let Some(picker) = view.picker_view {
        render_picker_list(buf, area, state, picker, theme, hits);
        return;
    }

    if state.mode() == Mode::New && state.launch_state().is_loading() {
        return;
    }

    let mut rows = build_rows(state, view.entries, viewport_h);
    if state.mode() == Mode::New {
        let header_count = rows
            .iter()
            .filter(|row| matches!(row, ListRow::Header { .. }))
            .count();
        if header_count < 2 {
            for row in &mut rows {
                if let ListRow::Header { right, .. } = row {
                    *right = None;
                }
            }
        }
    }
    let total_rows = rows.len();
    let selected_row = rows.iter().position(|row| row.is_selected(state.selected));
    let mut scroll =
        PaletteState::clamped_scroll(state.scroll, total_rows, selected_row, viewport_h);
    if !state.suppress_leading_header_snap()
        && state.selected == 0
        && let Some(sel_row) = selected_row
        && sel_row > 0
        && sel_row < viewport_h
        && rows[..sel_row].iter().all(ListRow::is_non_selectable)
        && scroll <= sel_row
    {
        scroll = 0;
    }

    let selected = state.selected;
    let now = state.now();
    let pending_reload = state.is_pending_reload();
    render_viewport_rows(
        buf,
        area,
        &rows,
        scroll,
        theme,
        |row| row.is_selected(selected),
        |buf, area, y, row, is_selected| {
            render_row(
                buf,
                area,
                y,
                row,
                is_selected,
                now,
                compact_headers,
                pending_reload,
                theme,
            );
            if let Some(entry_idx) = row.entry_idx()
                && let Some(entry) = view.entries.get(entry_idx)
            {
                hits.list_rows.push(ListRowHit {
                    y,
                    columns: area.x..area.right(),
                    id: RowHitId::Entry(entry.id.clone()),
                });
            }
        },
    );
    drop(rows);
    state.scroll = scroll;
}

fn paint_selection_band(buf: &mut Buffer, area: Rect, y: u16, theme: &PaletteTheme) {
    buf.set_style(Rect::new(area.x, y, area.width, 1), theme.selection_bg());
    put_char(buf, area.x, y, '▶', theme.selection_primary());
}

fn paint_header_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    label: &str,
    right: Option<(&str, Style)>,
    theme: &PaletteTheme,
) {
    let right_w = right.map_or(0, |(text, _)| UnicodeWidthStr::width(text));
    let label_max =
        usize::from(area.width).saturating_sub(2 + usize::from(right.is_some()) + right_w);
    put_truncated(buf, area.x + 1, y, label_max, label, theme.header());
    if let Some((text, style)) = right {
        let rx = area.right().saturating_sub(2 + right_w as u16);
        put_str(buf, rx, y, area.right() - 1, text, style);
    }
}

fn render_viewport_rows<T>(
    buf: &mut Buffer,
    area: Rect,
    rows: &[T],
    scroll: usize,
    theme: &PaletteTheme,
    is_selected: impl Fn(&T) -> bool,
    mut paint: impl FnMut(&mut Buffer, Rect, u16, &T, bool),
) {
    let viewport_h = usize::from(area.height);
    let has_above = scroll > 0;
    let has_below = scroll + viewport_h < rows.len();
    let gutter_x = area.right() - 1;
    for (vis_idx, row) in rows.iter().skip(scroll).take(viewport_h).enumerate() {
        let y = area.y + vis_idx as u16;
        let selected = is_selected(row);
        paint(buf, area, y, row, selected);
        let gutter_char = if vis_idx == 0 && has_above {
            Some('↑')
        } else if vis_idx + 1 == viewport_h && has_below {
            Some('↓')
        } else {
            None
        };
        if let Some(ch) = gutter_char {
            let style = if selected {
                theme.on_selection(theme.faint())
            } else {
                theme.faint()
            };
            put_char(buf, gutter_x, y, ch, style);
        }
    }
}

fn build_rows<'a>(
    state: &'a PaletteState,
    entries: &'a [Entry],
    viewport_h: usize,
) -> Vec<ListRow<'a>> {
    match state.mode() {
        Mode::Cards => build_cards_rows(state, entries, viewport_h),
        Mode::Commands => {
            if state.is_commands_typed_query() {
                let mut rows: Vec<ListRow<'a>> = entries
                    .iter()
                    .enumerate()
                    .map(|(entry_idx, entry)| ListRow::Command { entry_idx, entry })
                    .collect();
                if state.show_catalog_loading_row() {
                    rows.push(ListRow::ClosedNote {
                        text: "reading commands…".to_owned(),
                        alarm: false,
                    });
                }
                return rows;
            }
            let target = state.command_target();
            let mut rows = Vec::new();
            let mut current_group: Option<CommandGroup> = None;
            for (entry_idx, entry) in entries.iter().enumerate() {
                if entry.group != current_group {
                    current_group = entry.group;
                    if let Some(group) = current_group {
                        match group {
                            CommandGroup::Target => {
                                if let Some(target) = target.clone() {
                                    rows.push(ListRow::CommandTargetHeader(target));
                                } else {
                                    rows.push(ListRow::Header {
                                        label: "FOR TARGET".to_owned(),
                                        right: None,
                                    });
                                }
                            }
                            other => {
                                rows.push(ListRow::Header {
                                    label: command_group_header(other),
                                    right: None,
                                });
                            }
                        }
                    }
                }
                rows.push(ListRow::Command { entry_idx, entry });
            }
            if state.show_catalog_loading_row() {
                rows.push(ListRow::ClosedNote {
                    text: "reading commands…".to_owned(),
                    alarm: false,
                });
            }
            rows
        }
        Mode::New => build_new_rows(state, entries),
        Mode::Keys => build_keys_rows(state, entries),
    }
}

fn build_keys_rows<'a>(state: &'a PaletteState, entries: &'a [Entry]) -> Vec<ListRow<'a>> {
    let filtered = !state
        .query
        .strip_prefix('?')
        .unwrap_or("")
        .trim()
        .is_empty();
    let show_native_note = state.keys_data().is_native() && !filtered;
    let mut rows = Vec::with_capacity(entries.len() + 10);
    let mut current_group: Option<KeyGroup> = None;
    let mut native_note_emitted = false;
    for (entry_idx, entry) in entries.iter().enumerate() {
        let Some(row) = entry.key_row.as_deref() else {
            continue;
        };
        if current_group.as_ref() != Some(&row.group) {
            if show_native_note
                && !native_note_emitted
                && matches!(
                    current_group,
                    Some(KeyGroup::Mode {
                        mode: KeyMode::Normal,
                        ..
                    })
                )
            {
                for line in native_style_note_lines(state.mux()) {
                    rows.push(ListRow::KeyNote {
                        text: line.to_owned(),
                    });
                }
                native_note_emitted = true;
            }
            current_group = Some(row.group.clone());
            if let Some(label) = row.group.header_label() {
                rows.push(ListRow::KeyHeader {
                    label: label.to_owned(),
                    right: row.group.header_right().map(str::to_owned),
                });
            }
        }
        rows.push(ListRow::Key { entry_idx, entry });
    }
    if show_native_note
        && !native_note_emitted
        && matches!(
            current_group,
            Some(KeyGroup::Mode {
                mode: KeyMode::Normal,
                ..
            })
        )
    {
        for line in native_style_note_lines(state.mux()) {
            rows.push(ListRow::KeyNote {
                text: line.to_owned(),
            });
        }
    }
    rows
}

fn closed_by_session<'a>(visible: &[&'a ClosedRow]) -> HashMap<&'a str, &'a ClosedRow> {
    let mut by_session = HashMap::with_capacity(visible.len());
    for &row in visible {
        by_session.entry(row.agent.session.as_str()).or_insert(row);
    }
    by_session
}

fn build_cards_rows<'a>(
    state: &'a PaletteState,
    entries: &'a [Entry],
    viewport_h: usize,
) -> Vec<ListRow<'a>> {
    let show_headers = viewport_h >= 6;
    if !show_headers {
        let visible = state.visible_closed_rows();
        let closed_map = closed_by_session(&visible);
        let qualifiers = state.qualifier_index_with_closed(&visible);
        return entries
            .iter()
            .enumerate()
            .filter_map(|(entry_idx, entry)| {
                if entry.rowless_group.is_some() {
                    Some(ListRow::RowlessGroup { entry_idx })
                } else if let Some(row) = entry
                    .closed_session
                    .as_deref()
                    .and_then(|session| closed_map.get(session).copied())
                {
                    Some(ListRow::Closed {
                        entry_idx,
                        row,
                        highlight: entry.highlight.as_ref(),
                        qualifier: qualifiers.closed_qualifier(row),
                    })
                } else {
                    state.card_by_id(&entry.id).map(|card| ListRow::Agent {
                        entry_idx,
                        card,
                        highlight: entry.highlight.as_ref(),
                        qualifier: qualifiers.card_qualifier(card),
                    })
                }
            })
            .collect();
    }

    if state.worktree_scope_query().is_some() {
        let mut rows = Vec::with_capacity(entries.len() + 4);
        let mut current_group: Option<&str> = None;
        let mut in_inactive = false;
        for (entry_idx, entry) in entries.iter().enumerate() {
            let group_key = entry.rowless_group.as_deref().or_else(|| {
                state
                    .card_by_id(&entry.id)
                    .map(|card| card.group_key.as_str())
            });
            if let Some(key) = group_key
                && current_group != Some(key)
            {
                current_group = Some(key);
                if let Some(group) = state.group_by_key(key) {
                    if group.inactive && !in_inactive {
                        in_inactive = true;
                        rows.push(ListRow::Header {
                            label: "INACTIVE".to_owned(),
                            right: None,
                        });
                    }
                    rows.push(ListRow::WorktreeHeader {
                        group,
                        above_count: 0,
                    });
                }
            }
            if entry.rowless_group.is_some() {
                rows.push(ListRow::RowlessGroup { entry_idx });
            } else if let Some(card) = state.card_by_id(&entry.id) {
                rows.push(ListRow::Agent {
                    entry_idx,
                    card,
                    highlight: entry.highlight.as_ref(),
                    qualifier: AgentQualifier::None,
                });
            }
        }
        return rows;
    }

    if !state.query.trim().is_empty() {
        let visible = state.visible_closed_rows();
        let closed_map = closed_by_session(&visible);
        let qualifiers = state.qualifier_index_with_closed(&visible);
        let mut rows = Vec::with_capacity(entries.len() + 1);
        let mut closed_rows = Vec::new();
        for (entry_idx, entry) in entries.iter().enumerate() {
            if let Some(row) = entry
                .closed_session
                .as_deref()
                .and_then(|session| closed_map.get(session).copied())
            {
                closed_rows.push(ListRow::Closed {
                    entry_idx,
                    row,
                    highlight: entry.highlight.as_ref(),
                    qualifier: qualifiers.closed_qualifier(row),
                });
            } else if let Some(card) = state.card_by_id(&entry.id) {
                rows.push(ListRow::Agent {
                    entry_idx,
                    card,
                    highlight: entry.highlight.as_ref(),
                    qualifier: qualifiers.card_qualifier(card),
                });
            }
        }
        if !closed_rows.is_empty() {
            rows.push(ListRow::Header {
                label: "CLOSED".to_owned(),
                right: Some(closed_rows.len().to_string()),
            });
            rows.extend(closed_rows);
        }
        return rows;
    }

    let visible = state.visible_closed_rows();
    let qualifiers = state.qualifier_index_with_closed(&visible);
    let mut rows = Vec::with_capacity(entries.len() + state.groups().len() + 5);
    if state.has_live_agents_rows() {
        let mut idx = 0usize;
        let mut needs_rows = Vec::new();
        while idx < entries.len() {
            let Some(card) = state.card_by_id(&entries[idx].id) else {
                break;
            };
            if card.inbox_key.tier() != InboxTier::NeedsYou {
                break;
            }
            needs_rows.push(ListRow::Agent {
                entry_idx: idx,
                card,
                highlight: entries[idx].highlight.as_ref(),
                qualifier: qualifiers.card_qualifier(card),
            });
            idx += 1;
        }
        rows.push(ListRow::Header {
            label: "NEEDS YOU".to_owned(),
            right: Some(needs_rows.len().to_string()),
        });
        rows.extend(needs_rows);

        let mut unread_rows = Vec::new();
        while idx < entries.len() {
            let Some(card) = state.card_by_id(&entries[idx].id) else {
                break;
            };
            if card.inbox_key.tier() != InboxTier::Unread {
                break;
            }
            unread_rows.push(ListRow::Agent {
                entry_idx: idx,
                card,
                highlight: entries[idx].highlight.as_ref(),
                qualifier: qualifiers.card_qualifier(card),
            });
            idx += 1;
        }
        if !unread_rows.is_empty() {
            rows.push(ListRow::Header {
                label: "UNREAD".to_owned(),
                right: Some(unread_rows.len().to_string()),
            });
            rows.extend(unread_rows);
        }

        let tail_start = idx;
        let mut emitted_inactive = false;
        for target_inactive in [false, true] {
            for group in state
                .groups()
                .iter()
                .filter(|group| group.inactive == target_inactive)
            {
                let mut group_rows = Vec::new();
                for (offset, entry) in entries[tail_start..].iter().enumerate() {
                    let entry_idx = tail_start + offset;
                    if entry.rowless_group.as_deref() == Some(group.key.as_str()) {
                        group_rows.push(ListRow::RowlessGroup { entry_idx });
                    } else if let Some(card) = state.card_by_id(&entry.id)
                        && card.group_key == group.key
                    {
                        group_rows.push(ListRow::Agent {
                            entry_idx,
                            card,
                            highlight: entry.highlight.as_ref(),
                            qualifier: AgentQualifier::None,
                        });
                    }
                }
                let lifted = state.lifted_count_for_group(&group.key);
                if group_rows.is_empty() && lifted == 0 {
                    continue;
                }
                if target_inactive && !emitted_inactive {
                    emitted_inactive = true;
                    rows.push(ListRow::Header {
                        label: "INACTIVE".to_owned(),
                        right: None,
                    });
                }
                let above_count = if group_rows.is_empty() { lifted } else { 0 };
                rows.push(ListRow::WorktreeHeader { group, above_count });
                rows.extend(group_rows);
            }
        }
    } else if state.has_closed_section_visible() {
        rows.push(ListRow::ClosedNote {
            text: "no cards yet".to_owned(),
            alarm: false,
        });
        rows.push(ListRow::Blank);
    }

    match state.closed_state() {
        ClosedState::NotLoaded => {}
        ClosedState::Loading => {
            rows.push(ListRow::Header {
                label: "CLOSED".to_owned(),
                right: None,
            });
            rows.push(ListRow::ClosedNote {
                text: "reading closed agents…".to_owned(),
                alarm: false,
            });
        }
        ClosedState::Failed(error) => {
            rows.push(ListRow::Header {
                label: "CLOSED".to_owned(),
                right: None,
            });
            rows.push(ListRow::ClosedNote {
                text: format!("✗ closed agents unavailable: {error}"),
                alarm: true,
            });
        }
        ClosedState::Ready(_) => {
            let total = visible.len();
            let closed_map = closed_by_session(&visible);
            let closed_rows: Vec<ListRow<'a>> = entries
                .iter()
                .enumerate()
                .filter_map(|(entry_idx, entry)| {
                    entry
                        .closed_session
                        .as_deref()
                        .and_then(|session| closed_map.get(session).copied())
                        .map(|row| ListRow::Closed {
                            entry_idx,
                            row,
                            highlight: entry.highlight.as_ref(),
                            qualifier: qualifiers.closed_qualifier(row),
                        })
                })
                .collect();
            if total > 0 && !closed_rows.is_empty() {
                let right = if total > closed_rows.len() {
                    format!("{} of {total}", closed_rows.len())
                } else {
                    total.to_string()
                };
                rows.push(ListRow::Header {
                    label: "CLOSED".to_owned(),
                    right: Some(right),
                });
                rows.extend(closed_rows);
            }
        }
    }
    rows
}

fn build_new_rows<'a>(state: &'a PaletteState, entries: &'a [Entry]) -> Vec<ListRow<'a>> {
    let Some(setup) = state.launch_setup() else {
        return Vec::new();
    };
    let history_row = |row_ref: NewRowRef| match row_ref {
        NewRowRef::Pin(idx) => setup.history.pins.get(idx),
        NewRowRef::Recent(idx) => setup.history.recents.get(idx),
        NewRowRef::Profile(_) | NewRowRef::Team(_) => None,
    };
    let has_any_stats = entries
        .iter()
        .filter_map(|entry| history_row(entry.new_row?))
        .any(|row| row.stats.is_some());

    let mut rows = Vec::with_capacity(entries.len() + 3);
    let mut active_section: Option<(NewSection, usize, Option<usize>)> = None;
    for (entry_idx, entry) in entries.iter().enumerate() {
        let (fallback_section, row) = match entry.new_row {
            Some(row_ref @ (NewRowRef::Pin(_) | NewRowRef::Recent(_))) => {
                let Some(row) = history_row(row_ref) else {
                    continue;
                };
                let Some(profile) = setup.profile(row.key.profile()) else {
                    continue;
                };
                let Some(display) = entry.recent_display.as_ref() else {
                    continue;
                };
                (
                    NewSection::Recent,
                    ListRow::Recent {
                        entry_idx,
                        row,
                        profile,
                        display,
                        now: setup.now(),
                        has_any_stats,
                        highlight: entry.highlight.as_ref(),
                    },
                )
            }
            Some(NewRowRef::Profile(idx)) => {
                let Some(profile) = setup.profiles.get(idx) else {
                    continue;
                };
                (
                    NewSection::Profiles,
                    ListRow::Profile {
                        entry_idx,
                        profile,
                        catalog: &setup.catalog,
                        highlight: entry.highlight.as_ref(),
                    },
                )
            }
            Some(NewRowRef::Team(idx)) => {
                let Some(team) = setup.teams.get(idx) else {
                    continue;
                };
                (
                    NewSection::Teams,
                    ListRow::Team {
                        entry_idx,
                        team,
                        live_count: state.live_team_count(&team.name),
                        highlight: entry.highlight.as_ref(),
                    },
                )
            }
            None => continue,
        };
        let section = entry.new_section.unwrap_or(fallback_section);
        let same_section = active_section.is_some_and(|(active, _, _)| active == section);
        if !same_section {
            let header_idx = rows.len();
            let (label, count) = match section {
                NewSection::BestMatch => ("BEST MATCH", None),
                NewSection::Recent => ("RECENT", Some(0)),
                NewSection::Profiles => ("PROFILES", Some(0)),
                NewSection::Teams => ("TEAMS", Some(0)),
            };
            rows.push(ListRow::Header {
                label: label.to_owned(),
                right: count.map(|n| n.to_string()),
            });
            active_section = Some((section, header_idx, count));
        }
        if let Some((_, header_idx, Some(count))) = active_section.as_mut() {
            *count += 1;
            if let Some(ListRow::Header { right, .. }) = rows.get_mut(*header_idx) {
                *right = Some(count.to_string());
            }
        }
        rows.push(row);
    }
    if setup.teams.is_empty()
        && let Some(error) = setup.teams_load_notice.as_deref()
        && split_new_query(state.query.strip_prefix('+').unwrap_or(""))
            .0
            .is_empty()
    {
        if rows.is_empty() {
            rows.push(ListRow::ClosedNote {
                text: "no profiles yet".to_owned(),
                alarm: false,
            });
            rows.push(ListRow::Blank);
        }
        rows.push(ListRow::Header {
            label: "TEAMS".to_owned(),
            right: None,
        });
        rows.push(ListRow::ClosedNote {
            text: format!("✗ teams unavailable: {error}"),
            alarm: true,
        });
    }
    rows
}

fn command_group_header(group: CommandGroup) -> String {
    match group {
        CommandGroup::Target => "FOR TARGET".to_owned(),
        CommandGroup::Recent => "RECENT".to_owned(),
        CommandGroup::Settings => "SETTINGS".to_owned(),
        CommandGroup::Catalog(heading) => heading.title().to_uppercase(),
    }
}

fn render_command_target_header(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    target: &ActionTarget,
    now: Timestamp,
    theme: &PaletteTheme,
) {
    let max_w = usize::from(area.width).saturating_sub(2);
    match target {
        ActionTarget::LiveCard { card, label } => {
            let head = format!("FOR {label}");
            let (glyph, glyph_style) = theme.row_status_glyph_and_style(card.status_head, false);
            let word = super::details::status_word(card.status_head);
            let age_suffix = matches!(
                card.status_head,
                crate::cli::palette::model::RowStatusHead::Agent(
                    rimz::config::AnimationRole::Failed
                        | rimz::config::AnimationRole::Waiting
                        | rimz::config::AnimationRole::Paused
                )
            )
            .then(|| format_row_age(card.age_clock, now).map(|(age, _)| format!(" {age}")))
            .flatten()
            .unwrap_or_default();
            let status_text = format!(" {word}{age_suffix}");
            let mut segs = vec![StyledSeg::plain(&head, theme.header())];
            if !card.kind.is_empty() {
                segs.push(StyledSeg::plain(" · ", theme.header()));
                segs.push(StyledSeg::plain(&card.kind, theme.brand(&card.kind, false)));
            }
            segs.push(StyledSeg::plain("  ", theme.header()));
            segs.push(StyledSeg::plain(glyph, glyph_style));
            segs.push(StyledSeg::plain(&status_text, theme.muted()));
            put_styled_segments(buf, area.x + 1, y, max_w, &segs, theme.muted());
        }
        ActionTarget::Closed { row, label, .. } => {
            let head = format!("FOR {}", row.display_with_label(label));
            let kind = row.agent.kind.as_str();
            let mut segs = vec![StyledSeg::plain(&head, theme.header())];
            if !kind.is_empty() {
                segs.push(StyledSeg::plain(" · ", theme.header()));
                segs.push(StyledSeg::plain(kind, theme.brand(kind, false)));
            }
            let closed = format!(" – closed {}", format_closed_age(row.agent.closed, now));
            segs.push(StyledSeg::plain(&closed, theme.header()));
            put_styled_segments(buf, area.x + 1, y, max_w, &segs, theme.header());
        }
        ActionTarget::RowlessGroup(group) => {
            let label = format!("FOR #{}", group.label);
            put_truncated(buf, area.x + 1, y, max_w, &label, theme.header());
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one command row with pre-resolved styles and highlight indices"
)]
fn render_command_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    entry: &Entry,
    row: &CommandRowData,
    selected: bool,
    pending_reload: bool,
    primary_style: Style,
    muted_style: Style,
    match_style: Style,
    theme: &PaletteTheme,
) {
    let is_reload = matches!(row.kind, CommandRowKind::Reload);
    if is_reload {
        let icon_style = if selected {
            theme.on_selection(theme.accent())
        } else {
            theme.accent()
        };
        put_char(buf, area.x + 1, y, '↻', icon_style);
    }
    let content_x = area.x + 2;
    let right_x = area.right().saturating_sub(2);
    let total_w = usize::from(right_x.saturating_sub(content_x));
    if total_w == 0 {
        return;
    }

    let key = row.chord.primary.as_deref();
    let key_w = key.map_or(0, UnicodeWidthStr::width);
    let key_style = if pending_reload {
        if selected {
            theme.on_selection(theme.faint())
        } else {
            theme.faint()
        }
    } else {
        primary_style
    };
    let (avail_before_key, key_x) = if let Some(key_text) = key
        && key_w > 0
        && key_w + 4 <= total_w
    {
        let kx = right_x.saturating_sub(key_w as u16);
        put_str(buf, kx, y, area.right() - 1, key_text, key_style);
        (
            usize::from(kx.saturating_sub(content_x)).saturating_sub(1),
            Some(kx),
        )
    } else {
        (total_w, None)
    };
    let _ = key_x;

    let path_indices = indices_for(entry.highlight.as_ref(), MatchField::Command);
    let full_width_path = entry.continue_launch.is_some() || entry.command_muted_suffix.is_some();
    let (path_w, help_x, help_w) = if !full_width_path && avail_before_key > 24 {
        (20usize, content_x + 21, avail_before_key.saturating_sub(21))
    } else {
        (avail_before_key, content_x, 0usize)
    };
    let (path_x, path_draw_w) = if is_reload {
        (content_x + 1, path_w.saturating_sub(1))
    } else {
        (content_x, path_w)
    };

    if let Some(suffix) = entry.command_muted_suffix.as_deref() {
        let suffix_text = format!(" {suffix}");
        let segs = [
            StyledSeg::highlighted(&row.path_display, primary_style, match_style, path_indices),
            StyledSeg::plain(&suffix_text, muted_style),
        ];
        put_styled_segments(buf, path_x, y, path_draw_w, &segs, muted_style);
    } else if row.shows_ellipsis() {
        let segs = [
            StyledSeg::highlighted(&row.path_display, primary_style, match_style, path_indices),
            StyledSeg::plain(" …", muted_style),
        ];
        put_styled_segments(buf, path_x, y, path_draw_w, &segs, muted_style);
    } else {
        put_highlighted(
            buf,
            path_x,
            y,
            path_draw_w,
            &row.path_display,
            primary_style,
            match_style,
            path_indices,
        );
    }

    if help_w > 0 && !row.about.is_empty() {
        if let Some(prefix) = row.about_prefix.as_deref() {
            let prefix_w = UnicodeWidthStr::width(prefix);
            let excerpt_w = help_w.saturating_sub(prefix_w);
            let (excerpt, hl_indices) = row.framed_help(excerpt_w);
            let segs = [
                StyledSeg::plain(prefix, muted_style),
                StyledSeg::highlighted(&excerpt, muted_style, match_style, &hl_indices),
            ];
            put_styled_segments(buf, help_x, y, help_w, &segs, muted_style);
        } else {
            let (excerpt, hl_indices) = row.framed_help(help_w);
            put_highlighted(
                buf,
                help_x,
                y,
                help_w,
                &excerpt,
                muted_style,
                match_style,
                &hl_indices,
            );
        }
    }
}

enum CmdPickerRow<'a> {
    Header,
    Option(usize, &'a CommandPickerOption),
}

const WORKTREE_STATE_SLOT_W: usize = 16;

fn render_command_picker_list(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PaletteState,
    picker: &CommandPickerView,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }
    let heading_right = picker.heading_right.as_ref().map(|note| match note {
        HeadingNote::Faint(text) => (text.as_str(), theme.faint()),
        HeadingNote::Muted(text) => (text.as_str(), theme.muted()),
    });

    if let Some((placeholder, help)) = &picker.text_prompt {
        paint_header_row(buf, area, area.y, &picker.heading, heading_right, theme);
        if viewport_h > 1 {
            let content_w = usize::from(area.width).saturating_sub(4);
            put_truncated(
                buf,
                area.x + 3,
                area.y + 1,
                content_w,
                placeholder,
                theme.muted(),
            );
            if viewport_h > 2 && !help.is_empty() {
                for (idx, line) in wrap_lines(help, content_w)
                    .into_iter()
                    .take(viewport_h - 2)
                    .enumerate()
                {
                    put_truncated(
                        buf,
                        area.x + 3,
                        area.y + 2 + idx as u16,
                        content_w,
                        &line,
                        theme.muted(),
                    );
                }
            }
        }
        return;
    }

    if let Some((msg, is_alarm)) = &picker.empty_message {
        paint_header_row(buf, area, area.y, &picker.heading, heading_right, theme);
        if viewport_h > 1 {
            let style = if *is_alarm {
                theme.alarm()
            } else {
                theme.muted()
            };
            let content_w = usize::from(area.width).saturating_sub(4);
            for (idx, line) in wrap_lines(msg, content_w)
                .into_iter()
                .take(viewport_h - 1)
                .enumerate()
            {
                put_truncated(
                    buf,
                    area.x + 3,
                    area.y + 1 + idx as u16,
                    content_w,
                    &line,
                    style,
                );
            }
        }
        return;
    }

    let mut rows = Vec::with_capacity(picker.rows.len() + 1);
    rows.push(CmdPickerRow::Header);
    for (idx, opt) in picker.rows.iter().enumerate() {
        rows.push(CmdPickerRow::Option(idx, opt));
    }

    let selected_idx = (!picker.rows.is_empty()).then_some(picker.selected);
    let selected_row = (!picker.rows.is_empty()).then(|| selected_idx.unwrap_or(0) + 1);
    let prev_scroll = state.command_field().map_or(0, |f| f.scroll);
    let mut scroll =
        PaletteState::clamped_scroll(prev_scroll, rows.len(), selected_row, viewport_h);
    if !state.suppress_leading_header_snap()
        && selected_idx == Some(0)
        && selected_row == Some(1)
        && viewport_h > 1
        && scroll == 1
    {
        scroll = 0;
    }

    let label_col_w = picker
        .rows
        .iter()
        .filter(|opt| !opt.right_faint && opt.agent_status.is_none())
        .map(|opt| UnicodeWidthStr::width(opt.label.as_str()))
        .max()
        .unwrap_or(0)
        .min(18);

    let field_id = state.command_field().map(|f| f.field_id.clone());
    render_viewport_rows(
        buf,
        area,
        &rows,
        scroll,
        theme,
        |row| matches!(row, CmdPickerRow::Option(idx, _) if selected_idx == Some(*idx)),
        |buf, area, y, row, is_selected| match row {
            CmdPickerRow::Header => {
                paint_header_row(buf, area, y, &picker.heading, heading_right, theme);
            }
            CmdPickerRow::Option(_, opt) => {
                if let Some(field_id) = field_id.as_ref() {
                    hits.list_rows.push(ListRowHit {
                        y,
                        columns: area.x..area.right(),
                        id: RowHitId::CommandPicker(field_id.clone(), opt.id()),
                    });
                }
                if is_selected {
                    paint_selection_band(buf, area, y, theme);
                }
                let primary_style = if is_selected {
                    theme.selection_primary()
                } else {
                    theme.body()
                };
                let muted_style = if is_selected {
                    theme.on_selection(theme.muted())
                } else {
                    theme.muted()
                };
                let faint_style = if is_selected {
                    theme.on_selection(theme.faint())
                } else {
                    theme.faint()
                };
                let check_style = if is_selected {
                    theme.on_selection(theme.accent())
                } else {
                    theme.accent()
                };

                if let Some((head, _)) = &opt.agent_status {
                    let (glyph, glyph_style) = theme.row_status_glyph_and_style(*head, is_selected);
                    put_str(buf, area.x + 1, y, area.x + 2, glyph, glyph_style);
                } else if opt.checked {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }

                let content_x = area.x + 3;
                let right_x = area.right().saturating_sub(2);
                let row_w = usize::from(right_x.saturating_sub(content_x));
                if row_w == 0 {
                    return;
                }

                if let Some((_, kind)) = &opt.agent_status {
                    let handle_w = 16.min(row_w);
                    put_truncated(buf, content_x, y, handle_w, &opt.label, primary_style);
                    let mut cur_x = content_x + handle_w as u16 + 1;
                    if !kind.is_empty() && cur_x < right_x {
                        let kind_w = 7.min(usize::from(right_x.saturating_sub(cur_x)));
                        put_truncated(buf, cur_x, y, kind_w, kind, theme.brand(kind, is_selected));
                        cur_x += kind_w as u16 + 1;
                    }
                    if !opt.right.is_empty() && cur_x < right_x {
                        let rem = usize::from(right_x.saturating_sub(cur_x));
                        put_truncated(buf, cur_x, y, rem, &opt.right, muted_style);
                    }
                } else if opt.right_faint {
                    let right_w = UnicodeWidthStr::width(opt.right.as_str());
                    let show_right = !opt.right.is_empty() && row_w >= right_w + 6;
                    let left_w = if show_right {
                        row_w.saturating_sub(right_w + 2)
                    } else {
                        row_w
                    };
                    put_truncated(buf, content_x, y, left_w, &opt.label, primary_style);
                    if show_right {
                        put_str(
                            buf,
                            right_x.saturating_sub(right_w as u16),
                            y,
                            area.right() - 1,
                            &opt.right,
                            faint_style,
                        );
                    }
                } else {
                    let col_w = label_col_w.max(UnicodeWidthStr::width(opt.label.as_str()).min(18));
                    let has_columns = col_w + 4 < row_w;
                    let left_w =
                        if has_columns && (opt.state_slot.is_some() || !opt.right.is_empty()) {
                            col_w
                        } else {
                            row_w
                        };
                    put_truncated(buf, content_x, y, left_w, &opt.label, primary_style);
                    if !has_columns {
                        return;
                    }
                    let mut hx = content_x + (col_w + 2) as u16;
                    if let Some(state) = &opt.state_slot {
                        let slot_w =
                            UnicodeWidthStr::width(state.as_str()).max(WORKTREE_STATE_SLOT_W);
                        let room = usize::from(right_x.saturating_sub(hx));
                        put_truncated(buf, hx, y, slot_w.min(room), state, muted_style);
                        hx = hx.saturating_add((slot_w + 2) as u16);
                    }
                    if !opt.right.is_empty() && hx < right_x {
                        let hw = usize::from(right_x - hx);
                        put_truncated(buf, hx, y, hw, &opt.right, muted_style);
                    }
                }
            }
        },
    );

    if let Some(active) = state.command_field_mut() {
        active.scroll = scroll;
    }
}

enum SettingPickerDisplayRow<'a> {
    Header,
    Option(usize, &'a SettingPickerRow),
}

fn render_setting_picker_list(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PaletteState,
    picker: &SettingPickerView,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }

    if picker.rows.is_empty() {
        paint_header_row(
            buf,
            area,
            area.y,
            &picker.header_label,
            picker.header_right.as_deref().map(|s| (s, theme.faint())),
            theme,
        );
        if viewport_h > 1 {
            let content_w = usize::from(area.width).saturating_sub(4);
            put_truncated(
                buf,
                area.x + 3,
                area.y + 1,
                content_w,
                "no matching value",
                theme.muted(),
            );
        }
        return;
    }

    let mut rows = Vec::with_capacity(picker.rows.len() + 1);
    rows.push(SettingPickerDisplayRow::Header);
    for (idx, opt) in picker.rows.iter().enumerate() {
        rows.push(SettingPickerDisplayRow::Option(idx, opt));
    }

    let selected_idx = picker.selected;
    let selected_row = Some(selected_idx + 1);
    let prev_scroll = state.setting_picker().map_or(0, |p| p.scroll);
    let mut scroll =
        PaletteState::clamped_scroll(prev_scroll, rows.len(), selected_row, viewport_h);
    if !state.suppress_leading_header_snap() && selected_idx == 0 && viewport_h > 1 && scroll == 1 {
        scroll = 0;
    }

    let is_scheme = picker.setting.key == "theme.scheme";
    render_viewport_rows(
        buf,
        area,
        &rows,
        scroll,
        theme,
        |row| matches!(row, SettingPickerDisplayRow::Option(idx, _) if *idx == selected_idx),
        |buf, area, y, row, is_selected| match row {
            SettingPickerDisplayRow::Header => {
                paint_header_row(
                    buf,
                    area,
                    y,
                    &picker.header_label,
                    picker.header_right.as_deref().map(|s| (s, theme.faint())),
                    theme,
                );
            }
            SettingPickerDisplayRow::Option(_, opt) => {
                hits.list_rows.push(ListRowHit {
                    y,
                    columns: area.x..area.right(),
                    id: RowHitId::SettingPicker(picker.setting.key, opt.value.clone()),
                });
                if is_selected {
                    paint_selection_band(buf, area, y, theme);
                }
                let primary_style = if is_selected {
                    theme.selection_primary()
                } else {
                    theme.body()
                };
                let faint_style = if is_selected {
                    theme.on_selection(theme.faint())
                } else {
                    theme.faint()
                };
                let check_style = if is_selected {
                    theme.on_selection(theme.accent())
                } else {
                    theme.accent()
                };
                let match_style = theme.match_style(is_selected);

                if opt.is_current {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }

                let content_x = area.x + 3;
                let right_x = area.right().saturating_sub(2);
                let row_w = usize::from(right_x.saturating_sub(content_x));
                if row_w == 0 {
                    return;
                }

                if is_scheme
                    && let Some(swatch) = scheme_swatch(&opt.value.display)
                    && row_w >= 10
                {
                    let label_w = row_w.saturating_sub(8);
                    put_highlighted(
                        buf,
                        content_x,
                        y,
                        label_w,
                        &opt.value.display,
                        primary_style,
                        match_style,
                        &opt.match_indices,
                    );
                    let sx = right_x.saturating_sub(6);
                    for (idx, style) in theme
                        .swatch_styles(swatch, is_selected)
                        .into_iter()
                        .enumerate()
                    {
                        put_char(buf, sx + idx as u16, y, '█', style);
                    }
                } else if !is_scheme
                    && opt.value.is_default
                    && opt.value.display != "default"
                    && row_w >= 13
                {
                    let tag = "default";
                    let tag_w = tag.len();
                    let label_w = row_w.saturating_sub(tag_w + 2);
                    put_highlighted(
                        buf,
                        content_x,
                        y,
                        label_w,
                        &opt.value.display,
                        primary_style,
                        match_style,
                        &opt.match_indices,
                    );
                    put_str(
                        buf,
                        right_x.saturating_sub(tag_w as u16),
                        y,
                        area.right() - 1,
                        tag,
                        faint_style,
                    );
                } else {
                    put_highlighted(
                        buf,
                        content_x,
                        y,
                        row_w,
                        &opt.value.display,
                        primary_style,
                        match_style,
                        &opt.match_indices,
                    );
                }
            }
        },
    );

    if let Some(active) = state.setting_picker_mut() {
        active.scroll = scroll;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one keymap row with pre-resolved styles and highlight indices"
)]
fn render_key_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &KeyRowData,
    selected: bool,
    primary_style: Style,
    muted_style: Style,
    match_style: Style,
    theme: &PaletteTheme,
) {
    let content_x = area.x + 2;
    let right_x = area.right().saturating_sub(2);
    let total_w = usize::from(right_x.saturating_sub(content_x));
    if total_w == 0 {
        return;
    }

    if matches!(row.kind, KeyRowKind::ReloadRow) {
        let icon_style = if selected {
            theme.on_selection(theme.accent())
        } else {
            theme.accent()
        };
        put_char(buf, area.x + 1, y, '↻', icon_style);
        let (label_w, desc_x, desc_w) = if total_w > 24 {
            (19usize, content_x + 21, total_w.saturating_sub(21))
        } else {
            (total_w.saturating_sub(1), content_x, 0usize)
        };
        put_truncated(buf, content_x + 1, y, label_w, &row.label, primary_style);
        if desc_w > 0 && !row.runs_col.is_empty() {
            put_truncated(buf, desc_x, y, desc_w, &row.runs_col, muted_style);
        }
        return;
    }

    if matches!(row.kind, KeyRowKind::NativeRoomStyle) {
        let (label_w, desc_x, desc_w) = if total_w > 24 {
            (20usize, content_x + 21, total_w.saturating_sub(21))
        } else {
            (total_w, content_x, 0usize)
        };
        put_highlighted(
            buf,
            content_x,
            y,
            label_w,
            &row.label,
            primary_style,
            match_style,
            &row.label_match_indices,
        );
        if desc_w > 0 && !row.runs_col.is_empty() {
            put_truncated(buf, desc_x, y, desc_w, &row.runs_col, muted_style);
        }
        return;
    }

    let chord_style = primary_style.add_modifier(Modifier::BOLD);
    let chord_w = UnicodeWidthStr::width(row.chord_display.as_str());
    let label_offset = 9usize.max(chord_w + 1);
    let chord_budget = label_offset.saturating_sub(1).min(total_w);
    put_highlighted(
        buf,
        content_x,
        y,
        chord_budget,
        &row.chord_display,
        chord_style,
        match_style,
        &row.chord_match_indices,
    );

    if label_offset >= total_w {
        return;
    }
    let label_x = content_x + label_offset as u16;
    let rem = total_w - label_offset;
    let runs_style = if row.runs_faint {
        if selected {
            theme.on_selection(theme.faint())
        } else {
            theme.faint()
        }
    } else {
        muted_style
    };
    let label_full_w = UnicodeWidthStr::width(row.label.as_str());
    let runs_full_w = UnicodeWidthStr::width(row.runs_col.as_str());
    if row.runs_col.is_empty() || rem < 10 {
        put_highlighted(
            buf,
            label_x,
            y,
            rem,
            &row.label,
            primary_style,
            match_style,
            &row.label_match_indices,
        );
        return;
    }
    if label_full_w + 2 + runs_full_w <= rem {
        put_highlighted(
            buf,
            label_x,
            y,
            label_full_w,
            &row.label,
            primary_style,
            match_style,
            &row.label_match_indices,
        );
        let rx = right_x.saturating_sub(runs_full_w as u16);
        put_highlighted(
            buf,
            rx,
            y,
            runs_full_w,
            &row.runs_col,
            runs_style,
            match_style,
            &row.runs_match_indices,
        );
    } else {
        let min_runs = runs_full_w.min(18).min(rem / 2);
        let label_w = label_full_w
            .min(rem.saturating_sub(min_runs + 2))
            .max(rem / 2);
        let runs_w = rem.saturating_sub(label_w + 2);
        put_highlighted(
            buf,
            label_x,
            y,
            label_w,
            &row.label,
            primary_style,
            match_style,
            &row.label_match_indices,
        );
        if runs_w >= 4 {
            let draw_w = runs_w.min(runs_full_w);
            let rx = right_x.saturating_sub(draw_w as u16);
            put_highlighted(
                buf,
                rx,
                y,
                draw_w,
                &row.runs_col,
                runs_style,
                match_style,
                &row.runs_match_indices,
            );
        }
    }
}

fn indices_for(highlight: Option<&MatchHighlight>, field: MatchField) -> &[usize] {
    highlight.map_or(&[], |hl| hl.indices_for(field))
}

fn split_address_handle<'a>(address: &'a str, base_handle: &str) -> Option<(usize, &'a str)> {
    let rest = address.strip_prefix(base_handle)?;
    rest.starts_with('#')
        .then(|| (base_handle.chars().count(), rest))
}

fn push_hidden_team_role(
    parts: &mut Vec<(String, Vec<usize>)>,
    team: Option<&str>,
    role: Option<&str>,
    team_indices: &[usize],
    role_indices: &[usize],
) {
    let has_team = !team_indices.is_empty();
    let has_role = !role_indices.is_empty();
    if !has_team && !has_role {
        return;
    }
    let team_text = team.filter(|s| !s.is_empty());
    let role_text = role.filter(|s| !s.is_empty());
    match (team_text, role_text) {
        (Some(team), Some(role)) => {
            let shift = team.chars().count() + 3;
            let mut indices = Vec::with_capacity(team_indices.len() + role_indices.len());
            if has_team {
                indices.extend_from_slice(team_indices);
            }
            if has_role {
                indices.extend(role_indices.iter().map(|&idx| idx + shift));
            }
            indices.sort_unstable();
            indices.dedup();
            parts.push((format!("{team} · {role}"), indices));
        }
        (Some(team), None) if has_team => {
            parts.push((team.to_owned(), team_indices.to_vec()));
        }
        (None, Some(role)) if has_role => {
            parts.push((role.to_owned(), role_indices.to_vec()));
        }
        _ => {}
    }
}

fn hidden_prefix_width(parts: &[(String, Vec<usize>)]) -> usize {
    if parts.is_empty() {
        return 0;
    }
    parts
        .iter()
        .map(|(text, _)| UnicodeWidthStr::width(text.as_str()))
        .sum::<usize>()
        + parts.len() * 3
}

#[derive(Clone, Copy)]
struct SlotStyle {
    muted: Style,
    sep: Style,
    matched: Style,
}

fn render_hidden_parts(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: usize,
    parts: &[(String, Vec<usize>)],
    style: SlotStyle,
) {
    if parts.is_empty() {
        return;
    }
    if parts.len() == 1 {
        let (text, indices) = &parts[0];
        if !text.is_empty() {
            put_highlighted(buf, x, y, width, text, style.muted, style.matched, indices);
        }
        return;
    }
    let mut segs = Vec::with_capacity(parts.len() * 2);
    for (text, indices) in parts {
        if text.is_empty() {
            continue;
        }
        if !segs.is_empty() {
            segs.push(StyledSeg::plain(" · ", style.sep));
        }
        segs.push(StyledSeg::highlighted(
            text,
            style.muted,
            style.matched,
            indices,
        ));
    }
    if !segs.is_empty() {
        put_styled_segments(buf, x, y, width, &segs, style.muted);
    }
}

fn render_slot_with_qualifier(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: usize,
    qualifier: &AgentQualifier,
    fallback_desc: &str,
    style: SlotStyle,
) {
    if let Some(qual_text) = qualifier.slot_text() {
        let mut segs = vec![StyledSeg::plain(&qual_text, style.muted)];
        if !fallback_desc.is_empty() {
            segs.push(StyledSeg::plain(" · ", style.sep));
            segs.push(StyledSeg::plain(fallback_desc, style.muted));
        }
        put_styled_segments(buf, x, y, width, &segs, style.muted);
    } else if !fallback_desc.is_empty() {
        put_truncated(buf, x, y, width, fallback_desc, style.muted);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one list row with pre-resolved selection, clock, and layout flags"
)]
fn render_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &ListRow<'_>,
    selected: bool,
    now: Timestamp,
    compact_headers: bool,
    pending_reload: bool,
    theme: &PaletteTheme,
) {
    if selected {
        paint_selection_band(buf, area, y, theme);
    }
    let content_x = area.x + 2;
    let content_w = usize::from(area.width).saturating_sub(3);
    let new_content_x = area.x + 3;
    let new_content_w = usize::from(area.width).saturating_sub(4);
    let primary_style = if selected {
        theme.selection_primary()
    } else {
        theme.body()
    };
    let muted_style = if selected {
        theme.on_selection(theme.muted())
    } else {
        theme.muted()
    };
    let match_style = theme.match_style(selected);

    match row {
        ListRow::Header { label, right } => {
            paint_header_row(
                buf,
                area,
                y,
                label,
                right.as_deref().map(|text| (text, theme.faint())),
                theme,
            );
        }
        ListRow::CommandTargetHeader(target) => {
            render_command_target_header(buf, area, y, target, now, theme);
        }
        ListRow::WorktreeHeader { group, above_count } => {
            render_worktree_header(buf, area, y, group, *above_count, compact_headers, theme);
        }
        ListRow::ClosedNote { text, alarm } => {
            let style = if *alarm { theme.alarm() } else { theme.muted() };
            put_truncated(buf, content_x, y, content_w, text, style);
        }
        ListRow::Blank => {}
        ListRow::Closed {
            row,
            highlight,
            qualifier,
            ..
        } => {
            render_closed_row(
                buf,
                area,
                y,
                row,
                *highlight,
                qualifier,
                selected,
                now,
                primary_style,
                muted_style,
                match_style,
                theme,
            );
        }
        ListRow::RowlessGroup { .. } => {
            let row_style = if selected { primary_style } else { muted_style };
            put_truncated(
                buf,
                new_content_x,
                y,
                new_content_w,
                "no agents · ⏎ new agent here",
                row_style,
            );
        }
        ListRow::Command { entry, .. } => {
            if let Some(row) = entry.command_row.as_deref() {
                render_command_row(
                    buf,
                    area,
                    y,
                    entry,
                    row,
                    selected,
                    pending_reload,
                    primary_style,
                    muted_style,
                    match_style,
                    theme,
                );
            } else {
                let indices = indices_for(entry.highlight.as_ref(), MatchField::Command);
                put_highlighted(
                    buf,
                    content_x,
                    y,
                    content_w,
                    &entry.label,
                    primary_style,
                    match_style,
                    indices,
                );
            }
        }
        ListRow::Agent {
            card,
            highlight,
            qualifier,
            ..
        } => {
            render_agent_row(
                buf,
                area,
                y,
                card,
                *highlight,
                qualifier,
                selected,
                now,
                primary_style,
                muted_style,
                match_style,
                theme,
            );
        }
        ListRow::Recent {
            row,
            profile,
            display,
            now,
            has_any_stats,
            highlight,
            ..
        } => {
            if row.pinned {
                let star_style = if selected {
                    theme.on_selection(theme.accent())
                } else {
                    theme.accent()
                };
                put_char(buf, area.x + 1, y, '★', star_style);
            }
            render_recent_row(
                buf,
                new_content_x,
                area.right() - 1,
                y,
                new_content_w,
                row,
                profile,
                display,
                *now,
                *has_any_stats,
                *highlight,
                selected,
                primary_style,
                muted_style,
                match_style,
                theme,
            );
        }
        ListRow::Profile {
            profile,
            catalog,
            highlight,
            ..
        } => {
            render_profile_row(
                buf,
                new_content_x,
                y,
                new_content_w,
                profile,
                catalog,
                *highlight,
                selected,
                primary_style,
                muted_style,
                match_style,
                theme,
            );
        }
        ListRow::Team {
            team,
            live_count,
            highlight,
            ..
        } => {
            render_team_row(
                buf,
                new_content_x,
                area.right() - 1,
                y,
                new_content_w,
                team,
                *live_count,
                *highlight,
                primary_style,
                muted_style,
                match_style,
            );
        }
        ListRow::KeyHeader { label, right } => {
            paint_header_row(
                buf,
                area,
                y,
                label,
                right.as_deref().map(|text| (text, theme.faint())),
                theme,
            );
        }
        ListRow::KeyNote { text } => {
            put_truncated(buf, content_x, y, content_w, text, theme.muted());
        }
        ListRow::Key { entry, .. } => {
            if let Some(row) = entry.key_row.as_deref() {
                render_key_row(
                    buf,
                    area,
                    y,
                    row,
                    selected,
                    primary_style,
                    muted_style,
                    match_style,
                    theme,
                );
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles and frame clock"
)]
fn render_agent_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    card: &Candidate,
    highlight: Option<&MatchHighlight>,
    qualifier: &AgentQualifier,
    selected: bool,
    now: Timestamp,
    primary_style: Style,
    muted_style: Style,
    match_style: Style,
    theme: &PaletteTheme,
) {
    let (glyph, glyph_style) = theme.row_status_glyph_and_style(card.status_head, selected);
    put_str(buf, area.x + 1, y, area.x + 2, glyph, glyph_style);

    let content_x = area.x + 3;
    let gutter_x = area.right() - 1;
    let right_x = gutter_x.saturating_sub(1);
    let row_w = usize::from(right_x.saturating_sub(content_x));
    let age_w = 4.min(row_w);
    let rem = row_w.saturating_sub(age_w + 1);
    let (handle_w, kind_w, desc_w) = if area.width >= 44 && rem >= 28 {
        (15, 7, rem - 24)
    } else if rem >= 23 {
        (15, 7, 0)
    } else {
        (rem, 0, 0)
    };

    let mut handle_indices = indices_for(highlight, MatchField::Card(CardField::Label)).to_vec();
    let addr_indices = indices_for(highlight, MatchField::Card(CardField::Address));
    let mut addr_slot: Option<(String, Vec<usize>)> = None;
    if !addr_indices.is_empty() {
        if let Some((base_len, lane_suffix)) = split_address_handle(&card.target, &card.label) {
            let mut lane_indices = Vec::new();
            for &idx in addr_indices {
                if idx < base_len {
                    handle_indices.push(idx);
                } else {
                    lane_indices.push(idx - base_len);
                }
            }
            if !lane_indices.is_empty() {
                addr_slot = Some((lane_suffix.to_owned(), lane_indices));
            }
        } else {
            addr_slot = Some((card.target.clone(), addr_indices.to_vec()));
        }
    }
    handle_indices.sort_unstable();
    handle_indices.dedup();
    let handle_style = if card.unread {
        primary_style.add_modifier(Modifier::BOLD)
    } else {
        primary_style
    };
    put_highlighted(
        buf,
        content_x,
        y,
        handle_w,
        &card.label,
        handle_style,
        match_style,
        &handle_indices,
    );

    if kind_w > 0 && !card.kind.is_empty() {
        let kind_x = content_x + handle_w as u16 + 1;
        let kind_style = theme.brand(&card.kind, selected);
        let kind_indices = indices_for(highlight, MatchField::Card(CardField::Kind));
        put_highlighted(
            buf,
            kind_x,
            y,
            kind_w,
            &card.kind,
            kind_style,
            match_style,
            kind_indices,
        );
    }

    if desc_w > 0 {
        let desc_x = content_x + (handle_w + 1 + kind_w + 1) as u16;
        let mut hidden_parts: Vec<(String, Vec<usize>)> = Vec::new();
        let addr_lane_text = addr_slot.as_ref().map(|(text, _)| text.clone());
        if let Some(part) = addr_slot {
            hidden_parts.push(part);
        }
        let name_indices = indices_for(highlight, MatchField::Card(CardField::Name));
        if !name_indices.is_empty() && !card.name.is_empty() {
            hidden_parts.push((card.name.clone(), name_indices.to_vec()));
        }
        let wt_indices = indices_for(highlight, MatchField::Card(CardField::Worktree));
        let mut wt_slot_text: Option<String> = None;
        if !wt_indices.is_empty() && !card.worktree.is_empty() {
            let wt_text = format!("#{}", card.worktree);
            wt_slot_text = Some(wt_text.clone());
            let shifted: Vec<usize> = wt_indices.iter().map(|&idx| idx + 1).collect();
            if let Some((_, existing)) = hidden_parts.iter_mut().find(|(text, _)| text == &wt_text)
            {
                existing.extend(shifted);
                existing.sort_unstable();
                existing.dedup();
            } else {
                hidden_parts.push((wt_text, shifted));
            }
        }
        push_hidden_team_role(
            &mut hidden_parts,
            card.team.as_deref(),
            card.role.as_deref(),
            indices_for(highlight, MatchField::Card(CardField::Team)),
            indices_for(highlight, MatchField::Card(CardField::Role)),
        );
        let branch_indices = indices_for(highlight, MatchField::Card(CardField::Branch));
        if !branch_indices.is_empty() && !card.branch.is_empty() {
            hidden_parts.push((
                format!("branch {}", card.branch),
                branch_indices.iter().map(|&idx| idx + 7).collect(),
            ));
        }
        let pr_indices = indices_for(highlight, MatchField::Card(CardField::Pr));
        if !pr_indices.is_empty()
            && let Some(number) = card.pr
        {
            hidden_parts.push((format!("#{number}"), pr_indices.to_vec()));
        }
        let row_desc_indices = indices_for(highlight, MatchField::Card(CardField::RowDescription));
        let desc_indices = indices_for(highlight, MatchField::Card(CardField::Description));
        if !hidden_parts.is_empty() || !row_desc_indices.is_empty() || !desc_indices.is_empty() {
            prepend_hidden_qualifier(
                &mut hidden_parts,
                qualifier,
                addr_lane_text.as_deref(),
                wt_slot_text.as_deref(),
                (!name_indices.is_empty()).then_some(card.name.as_str()),
            );
        }
        if !row_desc_indices.is_empty() {
            let excerpt_w = desc_w
                .saturating_sub(hidden_prefix_width(&hidden_parts))
                .max(12)
                .min(desc_w);
            hidden_parts.push(description_excerpt(
                &card.row_description,
                row_desc_indices,
                excerpt_w,
            ));
        }
        if !desc_indices.is_empty() {
            let excerpt_w = desc_w
                .saturating_sub(hidden_prefix_width(&hidden_parts))
                .max(12)
                .min(desc_w);
            hidden_parts.push(description_excerpt(
                &card.description,
                desc_indices,
                excerpt_w,
            ));
        }

        let slot_style = SlotStyle {
            muted: muted_style,
            sep: if selected {
                theme.on_selection(theme.faint())
            } else {
                theme.faint()
            },
            matched: match_style,
        };
        if !hidden_parts.is_empty() {
            render_hidden_parts(buf, desc_x, y, desc_w, &hidden_parts, slot_style);
        } else {
            render_slot_with_qualifier(
                buf,
                desc_x,
                y,
                desc_w,
                qualifier,
                &card.row_description,
                slot_style,
            );
        }
    }

    if age_w > 0
        && let Some((age_text, observed_wait)) = format_row_age(card.age_clock, now)
    {
        let age_style = if observed_wait {
            primary_style
        } else {
            muted_style
        };
        let aw = UnicodeWidthStr::width(age_text.as_str()).min(age_w);
        let ax = right_x.saturating_sub(aw as u16);
        put_truncated(buf, ax, y, age_w, &age_text, age_style);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one closed row with pre-resolved styles and frame clock"
)]
fn render_closed_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &ClosedRow,
    highlight: Option<&MatchHighlight>,
    qualifier: &AgentQualifier,
    selected: bool,
    now: Timestamp,
    primary_style: Style,
    muted_style: Style,
    match_style: Style,
    theme: &PaletteTheme,
) {
    let muted_row = row.mute().is_some();
    let glyph_style = if muted_row {
        muted_style
    } else if selected {
        theme.on_selection(theme.faint())
    } else {
        theme.faint()
    };
    put_str(buf, area.x + 1, y, area.x + 2, "–", glyph_style);

    let content_x = area.x + 3;
    let gutter_x = area.right() - 1;
    let right_x = gutter_x.saturating_sub(1);
    let row_w = usize::from(right_x.saturating_sub(content_x));
    let age_w = 4.min(row_w);
    let rem = row_w.saturating_sub(age_w + 1);
    let (handle_w, kind_w, desc_w) = if area.width >= 44 && rem >= 28 {
        (15, 7, rem - 24)
    } else if rem >= 23 {
        (15, 7, 0)
    } else {
        (rem, 0, 0)
    };

    let (base_handle, _) = row.parsed_address();
    let primary_text = row.row_handle();
    let map_handle_idx = |idx: usize| -> Option<usize> {
        if row.is_child() {
            if base_handle.starts_with('@') {
                (idx > 0).then_some(idx + 1)
            } else {
                Some(idx + 2)
            }
        } else {
            Some(idx)
        }
    };
    let mut handle_indices: Vec<usize> =
        indices_for(highlight, MatchField::Closed(ClosedField::Handle))
            .iter()
            .filter_map(|&idx| map_handle_idx(idx))
            .collect();
    let addr_indices = indices_for(highlight, MatchField::Closed(ClosedField::Address));
    let mut addr_slot: Option<(String, Vec<usize>)> = None;
    if !addr_indices.is_empty() {
        let address = closed_search_address(row, &base_handle, qualifier);
        if let Some((base_len, lane_suffix)) = split_address_handle(&address, &base_handle) {
            let mut lane_indices = Vec::new();
            for &idx in addr_indices {
                if idx < base_len {
                    if let Some(mapped) = map_handle_idx(idx) {
                        handle_indices.push(mapped);
                    }
                } else {
                    lane_indices.push(idx - base_len);
                }
            }
            if !lane_indices.is_empty() {
                addr_slot = Some((lane_suffix.to_owned(), lane_indices));
            }
        } else {
            addr_slot = Some((address.into_owned(), addr_indices.to_vec()));
        }
    }
    handle_indices.sort_unstable();
    handle_indices.dedup();
    let handle_style = if muted_row {
        muted_style
    } else if selected {
        primary_style
    } else {
        muted_style
    };
    put_highlighted(
        buf,
        content_x,
        y,
        handle_w,
        &primary_text,
        handle_style,
        match_style,
        &handle_indices,
    );

    let kind_text = row.agent.kind.as_str();
    if kind_w > 0 && !kind_text.is_empty() {
        let kind_x = content_x + handle_w as u16 + 1;
        let kind_style = if muted_row {
            muted_style
        } else {
            theme.brand(kind_text, selected)
        };
        let kind_indices = indices_for(highlight, MatchField::Closed(ClosedField::Kind));
        put_highlighted(
            buf,
            kind_x,
            y,
            kind_w,
            kind_text,
            kind_style,
            match_style,
            kind_indices,
        );
    }

    if desc_w > 0 {
        let desc_x = content_x + (handle_w + 1 + kind_w + 1) as u16;
        let raw_desc = row.agent.description.as_deref().unwrap_or("");
        let reason_desc = row
            .agent
            .end_reason
            .map(rimz::agents::SessionEndReason::closed_label);
        let fallback_desc = row
            .solo_list_note()
            .or_else(|| (!raw_desc.is_empty()).then_some(raw_desc))
            .or(reason_desc)
            .unwrap_or("");
        let mut hidden_parts: Vec<(String, Vec<usize>)> = Vec::new();
        let addr_lane_text = addr_slot.as_ref().map(|(text, _)| text.clone());
        if let Some(part) = addr_slot {
            hidden_parts.push(part);
        }
        let wt_indices = indices_for(highlight, MatchField::Closed(ClosedField::Worktree));
        let mut wt_slot_text: Option<String> = None;
        if !wt_indices.is_empty()
            && let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty())
        {
            let wt_text = format!("#{wt}");
            wt_slot_text = Some(wt_text.clone());
            let shifted: Vec<usize> = wt_indices.iter().map(|&idx| idx + 1).collect();
            if let Some((_, existing)) = hidden_parts.iter_mut().find(|(text, _)| text == &wt_text)
            {
                existing.extend(shifted);
                existing.sort_unstable();
                existing.dedup();
            } else {
                hidden_parts.push((wt_text, shifted));
            }
        }
        push_hidden_team_role(
            &mut hidden_parts,
            row.agent.team.as_deref(),
            row.agent.role.as_deref(),
            indices_for(highlight, MatchField::Closed(ClosedField::Team)),
            indices_for(highlight, MatchField::Closed(ClosedField::Role)),
        );
        let branch_indices = indices_for(highlight, MatchField::Closed(ClosedField::Branch));
        if !branch_indices.is_empty()
            && let Some(branch) = row.agent.branch.as_deref().filter(|s| !s.is_empty())
        {
            hidden_parts.push((
                format!("branch {branch}"),
                branch_indices.iter().map(|&idx| idx + 7).collect(),
            ));
        }
        let desc_indices = indices_for(highlight, MatchField::Closed(ClosedField::Description));
        if !hidden_parts.is_empty() || !desc_indices.is_empty() {
            prepend_hidden_qualifier(
                &mut hidden_parts,
                qualifier,
                addr_lane_text.as_deref(),
                wt_slot_text.as_deref(),
                None,
            );
        }
        if !desc_indices.is_empty() {
            let excerpt_w = desc_w
                .saturating_sub(hidden_prefix_width(&hidden_parts))
                .max(12)
                .min(desc_w);
            hidden_parts.push(description_excerpt(raw_desc, desc_indices, excerpt_w));
        }

        let slot_style = SlotStyle {
            muted: muted_style,
            sep: if muted_row {
                muted_style
            } else if selected {
                theme.on_selection(theme.faint())
            } else {
                theme.faint()
            },
            matched: match_style,
        };
        if !hidden_parts.is_empty() {
            render_hidden_parts(buf, desc_x, y, desc_w, &hidden_parts, slot_style);
        } else {
            render_slot_with_qualifier(
                buf,
                desc_x,
                y,
                desc_w,
                qualifier,
                fallback_desc,
                slot_style,
            );
        }
    }

    if age_w > 0 {
        let age_text = format_closed_age(row.agent.closed, now);
        let aw = UnicodeWidthStr::width(age_text.as_str()).min(age_w);
        let ax = right_x.saturating_sub(aw as u16);
        put_truncated(buf, ax, y, age_w, &age_text, muted_style);
    }
}

fn prepend_hidden_qualifier(
    hidden_parts: &mut Vec<(String, Vec<usize>)>,
    qualifier: &AgentQualifier,
    addr_slot_text: Option<&str>,
    wt_slot_text: Option<&str>,
    matched_name: Option<&str>,
) {
    let Some(qual_text) = qualifier.slot_text() else {
        return;
    };
    let already_shown = match qualifier {
        AgentQualifier::Lane(_) => {
            addr_slot_text.is_some_and(|text| text == qual_text || text.ends_with(&qual_text))
                || wt_slot_text.is_some_and(|text| text == qual_text)
        }
        AgentQualifier::PetName(name) => matched_name == Some(name.as_str()),
        AgentQualifier::None => true,
    };
    if !already_shown {
        hidden_parts.insert(0, (qual_text, Vec::new()));
    }
}

fn pr_marker_word(marker: WorktreeMarker) -> Option<&'static str> {
    match marker {
        WorktreeMarker::PrDequeued => Some("dequeued"),
        WorktreeMarker::PrConflict => Some("conflict"),
        WorktreeMarker::PrQueued => Some("queued"),
        WorktreeMarker::PrOpen => Some("open"),
        WorktreeMarker::PrMerged => Some("merged"),
        WorktreeMarker::PrClosed => Some("closed"),
        WorktreeMarker::Reconciling
        | WorktreeMarker::TrunkMerged
        | WorktreeMarker::TrunkPristine
        | WorktreeMarker::TrunkDiverged => None,
    }
}

fn render_worktree_header(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    group: &RoomGroup,
    above_count: usize,
    compact_headers: bool,
    theme: &PaletteTheme,
) {
    let avail = usize::from(area.width).saturating_sub(3);
    if avail == 0 {
        return;
    }

    let prefix = match group.kind {
        SidebarWorktreeKind::Root | SidebarWorktreeKind::External => None,
        SidebarWorktreeKind::Channel if !group.worktree_backed => {
            Some(format!("{} ", theme.glyph(GlyphRole::ChannelHash)))
        }
        SidebarWorktreeKind::Worktree | SidebarWorktreeKind::Channel => {
            let role = if group.landed_glyph {
                GlyphRole::WorktreeMerge
            } else {
                GlyphRole::WorktreeBranch
            };
            Some(format!("{} ", theme.glyph(role)))
        }
    };
    let qual = group
        .label_qualifier
        .as_deref()
        .map(|text| format!(" · {text}"));
    let team_text = group.team.as_deref().map(|team| format!(" · {team}"));
    let ci_seg = group.ci.map(|ci| theme.worktree_ci_glyph_and_style(ci));
    let pr_text = (!group.root_lane
        && !matches!(
            group.kind,
            SidebarWorktreeKind::Root | SidebarWorktreeKind::External
        ))
    .then_some(group.pr_number)
    .flatten()
    .map(|n| format!(" #{n}"));

    let right_above = (above_count > 0).then(|| (format!("{above_count} above"), theme.faint()));
    let right_pr = if right_above.is_none()
        && !group.root_lane
        && !matches!(
            group.kind,
            SidebarWorktreeKind::Root | SidebarWorktreeKind::External
        ) {
        group.pr_marker.and_then(|marker| {
            let word = pr_marker_word(marker)?;
            let (glyph, style) = theme.worktree_marker_glyph_and_style(marker);
            Some((glyph, word, style))
        })
    } else {
        None
    };

    let mut show_word = !compact_headers && right_pr.is_some();
    let mut show_team = !compact_headers && team_text.is_some();
    let mut show_pr = pr_text.is_some();
    let mut show_ci = ci_seg.is_some();
    let mut show_right = right_above.is_some() || right_pr.is_some();

    let prefix_w = prefix.as_deref().map_or(0, UnicodeWidthStr::width);
    let full_name_w = UnicodeWidthStr::width(group.label.as_str())
        + qual.as_deref().map_or(0, UnicodeWidthStr::width);

    let right_display = |show_right: bool, show_word: bool| -> Option<(String, Style)> {
        if !show_right {
            return None;
        }
        if let Some((text, style)) = &right_above {
            return Some((text.clone(), *style));
        }
        right_pr.as_ref().map(|(glyph, word, style)| {
            let text = if show_word {
                format!("{glyph} {word}")
            } else {
                (*glyph).to_owned()
            };
            (text, *style)
        })
    };

    let extra_w =
        |show_team: bool, show_ci: bool, show_pr: bool, show_right: bool, show_word: bool| {
            let mut w = prefix_w;
            if show_team && let Some(team) = &team_text {
                w += UnicodeWidthStr::width(team.as_str());
            }
            if show_ci && let Some((glyph, _)) = &ci_seg {
                w += 1 + UnicodeWidthStr::width(*glyph);
            }
            if show_pr && let Some(pr) = &pr_text {
                w += UnicodeWidthStr::width(pr.as_str());
            }
            if let Some((right, _)) = right_display(show_right, show_word) {
                w += 1 + UnicodeWidthStr::width(right.as_str());
            }
            w
        };

    let fits_full = |show_team, show_ci, show_pr, show_right, show_word| {
        full_name_w + extra_w(show_team, show_ci, show_pr, show_right, show_word) <= avail
    };

    if !fits_full(show_team, show_ci, show_pr, show_right, show_word) && show_word {
        show_word = false;
    }
    if !fits_full(show_team, show_ci, show_pr, show_right, show_word) && show_team {
        show_team = false;
    }

    let min_name_w = 4.min(full_name_w);
    if min_name_w + extra_w(show_team, show_ci, show_pr, show_right, show_word) > avail && show_pr {
        show_pr = false;
    }
    if min_name_w + extra_w(show_team, show_ci, show_pr, show_right, show_word) > avail && show_ci {
        show_ci = false;
    }
    if min_name_w + extra_w(show_team, show_ci, show_pr, show_right, show_word) > avail
        && show_right
    {
        show_right = false;
    }

    let right = right_display(show_right, show_word);
    let fixed_w = extra_w(show_team, show_ci, show_pr, show_right, show_word);
    let name_budget = avail.saturating_sub(fixed_w).min(full_name_w);

    let mut x = area.x + 1;
    let right_limit = area.right() - 1;
    if let Some(prefix) = &prefix {
        x = put_str(buf, x, y, right_limit, prefix, theme.muted());
    }
    let mut name_segs = vec![StyledSeg::plain(&group.label, theme.header())];
    if let Some(qual) = &qual {
        name_segs.push(StyledSeg::plain(qual, theme.faint()));
    }
    x = put_styled_segments(buf, x, y, name_budget, &name_segs, theme.header());
    if show_team && let Some(team) = &team_text {
        x = put_str(buf, x, y, right_limit, team, theme.faint());
    }
    if show_ci && let Some((glyph, style)) = &ci_seg {
        x = put_str(buf, x, y, right_limit, " ", theme.muted());
        x = put_str(buf, x, y, right_limit, glyph, *style);
    }
    if show_pr && let Some(pr) = &pr_text {
        put_str(buf, x, y, right_limit, pr, theme.muted());
    }
    if let Some((text, style)) = right {
        let rw = UnicodeWidthStr::width(text.as_str());
        let rx = area.right().saturating_sub(2 + rw as u16);
        put_str(buf, rx, y, right_limit, &text, style);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one recent row with pre-resolved styles"
)]
fn render_recent_row(
    buf: &mut Buffer,
    content_x: u16,
    gutter_x: u16,
    y: u16,
    content_w: usize,
    row: &RecentRow,
    profile: &Profile,
    display: &RecentDisplay,
    now: Timestamp,
    has_any_stats: bool,
    highlight: Option<&MatchHighlight>,
    selected: bool,
    primary_style: ratatui::style::Style,
    muted_style: ratatui::style::Style,
    match_style: ratatui::style::Style,
    theme: &PaletteTheme,
) {
    const MIN_COMBO_W: usize = 14;
    const PROVIDER_SLOT: usize = 11;
    const COUNT_SLOT: usize = 3;
    const AGE_SLOT: usize = 3;

    let row_w = content_w.saturating_sub(1);
    let right_x = gutter_x.saturating_sub(1);
    let prov_w = UnicodeWidthStr::width(display.provider.as_str());
    let prov_slot = PROVIDER_SLOT.max(prov_w);
    let count_text = row.stats.as_ref().map(|s| format!("×{}", s.count));
    let age_text = row
        .stats
        .as_ref()
        .map(|s| rimz::theme::fmt::age_short(s.last_used, now));
    let count_slot = count_text
        .as_deref()
        .map_or(COUNT_SLOT, |t| COUNT_SLOT.max(UnicodeWidthStr::width(t)));
    let age_slot = age_text
        .as_deref()
        .map_or(AGE_SLOT, |t| AGE_SLOT.max(UnicodeWidthStr::width(t)));

    let full_right_w = prov_slot + 2 + count_slot + 2 + age_slot;
    let no_age_right_w = prov_slot + 2 + count_slot;

    let (show_count, show_age, right_block_w) =
        if has_any_stats && row_w >= full_right_w + 1 + MIN_COMBO_W {
            (true, true, full_right_w)
        } else if has_any_stats && row_w >= no_age_right_w + 1 + MIN_COMBO_W {
            (true, false, no_age_right_w)
        } else {
            (false, false, prov_w.min(row_w))
        };

    let combo_w = if right_block_w > 0 {
        row_w.saturating_sub(right_block_w + 1)
    } else {
        row_w
    };

    let profile_indices = indices_for(highlight, MatchField::Recent(RecentField::Profile));
    let model_indices = indices_for(highlight, MatchField::Recent(RecentField::Model));
    let warn_style = if selected {
        theme.on_selection(theme.warn())
    } else {
        theme.warn()
    };

    let mut segments: Vec<StyledSeg<'_>> = Vec::with_capacity(9);
    segments.push(StyledSeg::highlighted(
        &profile.name,
        primary_style,
        match_style,
        profile_indices,
    ));
    if !display.model.is_empty() {
        segments.push(StyledSeg::plain(" · ", muted_style));
        segments.push(StyledSeg::highlighted(
            &display.model,
            muted_style,
            match_style,
            model_indices,
        ));
    }
    if !display.effort.is_empty() {
        segments.push(StyledSeg::plain(" · ", muted_style));
        segments.push(StyledSeg::plain(&display.effort, muted_style));
    }
    for (idx, extra) in display.extras.iter().enumerate() {
        segments.push(StyledSeg::plain(" · ", muted_style));
        let extra_style = if extra.warn { warn_style } else { muted_style };
        let extra_indices = indices_for(highlight, MatchField::Recent(RecentField::Extra(idx)));
        segments.push(StyledSeg::highlighted(
            &extra.text,
            extra_style,
            match_style,
            extra_indices,
        ));
    }
    put_styled_segments(buf, content_x, y, combo_w, &segments, muted_style);

    let mut cursor_right = right_x;
    if show_age {
        if let Some(age) = age_text.as_deref() {
            let aw = UnicodeWidthStr::width(age).min(age_slot);
            put_truncated(buf, cursor_right - aw as u16, y, age_slot, age, muted_style);
        }
        cursor_right = cursor_right.saturating_sub((age_slot + 2) as u16);
    }
    if show_count {
        if let Some(count) = count_text.as_deref() {
            let cw = UnicodeWidthStr::width(count).min(count_slot);
            put_truncated(
                buf,
                cursor_right - cw as u16,
                y,
                count_slot,
                count,
                muted_style,
            );
        }
        cursor_right = cursor_right.saturating_sub((count_slot + 2) as u16);
    }
    if !display.provider.is_empty() && row_w > 0 {
        let max_pw = if show_count { prov_slot } else { row_w };
        let drawn_w = prov_w.min(max_pw);
        let prov_style = display
            .brand_key
            .as_deref()
            .map_or(muted_style, |key| theme.brand(key, selected));
        put_truncated(
            buf,
            cursor_right.saturating_sub(drawn_w as u16),
            y,
            max_pw,
            &display.provider,
            prov_style,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles"
)]
fn render_profile_row(
    buf: &mut Buffer,
    content_x: u16,
    y: u16,
    content_w: usize,
    profile: &Profile,
    catalog: &ModelCatalog,
    highlight: Option<&MatchHighlight>,
    selected: bool,
    primary_style: ratatui::style::Style,
    muted_style: ratatui::style::Style,
    match_style: ratatui::style::Style,
    theme: &PaletteTheme,
) {
    let (name_w, sec_w) = if content_w >= 20 {
        (15, content_w - 16)
    } else {
        (content_w, 0)
    };
    let name_indices = indices_for(highlight, MatchField::Profile(ProfileField::Name));
    put_highlighted(
        buf,
        content_x,
        y,
        name_w,
        &profile.name,
        primary_style,
        match_style,
        name_indices,
    );

    if sec_w == 0 {
        return;
    }
    let sec_x = content_x + name_w as u16 + 1;
    if let Some(hl) = highlight
        && hl.field == MatchField::Profile(ProfileField::Description)
    {
        let (excerpt, adjusted) = description_excerpt(&profile.description, &hl.indices, sec_w);
        put_highlighted(
            buf,
            sec_x,
            y,
            sec_w,
            &excerpt,
            muted_style,
            match_style,
            &adjusted,
        );
        return;
    }

    let display_model = profile.display_model(catalog);
    let model_indices = indices_for(highlight, MatchField::Profile(ProfileField::Model));
    let kind_style = profile
        .brand_key()
        .map_or(muted_style, |key| theme.brand(key, selected));
    let mut segments: Vec<StyledSeg<'_>> = Vec::with_capacity(5);
    let push_sep = |segments: &mut Vec<StyledSeg<'_>>| {
        if !segments.is_empty() {
            segments.push(StyledSeg::plain(" · ", muted_style));
        }
    };
    if !profile.kind.is_empty() {
        segments.push(StyledSeg::plain(&profile.kind, kind_style));
    }
    if !display_model.is_empty() {
        push_sep(&mut segments);
        segments.push(StyledSeg::highlighted(
            display_model.as_ref(),
            muted_style,
            match_style,
            model_indices,
        ));
    }
    if !profile.effort.is_empty() {
        push_sep(&mut segments);
        segments.push(StyledSeg::plain(&profile.effort, muted_style));
    }
    put_styled_segments(buf, sec_x, y, sec_w, &segments, muted_style);
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders one row with pre-resolved styles"
)]
fn render_team_row(
    buf: &mut Buffer,
    content_x: u16,
    gutter_x: u16,
    y: u16,
    content_w: usize,
    team: &Team,
    live_count: usize,
    highlight: Option<&MatchHighlight>,
    primary_style: Style,
    muted_style: Style,
    match_style: Style,
) {
    let row_w = content_w.saturating_sub(1);
    let right_x = gutter_x.saturating_sub(1);
    let live_text = (live_count > 0).then(|| format!("{live_count} live"));
    let live_w = live_text.as_deref().map_or(0, UnicodeWidthStr::width);
    let right_reserve = if live_w > 0 { live_w + 1 } else { 0 };
    let (name_w, sec_w) = if row_w >= 20 + right_reserve {
        (15, row_w - 16 - right_reserve)
    } else if row_w > right_reserve {
        (row_w - right_reserve, 0)
    } else {
        (row_w, 0)
    };
    let name_indices = indices_for(highlight, MatchField::Team(TeamField::Name));
    put_highlighted(
        buf,
        content_x,
        y,
        name_w,
        &team.name,
        primary_style,
        match_style,
        name_indices,
    );

    if sec_w > 0 {
        let sec_x = content_x + name_w as u16 + 1;
        let role_indices = match highlight {
            Some(hl)
                if let MatchField::Team(TeamField::Role(role_idx)) = hl.field
                    && let Some(seat) = team.seats.get(role_idx)
                    && let Some(offset) = role_char_offset(&team.layout, &seat.role) =>
            {
                hl.indices.iter().map(|&idx| idx + offset).collect()
            }
            _ => Vec::new(),
        };
        let mut segments: Vec<StyledSeg<'_>> = Vec::with_capacity(2);
        if team.layout.is_empty() {
            segments.push(StyledSeg::plain("team", muted_style));
        } else {
            segments.push(StyledSeg::plain("team · ", muted_style));
            segments.push(StyledSeg::highlighted(
                &team.layout,
                muted_style,
                match_style,
                &role_indices,
            ));
        }
        put_styled_segments(buf, sec_x, y, sec_w, &segments, muted_style);
    }

    if let Some(live) = live_text.as_deref()
        && live_w > 0
        && row_w >= live_w
    {
        put_truncated(
            buf,
            right_x.saturating_sub(live_w as u16),
            y,
            live_w,
            live,
            muted_style,
        );
    }
}

fn role_char_offset(layout: &str, role: &str) -> Option<usize> {
    let mut token_start: Option<(usize, usize)> = None;
    for (char_idx, (byte_idx, ch)) in layout.char_indices().enumerate() {
        let is_delim = matches!(ch, ',' | '/' | ';' | '|') || ch.is_whitespace();
        if is_delim {
            if let Some((start_char, start_byte)) = token_start.take()
                && &layout[start_byte..byte_idx] == role
            {
                return Some(start_char);
            }
        } else if token_start.is_none() {
            token_start = Some((char_idx, byte_idx));
        }
    }
    if let Some((start_char, start_byte)) = token_start
        && &layout[start_byte..] == role
    {
        return Some(start_char);
    }
    None
}

enum ExpandedPickerRow<'a> {
    Row(&'a PickerDisplayRow),
    WrappedInfo(String),
}

impl ExpandedPickerRow<'_> {
    fn selectable_idx(&self) -> Option<usize> {
        match self {
            Self::Row(row) => row.selectable_idx(),
            Self::WrappedInfo(_) => None,
        }
    }

    fn is_header(&self) -> bool {
        matches!(self, Self::Row(row) if row.is_header())
    }
}

fn render_picker_list(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PaletteState,
    picker: &PickerView,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    let new_content_w = usize::from(area.width).saturating_sub(4);
    let wrap_w = new_content_w.saturating_sub(1).max(1);

    let mut expanded: Vec<ExpandedPickerRow<'_>> = Vec::with_capacity(picker.rows.len());
    for row in &picker.rows {
        match row {
            PickerDisplayRow::Info(text) => {
                for line in wrap_lines(text, wrap_w) {
                    expanded.push(ExpandedPickerRow::WrappedInfo(line));
                }
            }
            other => expanded.push(ExpandedPickerRow::Row(other)),
        }
    }

    let header_count = expanded.iter().filter(|row| row.is_header()).count();
    let total_rows = expanded.len();
    let selected_idx = picker.selected;
    let selected_row = selected_idx.and_then(|sel| {
        expanded
            .iter()
            .position(|row| row.selectable_idx() == Some(sel))
    });
    let prev_scroll = state.field.as_ref().map_or(0, |f| f.scroll);
    let mut scroll =
        PaletteState::clamped_scroll(prev_scroll, total_rows, selected_row, viewport_h);
    if !state.suppress_leading_header_snap()
        && selected_idx == Some(0)
        && let Some(sel_row) = selected_row
        && sel_row < viewport_h
        && expanded[..sel_row].iter().all(ExpandedPickerRow::is_header)
    {
        scroll = 0;
    }

    let field_kind = state.field.as_ref().map(|f| f.kind);
    render_viewport_rows(
        buf,
        area,
        &expanded,
        scroll,
        theme,
        |row| selected_idx.is_some() && row.selectable_idx() == selected_idx,
        |buf, area, y, row, is_selected| {
            render_picker_row(buf, area, y, row, is_selected, header_count >= 2, theme);
            if let Some(kind) = field_kind
                && let Some(sel_idx) = row.selectable_idx()
                && let Some(choice) = picker.choices.get(sel_idx)
            {
                hits.list_rows.push(ListRowHit {
                    y,
                    columns: area.x..area.right(),
                    id: RowHitId::NewPicker(kind, choice.clone()),
                });
            }
        },
    );

    if let Some(active) = state.field.as_mut() {
        active.scroll = scroll;
    }
}

fn render_picker_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &ExpandedPickerRow<'_>,
    selected: bool,
    show_header_counts: bool,
    theme: &PaletteTheme,
) {
    if selected {
        paint_selection_band(buf, area, y, theme);
    }
    let new_content_x = area.x + 3;
    let new_content_w = usize::from(area.width).saturating_sub(4);
    let row_w = new_content_w.saturating_sub(1);
    let right_x = area.right().saturating_sub(2);

    let primary_style = if selected {
        theme.selection_primary()
    } else {
        theme.body()
    };
    let muted_style = if selected {
        theme.on_selection(theme.muted())
    } else {
        theme.muted()
    };
    let warn_style = if selected {
        theme.on_selection(theme.warn())
    } else {
        theme.warn()
    };
    let check_style = if selected {
        theme.on_selection(theme.accent())
    } else {
        theme.accent()
    };
    let match_style = theme.match_style(selected);

    match row {
        ExpandedPickerRow::WrappedInfo(line) => {
            put_truncated(buf, new_content_x, y, row_w, line, theme.muted());
        }
        ExpandedPickerRow::Row(inner) => match inner {
            PickerDisplayRow::Header {
                label,
                count,
                right_brand,
            } => {
                let count_text = show_header_counts
                    .then_some(*count)
                    .flatten()
                    .map(|n| n.to_string());
                let right = if let Some((text, brand)) = right_brand {
                    let style = brand
                        .as_deref()
                        .map_or_else(|| theme.muted(), |k| theme.brand(k, false));
                    Some((text.as_str(), style))
                } else {
                    count_text.as_deref().map(|text| (text, theme.faint()))
                };
                paint_header_row(buf, area, y, label, right, theme);
            }
            PickerDisplayRow::Model {
                checked,
                name,
                name_indices,
                tag,
                provider,
                ..
            } => {
                if *checked {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }
                let prov_w = provider
                    .as_ref()
                    .map_or(0, |(text, _)| UnicodeWidthStr::width(text.as_str()))
                    .min(row_w);
                let rem = if prov_w > 0 {
                    row_w.saturating_sub(prov_w + 1)
                } else {
                    row_w
                };
                let tag_len = match tag {
                    Some(ModelTag::Profile) => 7,
                    Some(ModelTag::Matched { text, .. }) => UnicodeWidthStr::width(text.as_str()),
                    None => 0,
                };
                let (name_w, tag_offset, tag_w) = if tag_len > 0 && rem >= 20 {
                    let name_actual = UnicodeWidthStr::width(name.as_str());
                    let preferred = if rem >= 32 { 30 } else { rem / 2 };
                    let shifted = if preferred + tag_len <= rem {
                        preferred
                    } else {
                        rem.saturating_sub(tag_len + 1)
                            .max(name_actual + 2)
                            .min(preferred)
                    };
                    (
                        shifted.saturating_sub(1),
                        shifted,
                        rem.saturating_sub(shifted),
                    )
                } else {
                    (rem, 0, 0)
                };
                put_highlighted(
                    buf,
                    new_content_x,
                    y,
                    name_w,
                    name,
                    primary_style,
                    match_style,
                    name_indices,
                );
                if tag_w > 0
                    && let Some(tag) = tag
                {
                    let tx = new_content_x + tag_offset as u16;
                    match tag {
                        ModelTag::Profile => {
                            put_truncated(buf, tx, y, tag_w, "profile", muted_style);
                        }
                        ModelTag::Matched { text, indices } => {
                            put_highlighted(
                                buf,
                                tx,
                                y,
                                tag_w,
                                text,
                                muted_style,
                                match_style,
                                indices,
                            );
                        }
                    }
                }
                if prov_w > 0
                    && let Some((prov_text, brand)) = provider
                {
                    let pstyle = brand
                        .as_deref()
                        .map_or(muted_style, |k| theme.brand(k, selected));
                    put_truncated(
                        buf,
                        right_x.saturating_sub(prov_w as u16),
                        y,
                        prov_w,
                        prov_text,
                        pstyle,
                    );
                }
            }
            PickerDisplayRow::ModelUnknown {
                filter, provider, ..
            } => {
                let primary = format!("+ use {filter} as written");
                let note = "not in the catalog";
                let note_w = UnicodeWidthStr::width(note);
                let prov_w = provider
                    .as_ref()
                    .map_or(0, |(text, _)| UnicodeWidthStr::width(text.as_str()));
                let right_block_w = if prov_w > 0 {
                    note_w + 2 + prov_w
                } else {
                    note_w
                };
                let show_right = row_w >= right_block_w + 8;
                let left_w = if show_right {
                    row_w.saturating_sub(right_block_w + 1)
                } else {
                    row_w
                };
                put_truncated(buf, new_content_x, y, left_w, &primary, primary_style);
                if show_right {
                    let mut rx = right_x;
                    if let Some((prov_text, brand)) = provider {
                        let pstyle = brand
                            .as_deref()
                            .map_or(muted_style, |k| theme.brand(k, selected));
                        rx = rx.saturating_sub(prov_w as u16);
                        put_truncated(buf, rx, y, prov_w, prov_text, pstyle);
                        rx = rx.saturating_sub(2);
                    }
                    put_truncated(
                        buf,
                        rx.saturating_sub(note_w as u16),
                        y,
                        note_w,
                        note,
                        warn_style,
                    );
                }
            }
            PickerDisplayRow::ModelReset {
                checked,
                label,
                indices,
                ..
            } => {
                if *checked {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }
                put_highlighted(
                    buf,
                    new_content_x,
                    y,
                    row_w,
                    label,
                    primary_style,
                    match_style,
                    indices,
                );
            }
            PickerDisplayRow::Effort {
                checked,
                level,
                indices,
                note,
                ..
            } => {
                if *checked {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }
                let level_w = if note.is_some() && row_w >= 16 {
                    9
                } else {
                    row_w
                };
                put_highlighted(
                    buf,
                    new_content_x,
                    y,
                    level_w,
                    level,
                    primary_style,
                    match_style,
                    indices,
                );
                if let Some(note) = note
                    && row_w >= 16
                {
                    put_truncated(
                        buf,
                        new_content_x + 10,
                        y,
                        row_w.saturating_sub(10),
                        note,
                        muted_style,
                    );
                }
            }
            PickerDisplayRow::Where {
                checked,
                label,
                label_indices,
                note,
                note_indices,
                ..
            } => {
                if *checked {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }
                let label_w = UnicodeWidthStr::width(label.as_str());
                let note_offset = 19.max(label_w + 2);
                let show_note = !note.is_empty() && note_offset + 4 <= row_w;
                let max_label_w = if show_note {
                    note_offset.saturating_sub(1).min(row_w)
                } else {
                    row_w
                };
                put_highlighted(
                    buf,
                    new_content_x,
                    y,
                    max_label_w,
                    label,
                    primary_style,
                    match_style,
                    label_indices,
                );
                if show_note {
                    let nx = new_content_x + note_offset as u16;
                    let nw = row_w.saturating_sub(note_offset);
                    put_highlighted(buf, nx, y, nw, note, muted_style, match_style, note_indices);
                }
            }
            PickerDisplayRow::Option {
                checked,
                label,
                label_indices,
                label_warn,
                right,
                right_indices,
                ..
            } => {
                if *checked {
                    put_char(buf, area.x + 1, y, '✓', check_style);
                }
                let lbl_style = if *label_warn {
                    warn_style
                } else {
                    primary_style
                };
                let right_w = UnicodeWidthStr::width(right.as_str());
                let show_right = !right.is_empty() && row_w >= right_w + 10;
                let left_w = if show_right {
                    row_w.saturating_sub(right_w + 2)
                } else {
                    row_w
                };
                put_highlighted(
                    buf,
                    new_content_x,
                    y,
                    left_w,
                    label,
                    lbl_style,
                    match_style,
                    label_indices,
                );
                if show_right {
                    put_highlighted(
                        buf,
                        right_x.saturating_sub(right_w as u16),
                        y,
                        right_w,
                        right,
                        muted_style,
                        match_style,
                        right_indices,
                    );
                }
            }
            PickerDisplayRow::Unavailable { label, reason } => {
                let reason_w = UnicodeWidthStr::width(*reason);
                let show_reason = row_w >= reason_w + 10;
                let left_w = if show_reason {
                    row_w.saturating_sub(reason_w + 2)
                } else {
                    row_w
                };
                put_truncated(buf, new_content_x, y, left_w, label, theme.muted());
                if show_reason {
                    let reason_x = right_x.saturating_sub(reason_w as u16);
                    put_truncated(buf, reason_x, y, reason_w, reason, theme.muted());
                }
            }
            PickerDisplayRow::Info(_) => {}
        },
    }
}

enum LaunchTakeoverRow {
    Header {
        label: &'static str,
        warn: bool,
    },
    Text(Vec<(String, bool)>),
    Blank,
    Option {
        idx: usize,
        label: String,
        right_tag: Option<&'static str>,
        hit_id: RowHitId,
    },
}

pub(super) fn render_card_actions(
    buf: &mut Buffer,
    area: Rect,
    actions: &mut CardActionsState,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let header = actions.header_label();
    paint_header_row(buf, area, area.y, &header, None, theme);

    let rows = actions.rows();
    let visible = usize::from(area.height.saturating_sub(1));
    if visible == 0 {
        return;
    }
    let selected_row = (!rows.is_empty()).then_some(actions.selected.min(rows.len() - 1));
    let start = PaletteState::clamped_scroll(actions.scroll, rows.len(), selected_row, visible);
    actions.scroll = start;
    for (offset, row) in rows.iter().enumerate().skip(start).take(visible) {
        let y = area.y + 1 + (offset - start) as u16;
        if y >= area.bottom() {
            break;
        }
        hits.list_rows.push(ListRowHit {
            y,
            columns: area.x..area.right(),
            id: RowHitId::CardAction(row.kind),
        });
        let selected = offset == actions.selected;
        if selected {
            paint_selection_band(buf, area, y, theme);
        }
        let primary_style = if row.muted {
            if selected {
                theme.on_selection(theme.muted())
            } else {
                theme.muted()
            }
        } else if selected {
            theme.selection_primary()
        } else {
            theme.body()
        };
        let muted_style = if selected {
            theme.on_selection(theme.muted())
        } else {
            theme.muted()
        };
        let content_x = area.x + 3;
        let right_x = area.right().saturating_sub(2);
        let row_w = usize::from(right_x.saturating_sub(content_x));
        let right_w = UnicodeWidthStr::width(row.right.as_str());
        let show_right = !row.right.is_empty() && row_w >= right_w + 10;
        let label_w = if show_right {
            row_w.saturating_sub(right_w + 2)
        } else {
            row_w
        };
        put_truncated(buf, content_x, y, label_w, &row.label, primary_style);
        if show_right {
            put_str(
                buf,
                right_x.saturating_sub(right_w as u16),
                y,
                area.right() - 1,
                &row.right,
                muted_style,
            );
        }
    }
}

pub(super) fn render_launch_ask(
    buf: &mut Buffer,
    area: Rect,
    ask: &mut LaunchAskState,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }
    let prose_w = usize::from(area.width).saturating_sub(3);
    let mut rows = vec![LaunchTakeoverRow::Header {
        label: "THE LAUNCH ASKS",
        warn: true,
    }];
    push_wrapped_paragraphs(&mut rows, ask.text(), ask.literal_paths(), prose_w);
    rows.push(LaunchTakeoverRow::Blank);
    rows.push(LaunchTakeoverRow::Option {
        idx: 0,
        label: ask.decline_label(),
        right_tag: None,
        hit_id: RowHitId::LaunchAsk(AskChoice::Decline),
    });
    rows.push(LaunchTakeoverRow::Option {
        idx: 1,
        label: ask.yes_label(),
        right_tag: None,
        hit_id: RowHitId::LaunchAsk(AskChoice::Accept),
    });
    render_launch_takeover_rows(
        buf,
        area,
        &rows,
        ask.selected.index(),
        &mut ask.scroll,
        theme,
        hits,
    );
}

pub(super) fn render_launch_refused(
    buf: &mut Buffer,
    area: Rect,
    refused: &mut LaunchRefusedState,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }
    let prose_w = usize::from(area.width).saturating_sub(3);
    let mut rows = vec![LaunchTakeoverRow::Header {
        label: "THE LAUNCH REFUSED",
        warn: false,
    }];
    let headline = format!("worktree `{}` has work in progress.", refused.name);
    push_wrapped_paragraphs(&mut rows, &headline, &[], prose_w);
    for fact in &refused.facts {
        push_wrapped_paragraphs(&mut rows, fact, &[], prose_w);
    }
    rows.push(LaunchTakeoverRow::Blank);
    for (idx, option) in refused.options.iter().enumerate() {
        rows.push(LaunchTakeoverRow::Option {
            idx,
            label: option.label(refused.in_agents_mode),
            right_tag: option.right_tag(),
            hit_id: RowHitId::LaunchRefused(option.clone()),
        });
    }
    render_launch_takeover_rows(
        buf,
        area,
        &rows,
        refused.selected_index(),
        &mut refused.scroll,
        theme,
        hits,
    );
}

enum ContinueOutcomeRow {
    Header,
    Seat(usize),
}

pub(super) fn render_continue_outcome(
    buf: &mut Buffer,
    area: Rect,
    outcome: &mut ContinueOutcomeState,
    suppress_header_snap: bool,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    if viewport_h == 0 || area.width < 4 {
        return;
    }
    let mut rows = Vec::with_capacity(outcome.report.seats.len() + 1);
    rows.push(ContinueOutcomeRow::Header);
    for idx in 0..outcome.report.seats.len() {
        rows.push(ContinueOutcomeRow::Seat(idx));
    }
    let seat_col_w = outcome
        .report
        .seats
        .iter()
        .map(|seat| UnicodeWidthStr::width(seat.seat.as_str()))
        .max()
        .unwrap_or(0)
        .min(24);
    let selected_idx = outcome.selected_index();
    let selected_row = (!outcome.report.seats.is_empty()).then_some(selected_idx + 1);
    let mut scroll =
        PaletteState::clamped_scroll(outcome.scroll, rows.len(), selected_row, viewport_h);
    if !suppress_header_snap
        && selected_idx == 0
        && selected_row == Some(1)
        && viewport_h > 1
        && scroll == 1
    {
        scroll = 0;
    }
    let report = &outcome.report;
    render_viewport_rows(
        buf,
        area,
        &rows,
        scroll,
        theme,
        |row| matches!(row, ContinueOutcomeRow::Seat(idx) if *idx == selected_idx),
        |buf, area, y, row, is_selected| match row {
            ContinueOutcomeRow::Header => {
                let (heading, tone) = report.heading();
                let heading_style = match tone {
                    ContinueHeadingTone::Warn => theme.warn_header(),
                    ContinueHeadingTone::Alarm => theme.alarm_header(),
                    ContinueHeadingTone::Muted => theme.header(),
                };
                let instance = report.instance_label();
                let segs = [
                    StyledSeg::plain(heading, heading_style),
                    StyledSeg::plain("  ", theme.muted()),
                    StyledSeg::plain(&instance, theme.muted()),
                ];
                put_styled_segments(
                    buf,
                    area.x + 1,
                    y,
                    usize::from(area.width).saturating_sub(2),
                    &segs,
                    theme.muted(),
                );
            }
            ContinueOutcomeRow::Seat(idx) => {
                let seat = &report.seats[*idx];
                hits.list_rows.push(ListRowHit {
                    y,
                    columns: area.x..area.right(),
                    id: RowHitId::ContinueOutcome(seat.id()),
                });
                if is_selected {
                    paint_selection_band(buf, area, y, theme);
                }
                let (icon, icon_base, summary, seat_muted) = match &seat.kind {
                    SeatOutcomeKind::StartedFresh { reason } => (
                        "⚠",
                        theme.warn(),
                        format!("started fresh: {}", reason.short),
                        false,
                    ),
                    SeatOutcomeKind::Resumed => ("✓", theme.accent(), "resumed".to_owned(), false),
                    SeatOutcomeKind::NotReopened { reason } => (
                        "–",
                        theme.muted(),
                        format!("not reopened: {}", reason.short),
                        true,
                    ),
                    SeatOutcomeKind::WasLive => ("✓", theme.muted(), "was live".to_owned(), false),
                };
                let icon_style = if is_selected {
                    theme.on_selection(icon_base)
                } else {
                    icon_base
                };
                let seat_style = if seat_muted {
                    if is_selected {
                        theme.on_selection(theme.muted())
                    } else {
                        theme.muted()
                    }
                } else if is_selected {
                    theme.selection_primary()
                } else {
                    theme.body()
                };
                let muted_style = if is_selected {
                    theme.on_selection(theme.muted())
                } else {
                    theme.muted()
                };
                let seat_w = UnicodeWidthStr::width(seat.seat.as_str());
                let gap = " ".repeat(seat_col_w.saturating_sub(seat_w) + 2);
                let segs = [
                    StyledSeg::plain(icon, icon_style),
                    StyledSeg::plain(" ", seat_style),
                    StyledSeg::plain(&seat.seat, seat_style),
                    StyledSeg::plain(&gap, muted_style),
                    StyledSeg::plain(&summary, muted_style),
                ];
                let max_w = usize::from(area.width).saturating_sub(3);
                put_styled_segments(buf, area.x + 2, y, max_w, &segs, muted_style);
            }
        },
    );
    outcome.scroll = scroll;
}

fn push_wrapped_paragraphs(
    rows: &mut Vec<LaunchTakeoverRow>,
    text: &str,
    literals: &[String],
    max_width: usize,
) {
    for paragraph in text.split('\n') {
        if paragraph.trim().is_empty() {
            rows.push(LaunchTakeoverRow::Blank);
            continue;
        }
        for line in wrap_backtick_lines(paragraph, literals, max_width) {
            rows.push(LaunchTakeoverRow::Text(line));
        }
    }
}

fn render_launch_takeover_rows(
    buf: &mut Buffer,
    area: Rect,
    rows: &[LaunchTakeoverRow],
    selected: usize,
    scroll_slot: &mut usize,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let viewport_h = usize::from(area.height);
    let selected_row = rows
        .iter()
        .position(|row| matches!(row, LaunchTakeoverRow::Option { idx, .. } if *idx == selected));
    let scroll = PaletteState::clamped_scroll(*scroll_slot, rows.len(), selected_row, viewport_h);
    render_viewport_rows(
        buf,
        area,
        rows,
        scroll,
        theme,
        |row| matches!(row, LaunchTakeoverRow::Option { idx, .. } if *idx == selected),
        |buf, area, y, row, is_selected| {
            paint_launch_takeover_row(buf, area, y, row, is_selected, theme);
            if let LaunchTakeoverRow::Option { hit_id, .. } = row {
                hits.list_rows.push(ListRowHit {
                    y,
                    columns: area.x..area.right(),
                    id: hit_id.clone(),
                });
            }
        },
    );
    *scroll_slot = scroll;
}

fn paint_launch_takeover_row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    row: &LaunchTakeoverRow,
    selected: bool,
    theme: &PaletteTheme,
) {
    match row {
        LaunchTakeoverRow::Header { label, warn } => {
            let style = if *warn {
                theme.warn_header()
            } else {
                theme.alarm_header()
            };
            put_truncated(
                buf,
                area.x + 1,
                y,
                usize::from(area.width).saturating_sub(2),
                label,
                style,
            );
        }
        LaunchTakeoverRow::Text(segments) => {
            let segs: Vec<StyledSeg<'_>> = segments
                .iter()
                .map(|(text, bold)| {
                    let style = if *bold { theme.title() } else { theme.body() };
                    StyledSeg::plain(text.as_str(), style)
                })
                .collect();
            put_styled_segments(
                buf,
                area.x + 1,
                y,
                usize::from(area.width).saturating_sub(3),
                &segs,
                theme.body(),
            );
        }
        LaunchTakeoverRow::Blank => {}
        LaunchTakeoverRow::Option {
            label, right_tag, ..
        } => {
            if selected {
                paint_selection_band(buf, area, y, theme);
            }
            let primary_style = if selected {
                theme.selection_primary()
            } else {
                theme.body()
            };
            let muted_style = if selected {
                theme.on_selection(theme.muted())
            } else {
                theme.muted()
            };
            let content_x = area.x + 3;
            let right_x = area.right().saturating_sub(2);
            let row_w = usize::from(right_x.saturating_sub(content_x));
            let tag_w = right_tag.map_or(0, UnicodeWidthStr::width);
            let show_tag = right_tag.is_some() && row_w >= tag_w + 10;
            let label_w = if show_tag {
                row_w.saturating_sub(tag_w + 2)
            } else {
                row_w
            };
            put_truncated(buf, content_x, y, label_w, label, primary_style);
            if show_tag && let Some(tag) = right_tag {
                put_str(
                    buf,
                    right_x.saturating_sub(tag_w as u16),
                    y,
                    area.right() - 1,
                    tag,
                    muted_style,
                );
            }
        }
    }
}
