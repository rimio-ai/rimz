//! Theme-resolved frame renderer for the palette (regions, tabs, input, notice, footer, and
//! shared cell-drawing primitives).

mod details;
mod list;

use std::collections::BTreeMap;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use rimz::config::{ThemeConfig, ThemeProviderStyle};
use rimz::theme::{Palette, Tone, resolve_provider_brand};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::Mode;
use super::launch::{Place, Step};
use super::model::{Effect, Entry, InputMode, NoticeTone, PaletteState};
use crate::cli::render::tui_color;

const MIN_WIDTH: u16 = 32;
const MIN_HEIGHT: u16 = 8;
const LARGE_WIDTH: u16 = 80;
const TOP_RULE_HEIGHT: u16 = 20;

pub(super) struct PaletteTheme {
    palette: Palette,
    providers: BTreeMap<String, ThemeProviderStyle>,
    no_color: bool,
}

impl PaletteTheme {
    pub(super) fn resolve(config: &ThemeConfig, truecolor: bool, no_color: bool) -> Self {
        Self {
            palette: Palette::resolve(config, config.effective_theme_mode().depth(truecolor)),
            providers: config.providers.clone(),
            no_color,
        }
    }

    fn fg(&self, tone: Tone) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(tui_color(tone))
        }
    }

    pub(super) fn on_selection(&self, style: Style) -> Style {
        if self.no_color {
            style
        } else {
            style.bg(tui_color(self.palette.selection_bg()))
        }
    }

    pub(super) fn active_tab(&self) -> Style {
        self.on_selection(self.fg(self.palette.selection()))
            .add_modifier(Modifier::BOLD)
    }

    pub(super) fn body(&self) -> Style {
        self.fg(self.palette.body())
    }

    pub(super) fn title(&self) -> Style {
        self.body().add_modifier(Modifier::BOLD)
    }

    pub(super) fn muted(&self) -> Style {
        self.fg(self.palette.muted())
    }

    pub(super) fn header(&self) -> Style {
        self.muted().add_modifier(Modifier::BOLD)
    }

    pub(super) fn faint(&self) -> Style {
        self.fg(self.palette.faint())
    }

    pub(super) fn rule(&self) -> Style {
        self.fg(self.palette.rule())
    }

    pub(super) fn accent(&self) -> Style {
        self.fg(self.palette.accent())
    }

    pub(super) fn nav_badge(&self) -> Style {
        self.accent().add_modifier(Modifier::BOLD)
    }

    pub(super) fn selection_bg(&self) -> Style {
        self.on_selection(Style::default())
    }

    pub(super) fn selection_primary(&self) -> Style {
        self.on_selection(self.fg(self.palette.selection()))
    }

    pub(super) fn match_style(&self, selected: bool) -> Style {
        let base = if self.no_color {
            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            self.fg(self.palette.accent()).add_modifier(Modifier::BOLD)
        };
        if selected {
            self.on_selection(base)
        } else {
            base
        }
    }

    pub(super) fn brand(&self, kind: &str, selected: bool) -> Style {
        let brand = resolve_provider_brand(kind, &self.providers);
        let style = self.fg(brand.tone(&self.palette));
        if selected {
            self.on_selection(style)
        } else {
            style
        }
    }

    pub(super) fn warn(&self) -> Style {
        self.fg(self.palette.warn())
    }

    pub(super) fn alarm(&self) -> Style {
        self.fg(self.palette.alarm())
    }
}

#[derive(Clone, Copy)]
struct FrameLayout {
    large: bool,
    has_top_rule: bool,
    list_area: Rect,
    details_area: Option<Rect>,
    sep_x: Option<u16>,
    bottom_y: u16,
    footer_y: u16,
}

impl FrameLayout {
    fn compute(area: Rect) -> Option<Self> {
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
            return None;
        }
        let large = area.width >= LARGE_WIDTH;
        let has_top_rule = large && area.height >= TOP_RULE_HEIGHT;
        let body_y = area.y + 2 + u16::from(has_top_rule);
        let footer_y = area.bottom() - 1;
        let bottom_y = footer_y - 1;
        let body_h = bottom_y.saturating_sub(body_y);
        let (list_w, sep_x, details_area) = if large {
            let lw = ((usize::from(area.width) * 58 + 50) / 100) as u16;
            let sx = area.x + lw;
            let dw = area.width.saturating_sub(lw + 1);
            (lw, Some(sx), Some(Rect::new(sx + 1, body_y, dw, body_h)))
        } else {
            (area.width, None, None)
        };
        Some(Self {
            large,
            has_top_rule,
            list_area: Rect::new(area.x, body_y, list_w, body_h),
            details_area,
            sep_x,
            bottom_y,
            footer_y,
        })
    }
}

