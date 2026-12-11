use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;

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
    }

    pub fn insert_str(&mut self, _text: &str) {}

    pub fn insert_newline(&mut self) {}

    pub fn insert_paste(&mut self, _raw: &str) {}

    pub fn handle_key(
        &mut self,
        _code: KeyCode,
        _modifiers: KeyModifiers,
        _wrap_width: u16,
    ) -> TextAreaOutcome {
        TextAreaOutcome::Ignored
    }

    pub fn render(
        &mut self,
        _area: Rect,
        _buf: &mut Buffer,
        _style: TextAreaStyle,
    ) -> Option<(u16, u16)> {
        let _ = self.scroll_row;
        None
    }

    pub fn cursor_position(&self, _area: Rect) -> Option<(u16, u16)> {
        None
    }
}

pub fn sanitize_paste(raw: &str) -> String {
    raw.to_owned()
}
