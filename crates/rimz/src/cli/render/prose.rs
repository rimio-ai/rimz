use pulldown_cmark::{Alignment, Event, LinkType, Options, Parser, Tag, TagEnd};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{Table, cell, clip_to_width, paint, palette, terminal_columns};

const MAX_PROSE_WIDTH: usize = 100;
const MIN_PROSE_WIDTH: usize = 24;

/// How agent-authored text reaches a human-facing output surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prose {
    Raw,
    Markdown,
    Light,
}

impl Prose {
    /// Render markdown only when stdout will preserve terminal styling.
    pub(crate) fn for_stdout() -> Self {
        if anstream::AutoStream::choice(&std::io::stdout()) == anstream::ColorChoice::Never {
            Self::Raw
        } else {
            Self::Markdown
        }
    }

    pub(crate) fn lines(self, text: &str, width: usize) -> Vec<String> {
        self.lines_with_style(text, width, None)
    }

    pub(crate) fn lines_with_style(
        self,
        text: &str,
        width: usize,
        base_style: Option<anstyle::Style>,
    ) -> Vec<String> {
        match self {
            Self::Raw => text.lines().map(ToOwned::to_owned).collect(),
            Self::Markdown => Layout::render(text, width.max(1), base_style, LayoutMode::Full),
            Self::Light => Layout::render(text, width.max(1), base_style, LayoutMode::Light),
        }
    }
}

/// Body width for prose following a fixed-width caller-owned prefix.
pub(crate) fn prose_width(prefix_width: usize) -> usize {
    terminal_columns(MAX_PROSE_WIDTH)
        .min(MAX_PROSE_WIDTH)
        .saturating_sub(prefix_width)
        .max(MIN_PROSE_WIDTH)
}

pub(crate) struct StyledFragment {
    text: String,
    style: Option<anstyle::Style>,
    mentions: bool,
    glue_left: bool,
}

impl StyledFragment {
    pub(crate) fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: None,
            mentions: false,
            glue_left: false,
        }
    }

    pub(crate) fn styled(text: impl Into<String>, style: anstyle::Style) -> Self {
        Self {
            text: text.into(),
            style: Some(style),
            mentions: false,
            glue_left: false,
        }
    }

    pub(crate) fn prose(text: impl Into<String>, style: Option<anstyle::Style>) -> Self {
        Self {
            text: text.into(),
            style,
            mentions: true,
            glue_left: false,
        }
    }

    pub(crate) fn paint(&self) -> String {
        if self.mentions {
            paint_mentions_with(&self.text, self.style)
        } else if let Some(style) = self.style {
            paint(style, &self.text)
        } else {
            self.text.clone()
        }
    }
}

#[derive(Clone)]
struct WrapToken {
    text: String,
    style: Option<anstyle::Style>,
    mentions: bool,
}

struct WrapUnit {
    tokens: Vec<WrapToken>,
    width: usize,
}

struct WrapLine {
    fragments: Vec<StyledFragment>,
    width: usize,
    has_text: bool,
}

impl WrapLine {
    fn new(indent: &str) -> Self {
        Self {
            fragments: if indent.is_empty() {
                Vec::new()
            } else {
                vec![StyledFragment::plain(indent)]
            },
            width: UnicodeWidthStr::width(indent),
            has_text: false,
        }
    }

    fn push(&mut self, text: impl Into<String>, token: &WrapToken) {
        self.fragments.push(StyledFragment {
            text: text.into(),
            style: token.style,
            mentions: token.mentions,
            glue_left: false,
        });
        self.has_text = true;
    }
}

pub(crate) fn wrap_fragments(
    fragments: Vec<StyledFragment>,
    width: usize,
    first_indent: &str,
    hang_indent: &str,
) -> Vec<Vec<StyledFragment>> {
    wrap_fragments_mode(fragments, width, first_indent, hang_indent, true)
}

