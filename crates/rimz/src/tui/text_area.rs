use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const TAB_WIDTH: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAreaOutcome {
    Edited,
    Moved,
    TopBoundary,
    BottomBoundary,
    Ignored,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextAreaStyle {
    pub text: Style,
    pub cursor: Option<Style>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextArea {
    text: String,
    cursor: usize,
    scroll_row: usize,
    preferred_col: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VisualRow {
    start: usize,
    end: usize,
    soft_wrap: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punct,
}

impl TextArea {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.len();
        Self {
            text,
            cursor,
            scroll_row: 0,
            preferred_col: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn line_count(&self) -> usize {
        if self.text.is_empty() {
            0
        } else {
            self.text.split('\n').count()
        }
    }

    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
        self.scroll_row = 0;
        self.preferred_col = None;
    }

    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.preferred_col = None;
    }

    pub fn insert_newline(&mut self) {
        self.insert_str("\n");
    }

    pub fn insert_paste(&mut self, raw: &str) {
        let clean = sanitize_paste(raw);
        self.insert_str(&clean);
    }

    pub fn handle_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        wrap_width: u16,
    ) -> TextAreaOutcome {
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let alt = modifiers.contains(KeyModifiers::ALT);
        let shift = modifiers.contains(KeyModifiers::SHIFT);
        match code {
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc => TextAreaOutcome::Ignored,
            KeyCode::Enter if !ctrl && (alt || shift) => {
                self.insert_newline();
                TextAreaOutcome::Edited
            }
            KeyCode::Enter => TextAreaOutcome::Ignored,
            KeyCode::Char('j' | 'J') if ctrl && !alt => {
                self.insert_newline();
                TextAreaOutcome::Edited
            }
            KeyCode::Char('a' | 'A') if ctrl && !alt => {
                self.move_line_start();
                TextAreaOutcome::Moved
            }
            KeyCode::Char('e' | 'E') if ctrl && !alt => {
                self.move_line_end();
                TextAreaOutcome::Moved
            }
            KeyCode::Char('w' | 'W') if ctrl && !alt => self.delete_word_back(),
            KeyCode::Char('u' | 'U') if ctrl && !alt => self.delete_to_line_start(),
            KeyCode::Char('b' | 'B') if alt && !ctrl => {
                self.cursor = word_left(&self.text, self.cursor);
                self.preferred_col = None;
                TextAreaOutcome::Moved
            }
            KeyCode::Char('f' | 'F') if alt && !ctrl => {
                self.cursor = word_right(&self.text, self.cursor);
                self.preferred_col = None;
                TextAreaOutcome::Moved
            }
            KeyCode::Char(_) if ctrl || alt => TextAreaOutcome::Ignored,
            KeyCode::Char(ch) => {
                if ch == '\n' {
                    self.insert_newline();
                    TextAreaOutcome::Edited
                } else if ch == '\t' || !ch.is_control() {
                    let mut encoded = [0u8; 4];
                    self.insert_str(ch.encode_utf8(&mut encoded));
                    TextAreaOutcome::Edited
                } else {
                    TextAreaOutcome::Ignored
                }
            }
            KeyCode::Left if ctrl || alt => {
                self.cursor = word_left(&self.text, self.cursor);
                self.preferred_col = None;
                TextAreaOutcome::Moved
            }
            KeyCode::Right if ctrl || alt => {
                self.cursor = word_right(&self.text, self.cursor);
                self.preferred_col = None;
                TextAreaOutcome::Moved
            }
            KeyCode::Left => {
                self.cursor = prev_cluster_start(&self.text, self.cursor);
                self.preferred_col = None;
                TextAreaOutcome::Moved
            }
            KeyCode::Right => {
                self.cursor = next_cluster_end(&self.text, self.cursor);
                self.preferred_col = None;
                TextAreaOutcome::Moved
            }
            KeyCode::Up if !ctrl && !alt => self.move_vertical(-1, wrap_width),
            KeyCode::Down if !ctrl && !alt => self.move_vertical(1, wrap_width),
            KeyCode::Home if !ctrl && !alt => {
                self.move_line_start();
                TextAreaOutcome::Moved
            }
            KeyCode::End if !ctrl && !alt => {
                self.move_line_end();
                TextAreaOutcome::Moved
            }
            KeyCode::Backspace if !ctrl && !alt => self.delete_char_back(),
            KeyCode::Delete if !ctrl && !alt => self.delete_char_forward(),
            _ => TextAreaOutcome::Ignored,
        }
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        style: TextAreaStyle,
    ) -> Option<(u16, u16)> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let wrap_width = usize::from(area.width);
        let height = usize::from(area.height);
        let rows = visual_rows(&self.text, wrap_width);
        let (cursor_row, cursor_col) = locate_cursor(&self.text, &rows, self.cursor, wrap_width);
        self.scroll_row = self.effective_scroll_row(rows.len(), cursor_row, height);

        let visible = area.intersection(buf.area);
        for y in visible.y..visible.bottom() {
            for x in visible.x..visible.right() {
                buf[(x, y)].set_symbol(" ").set_style(style.text);
            }
        }

        for offset in 0..height {
            let Some(row) = rows.get(self.scroll_row + offset) else {
                break;
            };
            let y = area
                .y
                .saturating_add(u16::try_from(offset).unwrap_or(u16::MAX));
            if y < buf.area.y || y >= buf.area.bottom() {
                continue;
            }
            let mut pos = row.start;
            let mut col = 0usize;
            while pos < row.end {
                let next = next_cluster_end(&self.text, pos);
                let cluster = &self.text[pos..next];
                let w = cluster_display_width(cluster, col, wrap_width);
                if cluster != "\t" && w > 0 {
                    let x = area
                        .x
                        .saturating_add(u16::try_from(col).unwrap_or(u16::MAX));
                    let w_u16 = u16::try_from(w).unwrap_or(u16::MAX);
                    if x >= buf.area.x
                        && x.saturating_add(w_u16) <= area.right().min(buf.area.right())
                    {
                        buf[(x, y)].set_symbol(cluster).set_style(style.text);
                        for dx in 1..w_u16 {
                            buf[(x + dx, y)].set_symbol("").set_style(style.text);
                        }
                    }
                }
                col += w;
                pos = next;
            }
        }

        let screen = screen_cursor(area, cursor_row, cursor_col, self.scroll_row);
        if let Some(cursor_style) = style.cursor {
            let (cx, cy) = screen;
            if cx >= buf.area.x
                && cx < buf.area.right()
                && cy >= buf.area.y
                && cy < buf.area.bottom()
            {
                let limit_x = area.right().min(buf.area.right());
                if buf[(cx, cy)].symbol().is_empty() && cx > area.x {
                    buf[(cx - 1, cy)].set_style(cursor_style);
                    buf[(cx, cy)].set_style(cursor_style);
                } else if cx + 1 < limit_x && buf[(cx + 1, cy)].symbol().is_empty() {
                    buf[(cx, cy)].set_style(cursor_style);
                    buf[(cx + 1, cy)].set_style(cursor_style);
                } else {
                    buf[(cx, cy)].set_style(cursor_style);
                }
            }
        }
        Some(screen)
    }

    pub fn cursor_position(&self, area: Rect) -> Option<(u16, u16)> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let wrap_width = usize::from(area.width);
        let height = usize::from(area.height);
        let rows = visual_rows(&self.text, wrap_width);
        let (cursor_row, cursor_col) = locate_cursor(&self.text, &rows, self.cursor, wrap_width);
        let scroll = self.effective_scroll_row(rows.len(), cursor_row, height);
        Some(screen_cursor(area, cursor_row, cursor_col, scroll))
    }

    fn effective_scroll_row(&self, row_count: usize, cursor_row: usize, height: usize) -> usize {
        let mut scroll = self.scroll_row;
        if cursor_row < scroll {
            scroll = cursor_row;
        } else if cursor_row >= scroll.saturating_add(height) {
            scroll = cursor_row + 1 - height;
        }
        scroll.min(row_count.saturating_sub(height))
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |idx| idx + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |rel| self.cursor + rel)
    }

    fn move_line_start(&mut self) {
        self.cursor = self.line_start();
        self.preferred_col = None;
    }

    fn move_line_end(&mut self) {
        self.cursor = self.line_end();
        self.preferred_col = None;
    }

    fn delete_char_back(&mut self) -> TextAreaOutcome {
        if self.cursor == 0 {
            return TextAreaOutcome::Moved;
        }
        let prev = prev_cluster_start(&self.text, self.cursor);
        self.text.drain(prev..self.cursor);
        self.cursor = prev;
        self.preferred_col = None;
        TextAreaOutcome::Edited
    }

    fn delete_char_forward(&mut self) -> TextAreaOutcome {
        if self.cursor >= self.text.len() {
            return TextAreaOutcome::Moved;
        }
        let next = next_cluster_end(&self.text, self.cursor);
        self.text.drain(self.cursor..next);
        self.preferred_col = None;
        TextAreaOutcome::Edited
    }

    fn delete_word_back(&mut self) -> TextAreaOutcome {
        if self.cursor == 0 {
            return TextAreaOutcome::Moved;
        }
        let target = if self.text[..self.cursor].ends_with('\n') {
            self.cursor - 1
        } else {
            let start = self.line_start();
            start + word_left(&self.text[start..self.cursor], self.cursor - start)
        };
        if target == self.cursor {
            return TextAreaOutcome::Moved;
        }
        self.text.drain(target..self.cursor);
        self.cursor = target;
        self.preferred_col = None;
        TextAreaOutcome::Edited
    }

    fn delete_to_line_start(&mut self) -> TextAreaOutcome {
        let start = self.line_start();
        if start == self.cursor {
            return TextAreaOutcome::Moved;
        }
        self.text.drain(start..self.cursor);
        self.cursor = start;
        self.preferred_col = None;
        TextAreaOutcome::Edited
    }

    fn move_vertical(&mut self, delta: isize, wrap_width: u16) -> TextAreaOutcome {
        let width = usize::from(wrap_width).max(1);
        let rows = visual_rows(&self.text, width);
        let (row_idx, col) = locate_cursor(&self.text, &rows, self.cursor, width);
        let target_row_idx = if delta < 0 {
            if row_idx == 0 {
                return TextAreaOutcome::TopBoundary;
            }
            row_idx - 1
        } else if row_idx + 1 >= rows.len() {
            return TextAreaOutcome::BottomBoundary;
        } else {
            row_idx + 1
        };
        let desired_col = self.preferred_col.unwrap_or(col);
        self.preferred_col = Some(desired_col);
        self.cursor = offset_for_column(&self.text, rows[target_row_idx], desired_col, width);
        TextAreaOutcome::Moved
    }
}

