//! Large-class details pane and small-class single-line strip (round1 section 3.5).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use super::{
    PaletteTheme, StyledSeg, put_str, put_styled_segments, put_truncated, wrap_lines,
    wrap_lines_capped,
};
use crate::cli::palette::Mode;
use crate::cli::palette::launch::{Place, PlaceOption};
use crate::cli::palette::model::{CommandGroup, Effect, Entry, PaletteState, SelectedNewRow};

const NO_PANE_DETAIL: &str = "no pane · Enter reopens it in its parent's subagent zone";

struct PaneCursor {
    x: u16,
    y: u16,
    bottom: u16,
    inner_w: usize,
}

impl PaneCursor {
    fn new(area: Rect) -> Option<Self> {
        if area.width < 4 || area.height == 0 {
            return None;
        }
        Some(Self {
            x: area.x + 1,
            y: area.y,
            bottom: area.bottom(),
            inner_w: usize::from(area.width - 2),
        })
    }

    fn has_space(&self) -> bool {
        self.y < self.bottom
    }

    fn val_width(&self) -> usize {
        self.inner_w.saturating_sub(10)
    }

    fn rule(&mut self, buf: &mut Buffer, theme: &PaletteTheme) {
        if !self.has_space() {
            return;
        }
        let line = "─".repeat(self.inner_w);
        put_str(
            buf,
            self.x,
            self.y,
            self.x + self.inner_w as u16,
            &line,
            theme.rule(),
        );
        self.y += 1;
    }

    fn title(
        &mut self,
        buf: &mut Buffer,
        primary: &str,
        secondary: Option<(&str, Style)>,
        theme: &PaletteTheme,
    ) {
        if !self.has_space() {
            return;
        }
        let mut segments = vec![StyledSeg::plain(primary, theme.title())];
        if let Some((sec_text, sec_style)) = secondary
            && !sec_text.is_empty()
        {
            segments.push(StyledSeg::plain(" · ", theme.muted()));
            segments.push(StyledSeg::plain(sec_text, sec_style));
        }
        put_styled_segments(buf, self.x, self.y, self.inner_w, &segments, theme.muted());
        self.y += 1;
    }

    fn text_line(&mut self, buf: &mut Buffer, text: &str, style: Style) {
        if !self.has_space() {
            return;
        }
        put_truncated(buf, self.x, self.y, self.inner_w, text, style);
        self.y += 1;
    }

    fn wrapped(&mut self, buf: &mut Buffer, text: &str, style: Style, max_lines: Option<usize>) {
        let lines = match max_lines {
            Some(cap) => wrap_lines_capped(text, self.inner_w, cap),
            None => wrap_lines(text, self.inner_w),
        };
        for line in lines {
            if !self.has_space() {
                break;
            }
            put_truncated(buf, self.x, self.y, self.inner_w, &line, style);
            self.y += 1;
        }
    }

    fn write_kv_prefix(&self, buf: &mut Buffer, active: bool, label: &str, theme: &PaletteTheme) {
        if active {
            put_str(buf, self.x, self.y, self.x + 2, "› ", theme.accent());
        }
        put_truncated(buf, self.x + 2, self.y, 8, label, theme.muted());
    }

    fn kv_single(
        &mut self,
        buf: &mut Buffer,
        active: bool,
        label: &str,
        value: &str,
        value_style: Style,
        theme: &PaletteTheme,
    ) {
        if !self.has_space() {
            return;
        }
        self.write_kv_prefix(buf, active, label, theme);
        let val_w = self.val_width();
        put_truncated(buf, self.x + 10, self.y, val_w, value, value_style);
        self.y += 1;
    }