fn wrap_fragments_mode(
    fragments: Vec<StyledFragment>,
    width: usize,
    first_indent: &str,
    hang_indent: &str,
    break_long_words: bool,
) -> Vec<Vec<StyledFragment>> {
    let units = fragment_tokens(fragments);
    if units.is_empty() {
        return vec![if first_indent.is_empty() {
            Vec::new()
        } else {
            vec![StyledFragment::plain(first_indent)]
        }];
    }

    let mut lines = Vec::new();
    let mut line = WrapLine::new(first_indent);

    for unit in units {
        if line.has_text && line.width + 1 + unit.width > width {
            lines.push(line.fragments);
            line = WrapLine::new(hang_indent);
        }
        if line.has_text {
            line.fragments.push(StyledFragment::plain(" "));
            line.width += 1;
        }
        if !break_long_words && !line.has_text && line.width + unit.width > width {
            for token in unit.tokens {
                let token_w = UnicodeWidthStr::width(token.text.as_str());
                line.push(token.text.clone(), &token);
                line.width += token_w;
            }
            continue;
        }

        for token in unit.tokens {
            let mut remaining = token.text.as_str();
            while !remaining.is_empty() {
                let budget = width.saturating_sub(line.width);
                let (end, used) = width_prefix(remaining, budget);
                if end > 0 {
                    line.push(&remaining[..end], &token);
                    line.width += used;
                    remaining = &remaining[end..];
                    if remaining.is_empty() {
                        continue;
                    }
                    lines.push(line.fragments);
                    line = WrapLine::new(hang_indent);
                    continue;
                }

                if line.has_text {
                    lines.push(line.fragments);
                    line = WrapLine::new(hang_indent);
                    continue;
                }

                let ch = remaining
                    .chars()
                    .next()
                    .expect("remaining text is non-empty");
                let clipped = clip_to_width(&ch.to_string(), budget.max(1));
                line.push(clipped, &token);
                line.width += budget.max(1);
                remaining = &remaining[ch.len_utf8()..];
                if !remaining.is_empty() {
                    lines.push(line.fragments);
                    line = WrapLine::new(hang_indent);
                }
            }
        }
    }
    lines.push(line.fragments);
    lines
}

fn fragment_tokens(fragments: Vec<StyledFragment>) -> Vec<WrapUnit> {
    let mut units: Vec<WrapUnit> = Vec::new();
    let mut separated = true;
    for fragment in fragments {
        if !fragment.glue_left {
            separated = true;
        }
        let mut remaining = fragment.text.as_str();
        while !remaining.is_empty() {
            let word_start = remaining
                .find(|ch: char| !ch.is_whitespace())
                .unwrap_or(remaining.len());
            if word_start > 0 {
                separated = true;
                remaining = &remaining[word_start..];
            }
            if remaining.is_empty() {
                break;
            }
            let word_end = remaining
                .find(char::is_whitespace)
                .unwrap_or(remaining.len());
            let word = &remaining[..word_end];
            let token = WrapToken {
                text: word.to_owned(),
                style: fragment.style,
                mentions: fragment.mentions,
            };
            let token_width = UnicodeWidthStr::width(word);
            if separated || units.is_empty() {
                units.push(WrapUnit {
                    tokens: vec![token],
                    width: token_width,
                });
            } else if let Some(unit) = units.last_mut() {
                unit.tokens.push(token);
                unit.width += token_width;
            }
            separated = false;
            remaining = &remaining[word_end..];
        }
    }
    units
}

fn width_prefix(text: &str, budget: usize) -> (usize, usize) {
    let mut end = 0;
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        let char_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + char_width > budget {
            break;
        }
        used += char_width;
        end = index + ch.len_utf8();
    }
    (end, used)
}

pub(crate) fn paint_mentions_with(line: &str, base_style: Option<anstyle::Style>) -> String {
    let mut rendered = String::new();
    let mut index = 0;
    while index < line.len() {
        let ch = line[index..]
            .chars()
            .next()
            .expect("index stays on char boundary");
        if matches!(ch, '@' | '#') && mention_boundary(line, index) {
            let token_start = index + ch.len_utf8();
            let mut token_end = token_start;
            for (offset, token_ch) in line[token_start..].char_indices() {
                if is_mention_char(token_ch) {
                    token_end = token_start + offset + token_ch.len_utf8();
                } else {
                    break;
                }
            }
            let mut paint_end = token_end;
            while paint_end > token_start {
                let tail = line[..paint_end]
                    .chars()
                    .next_back()
                    .expect("paint_end stays on char boundary");
                if matches!(tail, '.' | ',' | ';' | ':' | '!' | '?' | ')') {
                    paint_end -= tail.len_utf8();
                } else {
                    break;
                }
            }
            if paint_end > token_start {
                push_painted(&mut rendered, base_style, &line[..index]);
                rendered.push_str(&paint(palette::cool().bold(), &line[index..paint_end]));
                push_painted(&mut rendered, base_style, &line[paint_end..token_end]);
                rendered.push_str(&paint_mentions_with(&line[token_end..], base_style));
                return rendered;
            }
        }
        index += ch.len_utf8();
    }
    push_painted(&mut rendered, base_style, line);
    rendered
}