pub fn sanitize_paste(raw: &str) -> String {
    let stripped = anstream::adapter::strip_str(raw).to_string();
    let mut out = String::with_capacity(stripped.len());
    let mut chars = stripped.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn is_extending(ch: char) -> bool {
    !ch.is_control() && ch != '\n' && ch != '\t' && UnicodeWidthChar::width(ch) == Some(0)
}

fn next_cluster_end(text: &str, pos: usize) -> usize {
    if pos >= text.len() {
        return text.len();
    }
    let mut chars = text[pos..].char_indices();
    let Some((_, first)) = chars.next() else {
        return text.len();
    };
    let mut end = pos + first.len_utf8();
    if first == '\n' || first == '\t' || first.is_control() {
        return end;
    }
    for (rel, ch) in chars {
        if is_extending(ch) {
            end = pos + rel + ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn prev_cluster_start(text: &str, pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    if text[..pos].ends_with('\n') {
        return pos - 1;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let mut cur = line_start;
    while cur < pos {
        let next = next_cluster_end(text, cur);
        if next >= pos {
            return cur;
        }
        cur = next;
    }
    line_start
}

fn cluster_class(cluster: &str) -> CharClass {
    match cluster.chars().next() {
        Some(ch) if ch.is_whitespace() => CharClass::Space,
        Some(ch) if ch.is_alphanumeric() || ch == '_' => CharClass::Word,
        _ => CharClass::Punct,
    }
}

fn word_left(text: &str, mut pos: usize) -> usize {
    while pos > 0 {
        let prev = prev_cluster_start(text, pos);
        if cluster_class(&text[prev..pos]) == CharClass::Space {
            pos = prev;
        } else {
            break;
        }
    }
    if pos == 0 {
        return 0;
    }
    let prev = prev_cluster_start(text, pos);
    let target = cluster_class(&text[prev..pos]);
    pos = prev;
    while pos > 0 {
        let prev = prev_cluster_start(text, pos);
        if cluster_class(&text[prev..pos]) == target {
            pos = prev;
        } else {
            break;
        }
    }
    pos
}

fn word_right(text: &str, mut pos: usize) -> usize {
    while pos < text.len() {
        let next = next_cluster_end(text, pos);
        if cluster_class(&text[pos..next]) == CharClass::Space {
            pos = next;
        } else {
            break;
        }
    }
    if pos >= text.len() {
        return text.len();
    }
    let next = next_cluster_end(text, pos);
    let target = cluster_class(&text[pos..next]);
    pos = next;
    while pos < text.len() {
        let next = next_cluster_end(text, pos);
        if cluster_class(&text[pos..next]) == target {
            pos = next;
        } else {
            break;
        }
    }
    pos
}

fn tab_display_width(col: usize, wrap_width: usize) -> usize {
    (TAB_WIDTH - (col % TAB_WIDTH)).min(wrap_width.saturating_sub(col).max(1))
}

fn cluster_display_width(cluster: &str, col: usize, wrap_width: usize) -> usize {
    if cluster == "\t" {
        tab_display_width(col, wrap_width)
    } else {
        UnicodeWidthStr::width(cluster)
    }
}

fn visual_rows(text: &str, wrap_width: usize) -> Vec<VisualRow> {
    let width = wrap_width.max(1);
    let mut rows = Vec::new();
    let mut line_start = 0usize;
    loop {
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |rel| line_start + rel);
        if line_start == line_end {
            rows.push(VisualRow {
                start: line_start,
                end: line_start,
                soft_wrap: false,
            });
        } else {
            let mut row_start = line_start;
            let mut pos = line_start;
            let mut col = 0usize;
            let mut last_break: Option<usize> = None;
            while pos < line_end {
                let next = next_cluster_end(text, pos);
                let cluster = &text[pos..next];
                let w = cluster_display_width(cluster, col, width);
                if col > 0 && col + w > width {
                    let break_at = last_break.unwrap_or(pos);
                    rows.push(VisualRow {
                        start: row_start,
                        end: break_at,
                        soft_wrap: true,
                    });
                    row_start = break_at;
                    pos = break_at;
                    col = 0;
                    last_break = None;
                    continue;
                }
                col += w;
                if cluster == " " || cluster == "\t" {
                    last_break = Some(next);
                }
                pos = next;
            }
            rows.push(VisualRow {
                start: row_start,
                end: line_end,
                soft_wrap: false,
            });
        }
        if line_end >= text.len() {
            break;
        }
        line_start = line_end + 1;
    }
    rows
}

fn locate_cursor(
    text: &str,
    rows: &[VisualRow],
    cursor: usize,
    wrap_width: usize,
) -> (usize, usize) {
    let width = wrap_width.max(1);
    for (idx, row) in rows.iter().enumerate() {
        let owns = if row.soft_wrap {
            cursor >= row.start && cursor < row.end
        } else {
            cursor >= row.start && cursor <= row.end
        };
        if owns {
            let mut pos = row.start;
            let mut col = 0usize;
            while pos < cursor && pos < row.end {
                let next = next_cluster_end(text, pos);
                col += cluster_display_width(&text[pos..next], col, width);
                pos = next;
            }
            return (idx, col);
        }
    }
    (rows.len().saturating_sub(1), 0)
}

fn offset_for_column(text: &str, row: VisualRow, desired_col: usize, wrap_width: usize) -> usize {
    let width = wrap_width.max(1);
    let max_offset = if row.soft_wrap {
        prev_cluster_start(text, row.end)
    } else {
        row.end
    };
    let mut pos = row.start;
    let mut col = 0usize;
    while pos < max_offset {
        let next = next_cluster_end(text, pos);
        let w = cluster_display_width(&text[pos..next], col, width);
        if col + w > desired_col {
            break;
        }
        col += w;
        pos = next;
    }
    pos
}

fn screen_cursor(
    area: Rect,
    cursor_row: usize,
    cursor_col: usize,
    scroll_row: usize,
) -> (u16, u16) {
    let clamped_col = cursor_col.min(usize::from(area.width.saturating_sub(1)));
    let screen_x = area
        .x
        .saturating_add(u16::try_from(clamped_col).unwrap_or(u16::MAX));
    let screen_y = area
        .y
        .saturating_add(u16::try_from(cursor_row.saturating_sub(scroll_row)).unwrap_or(u16::MAX));
    (screen_x, screen_y)
}

#[cfg(test)]
mod tests;