pub(super) fn body_height(area: Rect) -> usize {
    FrameLayout::compute(area)
        .map(|layout| usize::from(layout.list_area.height))
        .unwrap_or(1)
        .max(1)
}

pub(super) fn render(frame: &mut Frame<'_>, state: &mut PaletteState, theme: &PaletteTheme) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    let buf = frame.buffer_mut();
    let Some(layout) = FrameLayout::compute(area) else {
        render_too_small(buf, area, theme);
        return;
    };

    let entries = state.entries();
    render_tabs(buf, area, state, theme);
    render_input(buf, area, state, &entries, theme);

    if layout.has_top_rule
        && let Some(sep_x) = layout.sep_x
    {
        render_horizontal_rule(buf, area.x, area.y + 2, area.width, sep_x, '┬', theme);
    }

    list::render_list(buf, layout.list_area, state, &entries, theme);

    if let (Some(sep_x), Some(details_area)) = (layout.sep_x, layout.details_area) {
        let rule_style = theme.rule();
        for y in layout.list_area.y..layout.bottom_y {
            put_char(buf, sep_x, y, '│', rule_style);
        }
        details::render_details_pane(buf, details_area, state, &entries, theme);
    }

    if let Some(notice) = state.active_notice() {
        render_notice(buf, area.x, layout.bottom_y, area.width, &notice, theme);
    } else if layout.large
        && let Some(sep_x) = layout.sep_x
    {
        render_horizontal_rule(buf, area.x, layout.bottom_y, area.width, sep_x, '┴', theme);
    } else {
        details::render_strip(
            buf,
            area.x,
            layout.bottom_y,
            area.width,
            state,
            &entries,
            theme,
        );
    }

    render_footer(
        buf,
        area.x,
        layout.footer_y,
        area.width,
        state,
        &entries,
        theme,
    );
}

fn render_too_small(buf: &mut Buffer, area: Rect, theme: &PaletteTheme) {
    let style = theme.muted();
    put_str(
        buf,
        area.x,
        area.y,
        area.right(),
        " palette needs 32x8",
        style,
    );
    if area.height >= 2 {
        let size = format!(" (now {}x{})", area.width, area.height);
        put_str(buf, area.x, area.y + 1, area.right(), &size, style);
    }
}

fn render_tabs(buf: &mut Buffer, area: Rect, state: &PaletteState, theme: &PaletteTheme) {
    let active_idx = match state.mode() {
        Mode::Cards | Mode::Worktrees => 0,
        Mode::New => 1,
        Mode::Commands => 2,
    };
    let tabs = ["Agents", "+ New", "> Commands"];
    let mut x = area.x + 1;
    let y = area.y;
    for (idx, label) in tabs.iter().enumerate() {
        if idx > 0 {
            x += 1;
        }
        let (text, style) = if idx == active_idx {
            (format!("[{label}]"), theme.active_tab())
        } else {
            (format!(" {label} "), theme.muted())
        };
        x = put_str(buf, x, y, area.right(), &text, style);
    }
    let room = state.session();
    let room_w = UnicodeWidthStr::width(room);
    if room_w > 0 && usize::from(x.saturating_sub(area.x)) + 2 + room_w < usize::from(area.width) {
        let room_x = area.right().saturating_sub((room_w + 1) as u16);
        put_str(buf, room_x, y, area.right(), room, theme.muted());
    }
}