fn push_painted(rendered: &mut String, style: Option<anstyle::Style>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(style) = style {
        rendered.push_str(&paint(style, text));
    } else {
        rendered.push_str(text);
    }
}

fn mention_boundary(line: &str, index: usize) -> bool {
    index == 0
        || line[..index]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_whitespace() || ch == '(')
}

fn is_mention_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '/' | '-')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutMode {
    Full,
    Light,
}

struct Layout {
    width: usize,
    mode: LayoutMode,
    lines: Vec<String>,
    inline: Vec<StyledFragment>,
    styles: Vec<anstyle::Style>,
    lists: Vec<ListState>,
    items: Vec<ItemState>,
    quote_depth: usize,
    code: Option<String>,
    link: Option<LinkState>,
    image_depth: usize,
    table: Option<TableBuild>,
}

struct ListState {
    next: Option<u64>,
}

struct ItemState {
    indent: String,
    marker: String,
    emitted: bool,
}

struct LinkState {
    label: String,
    destination: String,
    kind: LinkType,
}

struct TableBuild {
    alignments: Vec<Alignment>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: String,
    heading: bool,
}

impl Layout {
    fn render(
        text: &str,
        width: usize,
        base_style: Option<anstyle::Style>,
        mode: LayoutMode,
    ) -> Vec<String> {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut layout = Self {
            width,
            mode,
            lines: Vec::new(),
            inline: Vec::new(),
            styles: vec![base_style.unwrap_or_default()],
            lists: Vec::new(),
            items: Vec::new(),
            quote_depth: 0,
            code: None,
            link: None,
            image_depth: 0,
            table: None,
        };
        for event in Parser::new_ext(text, options) {
            layout.event(event);
        }
        layout.flush_inline();
        while layout.lines.last().is_some_and(String::is_empty) {
            layout.lines.pop();
        }
        layout.lines
    }