    fn kv_segments(
        &mut self,
        buf: &mut Buffer,
        active: bool,
        label: Option<&str>,
        segments: &[StyledSeg<'_>],
        theme: &PaletteTheme,
    ) {
        if !self.has_space() {
            return;
        }
        if let Some(label) = label {
            self.write_kv_prefix(buf, active, label, theme);
        }
        let val_w = self.val_width();
        put_styled_segments(buf, self.x + 10, self.y, val_w, segments, theme.muted());
        self.y += 1;
    }

    fn kv_segments_with_mark(
        &mut self,
        buf: &mut Buffer,
        active: bool,
        label: &str,
        segments: &[StyledSeg<'_>],
        mark: Option<&str>,
        theme: &PaletteTheme,
    ) {
        if !self.has_space() {
            return;
        }
        self.write_kv_prefix(buf, active, label, theme);
        let val_w = self.val_width();
        let left_w: usize = segments
            .iter()
            .map(|seg| UnicodeWidthStr::width(seg.text))
            .sum();
        if let Some(mark) = mark {
            let mark_w = UnicodeWidthStr::width(mark);
            if left_w + 2 + mark_w <= val_w {
                put_styled_segments(buf, self.x + 10, self.y, left_w, segments, theme.muted());
                let mx = self.x + 10 + (val_w - mark_w) as u16;
                put_str(buf, mx, self.y, mx + mark_w as u16, mark, theme.muted());
                self.y += 1;
                return;
            }
        }
        put_styled_segments(buf, self.x + 10, self.y, val_w, segments, theme.muted());
        self.y += 1;
    }

    fn segments_line(
        &mut self,
        buf: &mut Buffer,
        segments: &[StyledSeg<'_>],
        theme: &PaletteTheme,
    ) {
        if !self.has_space() {
            return;
        }
        put_styled_segments(buf, self.x, self.y, self.inner_w, segments, theme.muted());
        self.y += 1;
    }

    fn kv_continuation(&mut self, buf: &mut Buffer, text: &str, style: Style) {
        if !self.has_space() {
            return;
        }
        let val_w = self.val_width();
        put_truncated(buf, self.x + 10, self.y, val_w, text, style);
        self.y += 1;
    }

    fn kv_wrapped(
        &mut self,
        buf: &mut Buffer,
        active: bool,
        label: &str,
        text: &str,
        value_style: Style,
        theme: &PaletteTheme,
    ) {
        let val_w = self.val_width();
        let lines = wrap_lines(text, val_w);
        if lines.is_empty() {
            return;
        }
        for (idx, line) in lines.into_iter().enumerate() {
            if !self.has_space() {
                break;
            }
            if idx == 0 {
                self.write_kv_prefix(buf, active, label, theme);
            }
            put_truncated(buf, self.x + 10, self.y, val_w, &line, value_style);
            self.y += 1;
        }
    }
}

pub(super) fn render_details_pane(
    buf: &mut Buffer,
    area: Rect,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let Some(mut cur) = PaneCursor::new(area) else {
        return;
    };
    if state.list_message().is_some()
        || (state.mode() == Mode::New && state.launch_state().is_loading())
    {
        return;
    }
    match state.mode() {
        Mode::Cards => render_agent_details(buf, &mut cur, state, entries, theme),
        Mode::Worktrees => render_worktree_details(buf, &mut cur, state, entries, theme),
        Mode::Commands => render_command_details(buf, &mut cur, state, entries, theme),
        Mode::New => render_new_details(buf, &mut cur, state, entries, theme),
    }
}

fn render_agent_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let Some(entry) = entries.get(state.selected) else {
        return;
    };
    let Some(card) = state.card_by_id(&entry.id) else {
        return;
    };
    let kind_sec =
        (!card.kind.is_empty()).then(|| (card.kind.as_str(), theme.brand(&card.kind, false)));
    cur.title(buf, &card.label, kind_sec, theme);
    cur.text_line(buf, &card.status, theme.body());
    if card.pane.is_none() {
        cur.wrapped(buf, NO_PANE_DETAIL, theme.muted(), None);
    }
    if !card.description.is_empty() {
        cur.rule(buf, theme);
        cur.wrapped(buf, &card.description, theme.body(), None);
    }
    cur.rule(buf, theme);
    let mut where_parts = Vec::new();
    if !card.worktree.is_empty() {
        where_parts.push(format!("#{}", card.worktree));
    }
    if !card.branch.is_empty() {
        where_parts.push(format!("branch {}", card.branch));
    }
    if !where_parts.is_empty() {
        cur.kv_single(
            buf,
            false,
            "where",
            &where_parts.join(" · "),
            theme.body(),
            theme,
        );
    }
    if let Some(pr) = card.pr {
        cur.kv_single(buf, false, "pr", &format!("#{pr}"), theme.body(), theme);
    }
    if !card.name.is_empty() {
        cur.kv_single(buf, false, "pet", &card.name, theme.body(), theme);
    }
}

fn render_worktree_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let Some(entry) = entries.get(state.selected) else {
        return;
    };
    let group_key = entry.id.strip_prefix("group:").unwrap_or(&entry.id);
    let cards = state.worktree_cards(group_key);
    let meta_sec = (!entry.meta.is_empty()).then(|| (entry.meta.as_str(), theme.muted()));
    cur.title(buf, &entry.label, meta_sec, theme);
    if let Some(branch) = state
        .worktree_focus_card(group_key)
        .map(|c| c.branch.as_str())
        .filter(|b| !b.is_empty())
    {
        cur.text_line(buf, &format!("branch {branch}"), theme.body());
    }
    cur.rule(buf, theme);
    for (idx, card) in cards.into_iter().enumerate() {
        let mut segments = vec![StyledSeg::plain(&card.label, theme.body())];
        if !card.kind.is_empty() {
            segments.push(StyledSeg::plain(" · ", theme.muted()));
            segments.push(StyledSeg::plain(&card.kind, theme.brand(&card.kind, false)));
        }
        segments.push(StyledSeg::plain(" · ", theme.muted()));
        segments.push(StyledSeg::plain(&card.status, theme.muted()));
        cur.kv_segments(buf, false, (idx == 0).then_some("cards"), &segments, theme);
    }
}

fn render_command_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let Some(entry) = entries.get(state.selected) else {
        return;
    };
    let Some(action) = entry.action.as_ref() else {
        return;
    };
    cur.title(buf, &entry.label, None, theme);
    cur.rule(buf, theme);
    if entry.group == Some(CommandGroup::Target)
        && let Some(target) = state.target()
    {
        let mut segments = vec![StyledSeg::plain(&target.label, theme.body())];
        if !target.kind.is_empty() {
            segments.push(StyledSeg::plain(" · ", theme.muted()));
            segments.push(StyledSeg::plain(
                &target.kind,
                theme.brand(&target.kind, false),
            ));
        }
        cur.kv_segments(buf, false, Some("target"), &segments, theme);
        cur.kv_continuation(buf, &target.status, theme.body());
    }
    let then_text = match action.effect {
        Effect::Act => "closes the palette when it succeeds; a failure stays open and shows why",
        Effect::Show => {
            "leaves the palette and prints its output in this terminal; a key closes it"
        }
        Effect::Launch => "launches the agent in this terminal",
    };
    cur.kv_wrapped(buf, false, "then", then_text, theme.body(), theme);
}