fn render_input(
    buf: &mut Buffer,
    area: Rect,
    state: &mut PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let y = area.y + 1;
    let show_count = !state.is_text_only_step()
        && !(state.mode() == Mode::New && state.launch_state().is_loading());
    let count_text = show_count.then(|| entries.len().to_string());
    let navigating = state.input_mode == InputMode::Navigating && !state.is_text_only_step();

    let right_text_w = match (navigating, &count_text) {
        (true, Some(count)) => 3 + 2 + UnicodeWidthStr::width(count.as_str()),
        (true, None) => 3,
        (false, Some(count)) => UnicodeWidthStr::width(count.as_str()),
        (false, None) => 0,
    };
    let right_x = if right_text_w > 0 {
        area.right().saturating_sub((right_text_w + 1) as u16)
    } else {
        area.right().saturating_sub(1)
    };
    if right_text_w > 0 {
        let mut rx = right_x;
        if navigating {
            rx = put_str(buf, rx, y, area.right(), "j/k", theme.nav_badge());
            if count_text.is_some() {
                rx += 2;
            }
        }
        if let Some(count) = &count_text {
            put_str(buf, rx, y, area.right(), count, theme.muted());
        }
    }

    let right_gap = u16::from(right_text_w > 0);
    let left_limit = right_x.saturating_sub(right_gap);
    let mut x = area.x + 1;
    let editable: String;

    match state.mode() {
        Mode::Cards => {
            editable = state.query.clone();
        }
        Mode::Worktrees => {
            x = put_str(buf, x, y, left_limit, "#", theme.accent());
            x = put_str(buf, x, y, left_limit, " ", theme.body());
            editable = state.query.strip_prefix('#').unwrap_or_default().to_owned();
        }
        Mode::Commands => {
            x = put_str(buf, x, y, left_limit, ">", theme.accent());
            x = put_str(buf, x, y, left_limit, " ", theme.body());
            editable = state.query.strip_prefix('>').unwrap_or_default().to_owned();
        }
        Mode::New => {
            x = put_str(buf, x, y, left_limit, "+", theme.accent());
            x = put_str(buf, x, y, left_limit, " ", theme.body());
            if let Some(flow) = state.flow() {
                x = put_str(buf, x, y, left_limit, &flow.profile, theme.muted());
                x = put_str(buf, x, y, left_limit, " ", theme.muted());
                x = put_str(buf, x, y, left_limit, "›", theme.faint());
                x = put_str(buf, x, y, left_limit, " ", theme.muted());
                match flow.step {
                    Step::Where => {
                        x = put_str(buf, x, y, left_limit, "where: ", theme.muted());
                        editable = flow.filter.clone();
                    }
                    Step::Name => {
                        x = put_str(buf, x, y, left_limit, "new worktree", theme.muted());
                        x = put_str(buf, x, y, left_limit, " ", theme.muted());
                        x = put_str(buf, x, y, left_limit, "›", theme.faint());
                        x = put_str(buf, x, y, left_limit, " ", theme.muted());
                        x = put_str(buf, x, y, left_limit, "name: ", theme.muted());
                        editable = flow.name.clone();
                    }
                    Step::Prompt => {
                        let place = prompt_place_crumb(state, flow.place.as_ref(), &flow.name);
                        x = put_str(buf, x, y, left_limit, &place, theme.muted());
                        x = put_str(buf, x, y, left_limit, " ", theme.muted());
                        x = put_str(buf, x, y, left_limit, "›", theme.faint());
                        x = put_str(buf, x, y, left_limit, " ", theme.muted());
                        x = put_str(buf, x, y, left_limit, "prompt: ", theme.muted());
                        editable = flow.prompt.clone();
                    }
                }
            } else {
                editable = state.query.strip_prefix('+').unwrap_or_default().to_owned();
            }
        }
    }

    let typing = state.input_mode == InputMode::Typing || state.is_text_only_step();
    let avail = usize::from(left_limit.saturating_sub(x));
    let cursor_w = usize::from(typing);
    let text_budget = avail.saturating_sub(cursor_w);
    state.clamp_input_scroll(&editable, text_budget);

    let text_style = if typing { theme.body() } else { theme.muted() };
    if state.input_scroll > 0 && text_budget > 0 {
        let mut visible = String::from("…");
        visible.extend(editable.chars().skip(state.input_scroll));
        x = put_str(buf, x, y, x + text_budget as u16, &visible, text_style);
    } else if text_budget > 0 {
        x = put_str(buf, x, y, x + text_budget as u16, &editable, text_style);
    }
    if typing && x < left_limit {
        put_char(buf, x, y, '█', theme.body());
    }
}

fn prompt_place_crumb(state: &PaletteState, place: Option<&Place>, name: &str) -> String {
    match place {
        Some(Place::New) => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                "new worktree".to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        Some(place) => state
            .place_option_for(place)
            .map(|option| option.label)
            .unwrap_or_else(|| "main".to_owned()),
        None => "main".to_owned(),
    }
}