    fn event(&mut self, event: Event<'_>) {
        if self.table.is_some() {
            self.table_event(event);
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if let Some(code) = self.code.as_mut() {
                    code.push_str(&text);
                } else {
                    self.push_prose(&text);
                }
            }
            Event::Html(text) => self.emit_html(&text),
            Event::InlineHtml(text) => self.push_prose(&text),
            Event::Code(text) => {
                let fragment = match self.mode {
                    LayoutMode::Full => {
                        StyledFragment::styled(text.into_string(), palette::accent())
                    }
                    LayoutMode::Light => StyledFragment {
                        text: format!("`{text}`"),
                        style: self.style_option(),
                        mentions: false,
                        glue_left: false,
                    },
                };
                self.push_inline(fragment);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => self.push_prose(&text),
            Event::SoftBreak => self.push_prose(" "),
            Event::HardBreak => {
                if let Some(link) = self.link.as_mut() {
                    link.label.push('\n');
                }
                self.flush_inline();
            }
            Event::Rule => {
                self.flush_inline();
                let line = match self.mode {
                    LayoutMode::Full => {
                        let rule_width = self.available_width().max(1);
                        paint(palette::rule(), &"─".repeat(rule_width))
                    }
                    LayoutMode::Light => paint(palette::faint(), "───"),
                };
                self.emit_preformatted(vec![line]);
                self.push_blank();
            }
            Event::TaskListMarker(checked) => {
                if let Some(item) = self.items.last_mut()
                    && !item.emitted
                {
                    item.marker = if checked { "☑ " } else { "☐ " }.to_owned();
                }
            }
            Event::FootnoteReference(label) => self.push_prose(&format!("[{label}]")),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { .. } => {
                self.push_blank();
                self.push_style(match self.mode {
                    LayoutMode::Full if self.styles[0] == anstyle::Style::new() => {
                        palette::header().bold()
                    }
                    LayoutMode::Full | LayoutMode::Light => self.current_style().bold(),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush_inline();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(_) => {
                self.flush_inline();
                self.code = Some(String::new());
            }
            Tag::HtmlBlock => self.flush_inline(),
            Tag::List(start) => {
                self.flush_inline();
                self.lists.push(ListState { next: start });
            }
            Tag::Item => {
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut().and_then(|list| list.next.as_mut()) {
                    Some(next) => {
                        let marker = format!("{next}. ");
                        *next += 1;
                        marker
                    }
                    None => match self.mode {
                        LayoutMode::Full => "• ".to_owned(),
                        LayoutMode::Light => "- ".to_owned(),
                    },
                };
                self.items.push(ItemState {
                    indent: "  ".repeat(depth),
                    marker,
                    emitted: false,
                });
            }
            Tag::Table(alignments) => {
                self.flush_inline();
                self.table = Some(TableBuild {
                    alignments,
                    headers: Vec::new(),
                    rows: Vec::new(),
                    row: Vec::new(),
                    cell: String::new(),
                    heading: false,
                });
            }
            Tag::Emphasis => self.push_style(self.current_style().italic()),
            Tag::Strong => self.push_style(self.current_style().bold()),
            Tag::Strikethrough => self.push_style(self.current_style().strikethrough()),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } if self.image_depth == 0 => {
                self.link = Some(LinkState {
                    label: String::new(),
                    destination: dest_url.into_string(),
                    kind: link_type,
                });
            }
            Tag::Image { .. } => self.image_depth += 1,
            Tag::Superscript
            | Tag::Subscript
            | Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::Link { .. }
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_inline();
                self.push_blank();
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.pop_style();
                self.push_blank();
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 {
                    self.push_blank();
                }
            }
            TagEnd::CodeBlock => {
                let code = self.code.take().unwrap_or_default();
                let lines = code
                    .split_terminator('\n')
                    .map(|line| format!("    {}", paint(palette::accent(), line)))
                    .collect::<Vec<_>>();
                self.emit_preformatted(if lines.is_empty() {
                    vec!["    ".to_owned()]
                } else {
                    lines
                });
                self.push_blank();
            }
            TagEnd::HtmlBlock => {
                self.flush_inline();
                self.push_blank();
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.push_blank();
                }
            }
            TagEnd::Item => {
                self.flush_inline();
                self.items.pop();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Link => self.finish_link(),
            TagEnd::Image => self.image_depth = self.image_depth.saturating_sub(1),
            TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Table
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::TableCell
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn push_prose(&mut self, text: &str) {
        let fragment = match self.mode {
            LayoutMode::Full => StyledFragment::prose(text, self.style_option()),
            LayoutMode::Light => StyledFragment {
                text: text.to_owned(),
                style: self.style_option(),
                mentions: false,
                glue_left: false,
            },
        };
        self.push_inline(fragment);
    }

    fn push_inline(&mut self, mut fragment: StyledFragment) {
        if let Some(link) = self.link.as_mut() {
            link.label.push_str(&fragment.text);
        }
        fragment.glue_left = self.inline.last().is_some_and(|previous| {
            !previous.text.ends_with(char::is_whitespace)
                && !fragment.text.starts_with(char::is_whitespace)
        });
        self.inline.push(fragment);
    }

    fn push_style(&mut self, style: anstyle::Style) {
        self.styles.push(style);
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn current_style(&self) -> anstyle::Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn style_option(&self) -> Option<anstyle::Style> {
        let style = self.current_style();
        (style != anstyle::Style::new()).then_some(style)
    }

    fn finish_link(&mut self) {
        let Some(link) = self.link.take() else {
            return;
        };
        if self.mode == LayoutMode::Light
            || matches!(link.kind, LinkType::Autolink | LinkType::Email)
            || link.label.trim() == link.destination
        {
            return;
        }
        self.inline.push(StyledFragment::styled(
            format!(" ({})", link.destination),
            palette::faint(),
        ));
    }

    fn emit_html(&mut self, html: &str) {
        self.flush_inline();
        self.emit_preformatted(html.split_terminator('\n').map(ToOwned::to_owned).collect());
    }

    fn flush_inline(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let quote = self.quote_prefix();
        let quote_width = self.quote_depth * UnicodeWidthStr::width("▌ ");
        let (first_indent, hang_indent) = self.item_indents();
        let lines = wrap_fragments_mode(
            std::mem::take(&mut self.inline),
            self.width.saturating_sub(quote_width).max(1),
            &first_indent,
            &hang_indent,
            self.mode == LayoutMode::Full,
        );
        for fragments in lines {
            let body = fragments
                .iter()
                .map(StyledFragment::paint)
                .collect::<String>();
            self.lines.push(format!("{quote}{body}"));
        }
    }

    fn emit_preformatted(&mut self, lines: Vec<String>) {
        let quote = self.quote_prefix();
        let (first_indent, hang_indent) = self.item_indents();
        for (index, line) in lines.into_iter().enumerate() {
            let indent = if index == 0 {
                &first_indent
            } else {
                &hang_indent
            };
            self.lines.push(format!("{quote}{indent}{line}"));
        }
    }

    fn item_indents(&mut self) -> (String, String) {
        let Some(item) = self.items.last_mut() else {
            return (String::new(), String::new());
        };
        let prefix = format!("{}{}", item.indent, item.marker);
        let hang = " ".repeat(UnicodeWidthStr::width(prefix.as_str()));
        if item.emitted {
            (hang.clone(), hang)
        } else {
            item.emitted = true;
            (prefix, hang)
        }
    }

    fn quote_prefix(&self) -> String {
        paint(palette::muted(), "▌ ").repeat(self.quote_depth)
    }

    fn available_width(&self) -> usize {
        self.width
            .saturating_sub(self.quote_depth * UnicodeWidthStr::width("▌ "))
    }

    fn push_blank(&mut self) {
        if self.lines.last().is_some_and(|line| !line.is_empty()) {
            self.lines.push(String::new());
        }
    }

    fn table_event(&mut self, event: Event<'_>) {
        let mut finish = false;
        if let Some(table) = self.table.as_mut() {
            match event {
                Event::Start(Tag::TableHead) => table.heading = true,
                Event::Start(Tag::TableRow) => table.row.clear(),
                Event::Start(Tag::TableCell) => table.cell.clear(),
                Event::End(TagEnd::TableCell) => table.row.push(table.cell.trim().to_owned()),
                Event::End(TagEnd::TableHead) => {
                    table.headers = std::mem::take(&mut table.row);
                    table.heading = false;
                }
                Event::End(TagEnd::TableRow) => {
                    if table.heading {
                        table.headers = std::mem::take(&mut table.row);
                    } else {
                        table.rows.push(std::mem::take(&mut table.row));
                    }
                }
                Event::Text(text)
                | Event::Code(text)
                | Event::Html(text)
                | Event::InlineHtml(text)
                | Event::InlineMath(text)
                | Event::DisplayMath(text) => table.cell.push_str(&text),
                Event::SoftBreak | Event::HardBreak => table.cell.push(' '),
                Event::TaskListMarker(checked) => {
                    table.cell.push_str(if checked { "☑ " } else { "☐ " });
                }
                Event::FootnoteReference(label) => {
                    table.cell.push_str(&format!("[{label}]"));
                }
                Event::End(TagEnd::Table) => finish = true,
                Event::Rule => table.cell.push('─'),
                Event::Start(_) | Event::End(_) => {}
            }
        }
        if finish {
            self.finish_table();
        }
    }

    fn finish_table(&mut self) {
        let Some(build) = self.table.take() else {
            return;
        };
        let right = build
            .alignments
            .iter()
            .enumerate()
            .filter_map(|(index, alignment)| (*alignment == Alignment::Right).then_some(index))
            .collect::<Vec<_>>();
        let mut table = Table::new(build.headers)
            .right(&right)
            .max_width(self.available_width());
        for row in build.rows {
            table.row(row.into_iter().map(cell));
        }
        let mut rendered = Vec::new();
        table
            .render(&mut rendered)
            .expect("rendering a table into memory cannot fail");
        let rendered = String::from_utf8(rendered).expect("table rendering is utf-8");
        self.emit_preformatted(rendered.lines().map(ToOwned::to_owned).collect());
        self.push_blank();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: Vec<String>) -> String {
        anstream::adapter::strip_str(&lines.join("\n")).to_string()
    }

    #[test]
    fn raw_prose_keeps_markdown_syntax_and_lines() {
        assert_eq!(
            Prose::Raw.lines("**bold**\n\n- item", 20),
            vec!["**bold**", "", "- item"]
        );
    }

    #[test]
    fn markdown_styles_and_wraps_blocks() {
        let rendered = plain(Prose::Markdown.lines(
            "# Heading\n\nA **bold** line for @coder.\n\n- item with enough words to wrap",
            24,
        ));
        assert_eq!(
            rendered,
            "Heading\n\nA bold line for @coder.\n\n• item with enough words\n  to wrap"
        );
    }

    #[test]
    fn markdown_preserves_code_and_indents_quotes() {
        let rendered =
            plain(Prose::Markdown.lines("> quoted text\n\n```rust\nlet value = 1;\n```", 40));
        assert_eq!(rendered, "▌ quoted text\n\n    let value = 1;");
    }

    #[test]
    fn markdown_indents_nested_lists_and_spaces_loose_items() {
        let nested = plain(Prose::Markdown.lines("3. outer\n   - inner", 40));
        assert_eq!(nested, "3. outer\n  • inner");

        let loose = plain(Prose::Markdown.lines("- first\n\n- second", 40));
        assert_eq!(loose, "• first\n\n• second");
    }

    #[test]
    fn markdown_renders_links_tasks_and_tables() {
        let rendered = plain(Prose::Markdown.lines(
            "[docs](https://example.com)\n\n- [x] done\n\n| Name | Count |\n| --- | ---: |\n| one | 2 |",
            60,
        ));
        assert!(rendered.contains("docs (https://example.com)"));
        assert!(rendered.contains("☑ done"));
        assert!(rendered.contains("Name  Count\none       2"));
    }

    #[test]
    fn markdown_preserves_inline_punctuation_and_link_breaks() {
        let rendered = plain(Prose::Markdown.lines(
            "Run `cargo test`, then **ship**. Done (*maybe*).\n\nSee the **guide** in [the docs  \nhere](https://example.com) now.",
            80,
        ));

        assert_eq!(
            rendered,
            "Run cargo test, then ship. Done (maybe).\n\nSee the guide in the docs\nhere (https://example.com) now."
        );
    }

    #[test]
    fn markdown_splits_long_tokens_to_the_requested_width() {
        let rendered = Prose::Markdown.lines(
            "https://example.com/a/very/long/path/that/needs/wrapping",
            30,
        );
        let plain = rendered
            .iter()
            .map(|line| anstream::adapter::strip_str(line).to_string())
            .collect::<Vec<_>>();

        assert!(
            plain
                .iter()
                .all(|line| UnicodeWidthStr::width(line.as_str()) <= 30)
        );
        assert_eq!(
            plain.join(""),
            "https://example.com/a/very/long/path/that/needs/wrapping"
        );
    }

    #[test]
    fn markdown_preserves_html_block_lines() {
        let rendered = plain(Prose::Markdown.lines("<div class=\"x\">\nhi\n</div>", 80));

        assert_eq!(rendered, "<div class=\"x\">\nhi\n</div>");
    }

    #[test]
    fn markdown_paints_mentions_but_not_inline_code() {
        let lines = Prose::Markdown.lines("@coder and `@reviewer`", 40);
        assert!(lines[0].contains("\u{1b}["));
        let plain = plain(lines);
        assert_eq!(plain, "@coder and @reviewer");
    }

    #[test]
    fn light_markdown_renders_headings_bold_rules_backticks_dashes_and_plain_links() {
        let input = "\
# Heading

See **strong** and `code` in [the docs](https://example.com).

---

- item with enough words to wrap cleanly";
        let rendered = Prose::Light.lines(input, 30);
        assert!(
            rendered[0].contains("\u{1b}[1m"),
            "heading should be bold: {:?}",
            rendered
        );
        let stripped = plain(rendered);
        assert_eq!(
            stripped,
            "Heading\n\nSee strong and `code` in the\ndocs.\n\n───\n\n- item with enough words to\n  wrap cleanly"
        );
    }

    #[test]
    fn light_markdown_keeps_unbreakable_tokens_whole() {
        let path = "/home/eddie/.rimz/notes/handoff/20261130/tmux-ghostty-escape-in-copy-mode-and-hidden-menu.md";
        let input = format!(
            "Read {path} and follow `crates/rimz/src/store/snapshot/view/aggregate/subagents.rs::project_sub_agent` carefully."
        );
        let lines = Prose::Light.lines(&input, 40);
        let stripped: Vec<String> = lines
            .into_iter()
            .map(|line| anstream::adapter::strip_str(&line).to_string())
            .collect();
        assert!(
            stripped.iter().any(|line| line == path),
            "long path must print whole on its own line:\n{}",
            stripped.join("\n")
        );
        assert!(
            stripped
                .iter()
                .any(|line| line == "`crates/rimz/src/store/snapshot/view/aggregate/subagents.rs::project_sub_agent`"),
            "long code anchor must print whole on its own line:\n{}",
            stripped.join("\n")
        );
    }
}
