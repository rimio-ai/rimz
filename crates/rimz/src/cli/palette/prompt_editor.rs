use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use rimz::tui::text_area::{TextArea, TextAreaStyle};
use unicode_width::UnicodeWidthStr;

use super::model::InputMode;
use super::ui::{PaletteTheme, put_char, put_str, put_truncated};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptEditorState {
    pub(super) area: TextArea,
    pub(super) touched: bool,
    pub(super) return_input_mode: InputMode,
    pub(super) history_index: Option<usize>,
    pub(super) unsent_draft: String,
    pub(super) pending_ctrl_x: bool,
    pub(super) last_wrap_width: u16,
}

impl PromptEditorState {
    pub(super) fn new(initial: &str, return_input_mode: InputMode) -> Self {
        Self {
            area: TextArea::with_text(initial),
            touched: false,
            return_input_mode,
            history_index: None,
            unsent_draft: String::new(),
            pending_ctrl_x: false,
            last_wrap_width: 56,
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

pub(super) const fn editor_key_label(use_zellij_chord: bool) -> &'static str {
    if use_zellij_chord { "^x ^e" } else { "^g" }
}

pub(super) struct EditorRenderMeta<'a> {
    pub(super) profile_name: &'a str,
    pub(super) history_enabled: bool,
    pub(super) history_count: usize,
    pub(super) editor_name: &'a str,
    pub(super) use_zellij_chord: bool,
    pub(super) show_cursor: bool,
    pub(super) large: bool,
}

pub(super) fn render_prompt_editor(
    buf: &mut Buffer,
    area: Rect,
    editor: &mut PromptEditorState,
    meta: &EditorRenderMeta<'_>,
    theme: &PaletteTheme,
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
        let ed_key = editor_key_label(meta.use_zellij_chord);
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