fn render_horizontal_rule(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    sep_x: u16,
    junction: char,
    theme: &PaletteTheme,
) {
    let style = theme.rule();
    for cx in x..x + width {
        let ch = if cx == sep_x { junction } else { '─' };
        put_char(buf, cx, y, ch, style);
    }
}

fn render_notice(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    notice: &super::model::Notice,
    theme: &PaletteTheme,
) {
    let (prefix, style) = match notice.tone {
        NoticeTone::Alarm => ("✗ ", theme.alarm()),
        NoticeTone::Warn => ("⚠ ", theme.warn()),
    };
    let text = format!("{prefix}{}", notice.text);
    put_truncated(
        buf,
        x + 1,
        y,
        usize::from(width.saturating_sub(1)),
        &text,
        style,
    );
}

fn render_footer(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let (cmd, enabled) = state.footer_command();
    let cmd_style = if enabled {
        theme.accent()
    } else {
        theme.muted()
    };
    let mut hints = footer_hints(state, entries, enabled);
    let total_w = usize::from(width);
    let cmd_w = UnicodeWidthStr::width(cmd.as_str());

    while !hints.is_empty() {
        let hints_w = hints_display_width(&hints);
        if 1 + cmd_w + 2 + hints_w < total_w {
            put_str(buf, x + 1, y, x + width, &cmd, cmd_style);
            let mut hx = x + width - 1 - hints_w as u16;
            for (idx, (key, word)) in hints.iter().enumerate() {
                if idx > 0 {
                    hx += 2;
                }
                if !key.is_empty() {
                    hx = put_str(buf, hx, y, x + width, key, theme.body());
                    hx += 1;
                }
                hx = put_str(buf, hx, y, x + width, word, theme.muted());
            }
            return;
        }
        hints.pop();
    }

    let max_cmd_w = total_w.saturating_sub(1);
    let fitted = fit_footer_command(&cmd, max_cmd_w);
    put_str(buf, x + 1, y, x + width, &fitted, cmd_style);
}

fn footer_hints(
    state: &PaletteState,
    entries: &[Entry],
    enabled: bool,
) -> Vec<(&'static str, &'static str)> {
    if state.is_direct_esc_close() {
        return vec![("esc", "close")];
    }
    if state.mode() == Mode::New
        && let Some(flow) = state.flow()
    {
        match flow.step {
            Step::Name => {
                return if enabled {
                    vec![("⏎", "next: prompt"), ("esc", "back")]
                } else {
                    vec![("", "fix the name"), ("esc", "back")]
                };
            }
            Step::Prompt => {
                return vec![("⏎", "launch"), ("esc", "back")];
            }
            Step::Where => {
                if entries.is_empty() {
                    return if state.input_mode == InputMode::Navigating {
                        vec![("⌫", "erase"), ("/", "type"), ("esc", "back")]
                    } else {
                        vec![("⌫", "erase"), ("esc", "for j/k")]
                    };
                }
                let enter = if entries
                    .get(state.selected)
                    .is_some_and(|e| e.id == "where:new")
                {
                    ("⏎", "next: name")
                } else {
                    ("⏎", "next: prompt")
                };
                return if state.input_mode == InputMode::Navigating {
                    vec![("j k", "move"), ("/", "type"), enter, ("esc", "back")]
                } else if flow.filter.is_empty() {
                    vec![enter, ("⌫", "back"), ("esc", "for j/k")]
                } else {
                    vec![enter, ("esc", "for j/k")]
                };
            }
        }
    }
    if entries.is_empty() {
        return if state.input_mode == InputMode::Navigating {
            vec![("⌫", "erase"), ("/", "type"), ("esc", "close")]
        } else {
            vec![("⌫", "erase"), ("esc", "for j/k")]
        };
    }
    let enter = match state.mode() {
        Mode::Cards => {
            let paneless = entries
                .get(state.selected)
                .and_then(|entry| state.card_by_id(&entry.id))
                .is_some_and(|card| card.pane.is_none());
            if paneless {
                ("⏎", "reopen")
            } else {
                ("⏎", "go to pane")
            }
        }
        Mode::Worktrees => ("⏎", "go to first card"),
        Mode::Commands => {
            let show = entries
                .get(state.selected)
                .and_then(|entry| entry.action.as_ref())
                .is_some_and(|action| action.effect == Effect::Show);
            if show {
                ("⏎", "show output")
            } else {
                ("⏎", "run")
            }
        }
        Mode::New => ("⏎", "next: where"),
    };
    if state.input_mode == InputMode::Navigating {
        vec![("j k", "move"), ("/", "type"), enter, ("esc", "close")]
    } else {
        vec![enter, ("esc", "for j/k")]
    }
}