fn render_new_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let Some(setup) = state.launch_setup() else {
        return;
    };
    let Some(selected) = state.selected_new_row(entries) else {
        return;
    };
    let profile = match &selected {
        SelectedNewRow::Recent { profile, .. } | SelectedNewRow::Profile(profile) => *profile,
    };
    let kind_sec = (!profile.kind.is_empty()).then(|| {
        let style = profile
            .brand_key()
            .map_or_else(|| theme.muted(), |key| theme.brand(key, false));
        (profile.kind.as_str(), style)
    });
    cur.title(buf, &profile.name, kind_sec, theme);
    if !profile.description.is_empty() {
        cur.wrapped(buf, &profile.description, theme.body(), Some(5));
    }
    cur.rule(buf, theme);

    match &selected {
        SelectedNewRow::Profile(profile) => {
            let display_model = profile.display_model(&setup.catalog);
            let (model_text, model_style) = if display_model.is_empty() {
                ("provider default", theme.muted())
            } else {
                (display_model.as_ref(), theme.body())
            };
            cur.kv_single(buf, false, "model", model_text, model_style, theme);

            let (effort_text, effort_style) = if profile.effort.is_empty() {
                ("provider default", theme.muted())
            } else {
                (profile.effort.as_str(), theme.body())
            };
            cur.kv_single(buf, false, "effort", effort_text, effort_style, theme);
        }
        SelectedNewRow::Recent { display, .. } => {
            let arrow_text;
            let mut model_segs = Vec::new();
            if display.model.is_empty() {
                model_segs.push(StyledSeg::plain("provider default", theme.muted()));
            } else {
                model_segs.push(StyledSeg::plain(&display.model, theme.body()));
                if display.switches_provider && !display.provider.is_empty() {
                    arrow_text = format!("→ {}", display.provider);
                    let arrow_style = display
                        .brand_key
                        .as_deref()
                        .map_or_else(|| theme.muted(), |key| theme.brand(key, false));
                    model_segs.push(StyledSeg::plain("  ", theme.muted()));
                    model_segs.push(StyledSeg::plain(&arrow_text, arrow_style));
                }
            }
            let model_mark = display
                .replaces_model
                .as_deref()
                .map(|old| format!("← {old}"));
            cur.kv_segments_with_mark(
                buf,
                false,
                "model",
                &model_segs,
                model_mark.as_deref(),
                theme,
            );

            let effort_segs = if display.effort.is_empty() {
                [StyledSeg::plain("provider default", theme.muted())]
            } else {
                [StyledSeg::plain(&display.effort, theme.body())]
            };
            let effort_mark = display
                .replaces_effort
                .as_deref()
                .map(|old| format!("← {old}"));
            cur.kv_segments_with_mark(
                buf,
                false,
                "effort",
                &effort_segs,
                effort_mark.as_deref(),
                theme,
            );
        }
    }

    if let Some(option) = state.default_place_option() {
        render_place_option_kv(buf, cur, false, &option, theme);
    } else {
        cur.kv_single(buf, false, "where", "none", theme.muted(), theme);
    }
    cur.kv_single(buf, false, "prompt", "none", theme.muted(), theme);

    if let SelectedNewRow::Recent { row, .. } = &selected {
        cur.rule(buf, theme);
        if row.pinned {
            let pin_rest = format!(" pinned · {}", setup.history.config_path);
            let segs = [
                StyledSeg::plain("★", theme.accent()),
                StyledSeg::plain(&pin_rest, theme.muted()),
            ];
            cur.segments_line(buf, &segs, theme);
        }
        if let Some(stats) = &row.stats {
            let noun = if stats.count == 1 {
                "launch"
            } else {
                "launches"
            };
            let counts = format!(
                "{} {noun} · {} palette, {} shell",
                stats.count, stats.by_origin.palette, stats.by_origin.shell
            );
            cur.text_line(buf, &counts, theme.muted());
            let last = format!(
                "last {}",
                rimz::theme::fmt::rel_age(stats.last_used, setup.now)
            );
            cur.text_line(buf, &last, theme.muted());
        } else {
            cur.text_line(buf, "no launches yet", theme.muted());
        }
    }
}

