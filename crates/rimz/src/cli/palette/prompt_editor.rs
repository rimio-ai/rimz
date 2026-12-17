use jiff::Timestamp;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use rimz::prompt_history::PromptEntry;
use rimz::tui::text_area::{TextArea, TextAreaStyle};
use unicode_width::UnicodeWidthStr;

use super::model::{InputMode, PaletteState};
use super::mouse::{FrameHits, ListRowHit, RowHitId};
use super::ui::{PaletteTheme, put_char, put_str, put_truncated, render_scroll_gutter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptHistoryCursor {
    At(usize),
    Between(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptEditorState {
    pub(super) area: TextArea,
    pub(super) touched: bool,
    pub(super) return_input_mode: InputMode,
    pub(super) history_cursor: Option<PromptHistoryCursor>,
    pub(super) unsent_draft: String,
    pub(super) pending_ctrl_x: bool,
    pub(super) last_wrap_width: u16,
    pub(super) last_viewport_height: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptHistoryId {
    pub(super) at: Timestamp,
    pub(super) text: String,
}

impl PromptHistoryId {
    pub(super) fn from_entry(entry: &PromptEntry) -> Self {
        Self {
            at: entry.at,
            text: entry.text.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptHistoryState {
    pub(super) editor: PromptEditorState,
    pub(super) filter: String,
    pub(super) selected: Option<PromptHistoryId>,
    pub(super) scroll: usize,
}

pub(super) fn resolve_history_selected(
    entries: &[PromptEntry],
    matches: &[usize],
    selected: Option<&PromptHistoryId>,
) -> usize {
    let Some(target) = selected else {
        return 0;
    };
    matches
        .iter()
        .position(|&entry_idx| {
            entries
                .get(entry_idx)
                .is_some_and(|entry| entry.at == target.at && entry.text == target.text)
        })
        .unwrap_or(0)
}

pub(super) fn matching_history_indices(entries: &[PromptEntry], filter: &str) -> Vec<usize> {
    if filter.is_empty() {
        return (0..entries.len()).collect();
    }
    let needle = filter.to_lowercase();
    entries
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| entry.text.to_lowercase().contains(&needle).then_some(idx))
        .collect()
}

impl PromptEditorState {
    pub(super) fn new(initial: &str, return_input_mode: InputMode) -> Self {
        Self {
            area: TextArea::with_text(initial),
            touched: false,
            return_input_mode,
            history_cursor: None,
            unsent_draft: String::new(),
            pending_ctrl_x: false,
            last_wrap_width: 56,
            last_viewport_height: 1,
        }
    }
}

pub(super) fn line_count_label(lines: usize) -> String {
    if lines == 1 {
        "1 line".to_owned()
    } else {
        format!("{lines} lines")
    }
}

pub(super) fn char_count_label(chars: usize) -> String {
    if chars == 1 {
        "1 char".to_owned()
    } else {
        format!("{chars} chars")
    }
}

pub(super) const fn editor_key_label(room_takes_ctrl_g: bool) -> &'static str {
    if room_takes_ctrl_g { "^x ^e" } else { "^g" }
}

pub(super) struct EditorRenderMeta<'a> {
    pub(super) profile_name: &'a str,
    pub(super) history_enabled: bool,
    pub(super) history_count: usize,
    pub(super) editor_name: &'a str,
    pub(super) room_takes_ctrl_g: bool,
    pub(super) show_cursor: bool,
    pub(super) large: bool,
}

pub(super) fn render_prompt_editor(
    buf: &mut Buffer,
    area: Rect,
    editor: &mut PromptEditorState,
    meta: &EditorRenderMeta<'_>,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    if area.height == 0 || area.width < 4 {
        return;
    }

    let stats = (!editor.area.is_empty()).then(|| {
        let lines = editor.area.line_count();
        let chars = editor.area.char_count();
        let full = format!("{} · {}", line_count_label(lines), char_count_label(chars));
        if meta.large && usize::from(area.width) >= 11 + UnicodeWidthStr::width(full.as_str()) {
            full
        } else {
            line_count_label(lines)
        }
    });

    let right_w = stats.as_deref().map_or(0, UnicodeWidthStr::width);
    let label_max =
        usize::from(area.width).saturating_sub(2 + usize::from(stats.is_some()) + right_w);
    put_truncated(buf, area.x + 1, area.y, label_max, "PROMPT", theme.header());
    if let Some(stats_text) = stats.as_deref()
        && usize::from(area.width) > right_w + 3
    {
        let rx = area.right().saturating_sub(2 + right_w as u16);
        put_str(buf, rx, area.y, area.right() - 1, stats_text, theme.muted());
    }

    let text_h = area.height.saturating_sub(1);
    let text_w = area.width.saturating_sub(2);
    if text_h == 0 || text_w == 0 {
        return;
    }
    let text_rect = Rect::new(area.x + 1, area.y + 1, text_w, text_h);
    editor.last_wrap_width = text_rect.width.max(1);
    editor.last_viewport_height = text_rect.height.max(1);
    hits.prompt_text_rect = Some(text_rect);

    let cursor_style = meta
        .show_cursor
        .then_some(Style::default().add_modifier(Modifier::REVERSED));
    let screen_cursor = editor.area.render(
        text_rect,
        buf,
        TextAreaStyle {
            text: theme.body(),
            cursor: cursor_style,
        },
    );

    if meta.show_cursor
        && let Some((cx, cy)) = screen_cursor
        && cx >= text_rect.x
        && cx < text_rect.right()
        && cy >= text_rect.y
        && cy < text_rect.bottom()
    {
        let text = editor.area.text();
        let cur = editor.area.cursor();
        let at_blank_cell = cur >= text.len() || text.as_bytes()[cur] == b'\n';
        if at_blank_cell {
            put_char(buf, cx, cy, '█', theme.body());
        }
    }

    if editor.area.is_empty() {
        let hint_x = area.x + 3;
        let hint_w = usize::from(area.width).saturating_sub(4);
        let ed_key = editor_key_label(meta.room_takes_ctrl_g);
        let third_line = if meta.history_enabled && meta.history_count > 0 {
            let noun = if meta.history_count == 1 {
                "earlier prompt"
            } else {
                "earlier prompts"
            };
            format!(
                "↑ or ^r: {} {noun} · {ed_key}: edit in {}",
                meta.history_count, meta.editor_name
            )
        } else {
            format!("{ed_key}: edit in {}", meta.editor_name)
        };
        let hint_lines = [
            format!("Type the task for {}.", meta.profile_name),
            "⏎ launches · ^j or alt-⏎ adds a line".to_owned(),
            third_line,
        ];
        let base_y = text_rect.y.saturating_add(2);
        for (idx, line) in hint_lines.iter().enumerate() {
            let y = base_y.saturating_add(idx as u16);
            if y >= area.bottom() {
                break;
            }
            put_truncated(buf, hint_x, y, hint_w, line, theme.muted());
        }
    }
}

pub(super) fn render_prompt_history(
    buf: &mut Buffer,
    area: Rect,
    history: &mut PromptHistoryState,
    entries: &[PromptEntry],
    now: Timestamp,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    if area.height == 0 || area.width < 4 {
        return;
    }

    let matches = matching_history_indices(entries, &history.filter);
    let count_text = (!matches.is_empty()).then(|| matches.len().to_string());
    let count_w = count_text.as_deref().map_or(0, UnicodeWidthStr::width);
    let label_max =
        usize::from(area.width).saturating_sub(2 + usize::from(count_text.is_some()) + count_w);
    put_truncated(
        buf,
        area.x + 1,
        area.y,
        label_max,
        "PROMPT HISTORY",
        theme.header(),
    );
    if let Some(count) = count_text.as_deref()
        && usize::from(area.width) > count_w + 3
    {
        let rx = area.right().saturating_sub(2 + count_w as u16);
        put_str(buf, rx, area.y, area.right() - 1, count, theme.faint());
    }

    let rows_h = usize::from(area.height.saturating_sub(1));
    if rows_h == 0 {
        return;
    }
    if matches.is_empty() {
        let message = if entries.is_empty() {
            "no earlier prompts"
        } else {
            "no matching prompt"
        };
        put_truncated(
            buf,
            area.x + 2,
            area.y + 1,
            usize::from(area.width).saturating_sub(3),
            message,
            theme.muted(),
        );
        return;
    }

    let selected_idx = resolve_history_selected(entries, &matches, history.selected.as_ref());
    history.scroll =
        PaletteState::clamped_scroll(history.scroll, matches.len(), Some(selected_idx), rows_h);

    let content_x = area.x + 3;
    let gutter_x = area.right() - 1;
    let right_end = gutter_x.saturating_sub(1);
    let content_w = usize::from(right_end.saturating_sub(content_x));

    for (vis_idx, &entry_idx) in matches.iter().skip(history.scroll).take(rows_h).enumerate() {
        let abs_idx = history.scroll + vis_idx;
        let selected = abs_idx == selected_idx;
        let y = area.y + 1 + vis_idx as u16;
        if selected {
            let sel_bg = theme.selection_bg();
            for x in area.x..gutter_x {
                buf[(x, y)].set_symbol(" ").set_style(sel_bg);
            }
            put_char(buf, area.x, y, '▶', theme.selection_primary());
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
        let entry = &entries[entry_idx];
        hits.list_rows.push(ListRowHit {
            y,
            columns: area.x..area.right(),
            id: RowHitId::PromptHistory(PromptHistoryId::from_entry(entry)),
        });
        let age = rimz::theme::fmt::age_short(entry.at, now);
        let right_text = format!("→ {}  {age}", entry.to);
        let right_w = UnicodeWidthStr::width(right_text.as_str());
        let left_w = if content_w > right_w + 6 {
            let rx = right_end - right_w as u16;
            put_str(buf, rx, y, right_end, &right_text, muted_style);
            content_w - right_w - 2
        } else {
            content_w
        };
        let first_line = entry.text.split('\n').next().unwrap_or("");
        if entry.text.contains('\n') && UnicodeWidthStr::width(first_line) < left_w {
            let preview = format!("{first_line}…");
            put_truncated(buf, content_x, y, left_w, &preview, primary_style);
        } else {
            put_truncated(buf, content_x, y, left_w, first_line, primary_style);
        }
    }

    let list_rect = Rect::new(area.x, area.y + 1, area.width, rows_h as u16);
    render_scroll_gutter(
        buf,
        list_rect,
        history.scroll > 0,
        history.scroll + rows_h < matches.len(),
        theme,
    );
}