fn hints_display_width(hints: &[(&str, &str)]) -> usize {
    let items: usize = hints
        .iter()
        .map(|(key, word)| {
            if key.is_empty() {
                UnicodeWidthStr::width(*word)
            } else {
                UnicodeWidthStr::width(*key) + 1 + UnicodeWidthStr::width(*word)
            }
        })
        .sum();
    items + hints.len().saturating_sub(1) * 2
}

fn fit_footer_command(cmd: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(cmd) <= max_width {
        return cmd.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let marker = " --prompt '";
    if let Some(pos) = cmd.rfind(marker)
        && cmd.ends_with('\'')
        && pos + marker.len() < cmd.len()
    {
        let prefix = &cmd[..pos + marker.len()];
        let value = &cmd[pos + marker.len()..cmd.len() - 1];
        let prefix_w = UnicodeWidthStr::width(prefix);
        if prefix_w + 2 <= max_width {
            let budget = max_width - prefix_w - 2;
            let mut out = String::from(prefix);
            let mut used = 0usize;
            for ch in value.chars() {
                let w = ch.width().unwrap_or(0);
                if used + w > budget {
                    break;
                }
                out.push(ch);
                used += w;
            }
            out.push_str("…'");
            return out;
        }
    }
    truncate_middle(cmd, max_width)
}

fn truncate_middle(text: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_owned();
    }
    let left_budget = (max_width - 1) / 2;
    let right_budget = (max_width - 1) - left_budget;
    let mut left = String::new();
    let mut left_w = 0usize;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if left_w + w > left_budget {
            break;
        }
        left.push(ch);
        left_w += w;
    }
    let mut right_chars = Vec::new();
    let mut right_w = 0usize;
    for ch in text.chars().rev() {
        let w = ch.width().unwrap_or(0);
        if right_w + w > right_budget {
            break;
        }
        right_chars.push(ch);
        right_w += w;
    }
    let mut out = left;
    out.push('…');
    for ch in right_chars.into_iter().rev() {
        out.push(ch);
    }
    out
}

pub(super) struct StyledSeg<'a> {
    pub(super) text: &'a str,
    pub(super) style: Style,
    pub(super) match_style: Option<Style>,
    pub(super) indices: &'a [usize],
}

pub(super) fn fill_row(buf: &mut Buffer, x: u16, y: u16, width: u16, style: Style) {
    let right = (x + width).min(buf.area.right());
    if y < buf.area.y || y >= buf.area.bottom() {
        return;
    }
    for cx in x..right {
        buf[(cx, y)].set_symbol(" ").set_style(style);
    }
}

pub(super) fn put_char(buf: &mut Buffer, x: u16, y: u16, ch: char, style: Style) {
    if x < buf.area.x || x >= buf.area.right() || y < buf.area.y || y >= buf.area.bottom() {
        return;
    }
    let w = ch.width().unwrap_or(0);
    if w == 0 || x + w as u16 > buf.area.right() {
        return;
    }
    buf[(x, y)].set_char(ch).set_style(style);
    for dx in 1..w {
        buf[(x + dx as u16, y)].set_symbol("").set_style(style);
    }
}

pub(super) fn put_str(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    max_x: u16,
    text: &str,
    style: Style,
) -> u16 {
    let limit = max_x.min(buf.area.right());
    if y < buf.area.y || y >= buf.area.bottom() {
        return x;
    }
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if w == 0 {
            continue;
        }
        if x + w as u16 > limit {
            break;
        }
        put_char(buf, x, y, ch, style);
        x += w as u16;
    }
    x
}

pub(super) fn put_truncated(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_width: usize,
    text: &str,
    style: Style,
) -> u16 {
    put_highlighted(buf, x, y, max_width, text, style, style, &[])
}