fn render_place_option_kv(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    active: bool,
    option: &PlaceOption,
    theme: &PaletteTheme,
) {
    if option.place == Place::New {
        cur.kv_single(
            buf,
            active,
            "where",
            "new worktree from trunk",
            theme.body(),
            theme,
        );
        return;
    }
    let segments = [
        StyledSeg::plain(&option.label, theme.body()),
        StyledSeg::plain("  ", theme.muted()),
        StyledSeg::plain(&option.detail, theme.muted()),
    ];
    cur.kv_segments(buf, active, Some("where"), &segments, theme);
}

pub(super) fn render_strip(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    if state.list_message().is_some()
        || (state.mode() == Mode::New && state.launch_state().is_loading())
    {
        return;
    }
    let Some(text) = strip_text(state, entries) else {
        return;
    };
    put_truncated(
        buf,
        x + 1,
        y,
        usize::from(width.saturating_sub(1)),
        &text,
        theme.muted(),
    );
}

fn strip_text(state: &PaletteState, entries: &[Entry]) -> Option<String> {
    match state.mode() {
        Mode::Cards => {
            let entry = entries.get(state.selected)?;
            let card = state.card_by_id(&entry.id)?;
            if card.pane.is_none() {
                return Some(NO_PANE_DETAIL.to_owned());
            }
            let mut parts = Vec::new();
            if card.kind.is_empty() {
                parts.push("process".to_owned());
                if !card.worktree.is_empty() {
                    parts.push(format!("#{}", card.worktree));
                }
                parts.push(card.status.clone());
            } else {
                if !card.worktree.is_empty() {
                    parts.push(format!("#{}", card.worktree));
                }
                if !card.branch.is_empty() {
                    parts.push(format!("branch {}", card.branch));
                }
                parts.push(card.status.clone());
            }
            Some(parts.join(" · "))
        }
        Mode::Worktrees => {
            let entry = entries.get(state.selected)?;
            let group_key = entry.id.strip_prefix("group:").unwrap_or(&entry.id);
            let first = state.worktree_focus_card(group_key)?;
            let mut parts = Vec::new();
            if !first.branch.is_empty() {
                parts.push(format!("branch {}", first.branch));
            }
            parts.push(first.label.clone());
            Some(parts.join(" · "))
        }
        Mode::Commands => {
            let entry = entries.get(state.selected)?;
            let action = entry.action.as_ref()?;
            let suffix = match action.effect {
                Effect::Act => "closes the palette when it succeeds",
                Effect::Show => "prints its output in this terminal",
                Effect::Launch => "launches the agent",
            };
            if entry.group == Some(CommandGroup::Target)
                && let Some(target) = state.target()
            {
                Some(format!("{} · {suffix}", target.label))
            } else {
                Some(suffix.to_owned())
            }
        }
        Mode::New => {
            let setup = state.launch_setup()?;
            let profile = state.selected_profile(entries)?;
            if !profile.description.is_empty() {
                return Some(profile.description.clone());
            }
            let display_model = profile.display_model(&setup.catalog);
            let parts: Vec<&str> = [
                profile.kind.as_str(),
                display_model.as_ref(),
                profile.effort.as_str(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
    }
}