#[expect(
    clippy::too_many_arguments,
    reason = "draws one highlighted run at a cell coordinate"
)]
pub(super) fn put_highlighted(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    max_width: usize,
    text: &str,
    base_style: Style,
    match_style: Style,
    indices: &[usize],
) -> u16 {
    if max_width == 0 || y < buf.area.y || y >= buf.area.bottom() {
        return x;
    }
    let total_w = UnicodeWidthStr::width(text);
    let truncated = total_w > max_width;
    let budget = if truncated {
        max_width.saturating_sub(1)
    } else {
        max_width
    };
    let mut used = 0usize;
    let mut hi = 0usize;
    for (idx, ch) in text.chars().enumerate() {
        let w = ch.width().unwrap_or(0);
        if w == 0 {
            continue;
        }
        if used + w > budget {
            break;
        }
        while hi < indices.len() && indices[hi] < idx {
            hi += 1;
        }
        let style = if hi < indices.len() && indices[hi] == idx {
            hi += 1;
            match_style
        } else {
            base_style
        };
        put_char(buf, x, y, ch, style);
        x += w as u16;
        used += w;
    }
    if truncated {
        put_char(buf, x, y, '…', base_style);
        x += 1;
    }
    x
}

pub(super) fn put_styled_segments(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    max_width: usize,
    segments: &[StyledSeg<'_>],
    ellipsis_style: Style,
) -> u16 {
    if max_width == 0 || y < buf.area.y || y >= buf.area.bottom() {
        return x;
    }
    let total_w: usize = segments
        .iter()
        .map(|seg| UnicodeWidthStr::width(seg.text))
        .sum();
    let truncated = total_w > max_width;
    let budget = if truncated {
        max_width.saturating_sub(1)
    } else {
        max_width
    };
    let mut used = 0usize;
    'outer: for seg in segments {
        let mut hi = 0usize;
        for (idx, ch) in seg.text.chars().enumerate() {
            let w = ch.width().unwrap_or(0);
            if w == 0 {
                continue;
            }
            if used + w > budget {
                break 'outer;
            }
            while hi < seg.indices.len() && seg.indices[hi] < idx {
                hi += 1;
            }
            let style = if hi < seg.indices.len() && seg.indices[hi] == idx {
                hi += 1;
                seg.match_style.unwrap_or(seg.style)
            } else {
                seg.style
            };
            put_char(buf, x, y, ch, style);
            x += w as u16;
            used += w;
        }
    }
    if truncated {
        put_char(buf, x, y, '…', ellipsis_style);
        x += 1;
    }
    x
}

pub(super) fn wrap_lines(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut current = String::new();
        let mut current_w = 0usize;
        for word in paragraph.split_whitespace() {
            let word_w = UnicodeWidthStr::width(word);
            if current.is_empty() {
                if word_w <= max_width {
                    current.push_str(word);
                    current_w = word_w;
                } else {
                    push_broken_word(&mut lines, &mut current, &mut current_w, word, max_width);
                }
            } else if current_w + 1 + word_w <= max_width {
                current.push(' ');
                current.push_str(word);
                current_w += 1 + word_w;
            } else {
                lines.push(std::mem::take(&mut current));
                current_w = 0;
                if word_w <= max_width {
                    current.push_str(word);
                    current_w = word_w;
                } else {
                    push_broken_word(&mut lines, &mut current, &mut current_w, word, max_width);
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    lines
}

fn push_broken_word(
    lines: &mut Vec<String>,
    current: &mut String,
    current_w: &mut usize,
    word: &str,
    max_width: usize,
) {
    for ch in word.chars() {
        let w = ch.width().unwrap_or(0);
        if *current_w + w > max_width && !current.is_empty() {
            lines.push(std::mem::take(current));
            *current_w = 0;
        }
        current.push(ch);
        *current_w += w;
    }
}

pub(super) fn wrap_lines_capped(text: &str, max_width: usize, max_lines: usize) -> Vec<String> {
    let mut lines = wrap_lines(text, max_width);
    if lines.len() <= max_lines {
        return lines;
    }
    lines.truncate(max_lines);
    if let Some(last) = lines.last_mut() {
        let budget = max_width.saturating_sub(1);
        let mut cut = String::new();
        let mut used = 0usize;
        for ch in last.chars() {
            let w = ch.width().unwrap_or(0);
            if used + w > budget {
                break;
            }
            cut.push(ch);
            used += w;
        }
        let trimmed = cut.trim_end().to_owned();
        *last = format!("{trimmed}…");
    }
    lines
}
