use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use super::{
    FrameView, PaletteTheme, StyledSeg, cut_to_width, put_str, put_styled_segments, put_truncated,
    split_wrap_tokens, wrap_lines, wrap_lines_capped,
};
use crate::cli::palette::Mode;
use crate::cli::palette::actions::{
    CardActionsState, CardPlace, ContinueStatus, TeamSeatLoadState,
};
use crate::cli::palette::launch::{ContinueSeatOutcome, SeatOutcomeKind};
use crate::cli::palette::model::{
    CommandGroup, ContinueOutcomeState, Effect, Entry, LaunchFailure, PaletteState, SelectedNewRow,
};
use crate::cli::palette::new_draft::{FormRow, FormTone, NewDraftView, PreviewWarningsView};
use crate::cli::palette::picker::PickerView;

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

    fn wrapped_head(&mut self, buf: &mut Buffer, text: &str, style: Style, ellipsis_style: Style) {
        let lines = wrap_lines(text, self.inner_w);
        self.wrapped_head_lines(buf, &lines, style, ellipsis_style);
    }

    fn wrapped_head_lines(
        &mut self,
        buf: &mut Buffer,
        lines: &[String],
        style: Style,
        ellipsis_style: Style,
    ) {
        let remaining = usize::from(self.bottom.saturating_sub(self.y));
        if remaining == 0 {
            return;
        }
        if lines.len() <= remaining {
            for line in lines {
                self.text_line(buf, line, style);
            }
            return;
        }
        for line in &lines[..remaining - 1] {
            self.text_line(buf, line, style);
        }
        let cut = cut_to_width(lines[remaining - 1].chars(), self.inner_w.saturating_sub(1));
        let segs = [
            StyledSeg::plain(cut.trim_end(), style),
            StyledSeg::plain("…", ellipsis_style),
        ];
        put_styled_segments(buf, self.x, self.y, self.inner_w, &segs, ellipsis_style);
        self.y += 1;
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

    fn kv_form_row(&mut self, buf: &mut Buffer, row: &FormRow, active: bool, theme: &PaletteTheme) {
        const MAX_FORM_VALUE_LINES: usize = 3;

        if !self.has_space() {
            return;
        }
        let segments: Vec<StyledSeg<'_>> = row
            .segments
            .iter()
            .map(|seg| StyledSeg::plain(&seg.text, form_tone_style(&seg.tone, theme)))
            .collect();
        let mark_style = if row.mark_faint {
            theme.faint()
        } else {
            theme.muted()
        };
        let label = row.label();
        let val_w = self.val_width();
        let left_w: usize = segments
            .iter()
            .map(|seg| UnicodeWidthStr::width(seg.text))
            .sum();

        if left_w <= val_w {
            self.write_kv_prefix(buf, active, label, theme);
            if let Some(mark) = row.mark.as_deref() {
                let mark_w = UnicodeWidthStr::width(mark);
                if left_w + 2 + mark_w <= val_w {
                    put_styled_segments(buf, self.x + 10, self.y, left_w, &segments, mark_style);
                    let mx = self.x + 10 + (val_w - mark_w) as u16;
                    put_str(buf, mx, self.y, mx + mark_w as u16, mark, mark_style);
                    self.y += 1;
                    return;
                }
            }
            put_styled_segments(buf, self.x + 10, self.y, val_w, &segments, mark_style);
            self.y += 1;
            return;
        }

        let wrapped =
            wrap_styled_segments_capped(&segments, val_w, MAX_FORM_VALUE_LINES, mark_style);
        for (idx, line) in wrapped.into_iter().enumerate() {
            if !self.has_space() {
                break;
            }
            if idx == 0 {
                self.write_kv_prefix(buf, active, label, theme);
            }
            let segs: Vec<StyledSeg<'_>> = line
                .iter()
                .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
                .collect();
            put_styled_segments(buf, self.x + 10, self.y, val_w, &segs, mark_style);
            self.y += 1;
        }
    }

    fn warning_item(&mut self, buf: &mut Buffer, text: &str, style: Style) {
        if !self.has_space() || self.inner_w <= 2 {
            return;
        }
        let body_w = self.inner_w - 2;
        let lines = wrap_lines(text, body_w);
        for (idx, line) in lines.into_iter().enumerate() {
            if !self.has_space() {
                break;
            }
            if idx == 0 {
                put_str(buf, self.x, self.y, self.x + 2, "⚠ ", style);
            }
            put_truncated(buf, self.x + 2, self.y, body_w, &line, style);
            self.y += 1;
        }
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
    view: &FrameView<'_>,
    theme: &PaletteTheme,
) {
    let Some(mut cur) = PaneCursor::new(area) else {
        return;
    };
    if let Some(actions) = state.card_actions() {
        render_card_actions_details(buf, &mut cur, actions, theme);
        return;
    }
    if let Some(outcome) = state.continue_outcome() {
        render_continue_outcome_details(buf, &mut cur, state, outcome, theme);
        return;
    }
    if state.prompt_history().is_some() {
        render_prompt_history_details(buf, &mut cur, state, theme);
        return;
    }
    if view.picker_view.is_none()
        && (view.list_message.is_some()
            || (state.mode() == Mode::New && state.launch_state().is_loading()))
    {
        return;
    }
    match state.mode() {
        Mode::Cards => render_agent_details(buf, &mut cur, state, view.entries, theme),
        Mode::Worktrees => render_worktree_details(buf, &mut cur, state, view.entries, theme),
        Mode::Commands => render_command_details(buf, &mut cur, state, view.entries, theme),
        Mode::New => render_new_details(
            buf,
            &mut cur,
            state,
            view.entries,
            view.new_draft,
            view.picker_view,
            theme,
        ),
    }
}

fn render_card_actions_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    actions: &CardActionsState,
    theme: &PaletteTheme,
) {
    let (title, body) = actions.details_title_and_body();
    cur.title(buf, &title, None, theme);
    cur.wrapped(buf, &body, theme.body(), None);
    cur.rule(buf, theme);

    let continue_ready = actions.selected == 1
        && matches!(actions.continue_status(), ContinueStatus::Available { .. });
    if continue_ready {
        render_action_seats(buf, cur, actions, true, theme);
        return;
    }

    match &actions.card.place {
        CardPlace::Worktree { name, .. } => {
            let segs = [
                StyledSeg::plain(name, theme.body()),
                StyledSeg::plain("  worktree", theme.muted()),
            ];
            cur.kv_segments(buf, false, Some("where"), &segs, theme);
        }
        CardPlace::RoomCheckout { name, .. } => {
            let segs = [
                StyledSeg::plain(name, theme.body()),
                StyledSeg::plain("  room checkout", theme.muted()),
            ];
            cur.kv_segments(buf, false, Some("where"), &segs, theme);
        }
        CardPlace::OtherCheckout { path } => {
            let display = rimz::theme::fmt::home_relative(&path.display().to_string());
            cur.kv_single(buf, false, "where", &display, theme.body(), theme);
        }
        CardPlace::Unknown => {
            cur.kv_single(buf, false, "where", "not published", theme.muted(), theme);
        }
    }

    if let Some(cohort) = actions.card.cohort.as_ref() {
        cur.kv_single(
            buf,
            false,
            "team",
            &cohort.instance_label(),
            theme.body(),
            theme,
        );
        render_action_seats(buf, cur, actions, false, theme);
    } else {
        cur.kv_single(buf, false, "team", "none", theme.muted(), theme);
    }
}

fn render_continue_outcome_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    outcome: &ContinueOutcomeState,
    theme: &PaletteTheme,
) {
    let Some(seat) = outcome.selected_seat() else {
        return;
    };
    let published = state.published_seat_card(&seat.team, &seat.role, &seat.lane);
    let title = format!("@{}", seat.role);
    let kind_sec = published
        .filter(|card| !card.kind.is_empty())
        .map(|card| (card.kind.as_str(), theme.brand(&card.kind, false)));
    cur.title(buf, &title, kind_sec, theme);
    let (subtitle, subtitle_style, body) = match &seat.kind {
        SeatOutcomeKind::StartedFresh { reason } => (
            "started fresh just now · background tab".to_owned(),
            theme.body(),
            format!(
                "Its earlier session could not be resumed: {}. It starts with no memory of the earlier work.",
                reason.detail
            ),
        ),
        SeatOutcomeKind::Resumed => (
            "resumed just now · background tab".to_owned(),
            theme.body(),
            "Resumed its saved session in a background tab.".to_owned(),
        ),
        SeatOutcomeKind::WasLive => {
            let sub = match published.filter(|card| !card.status.is_empty()) {
                Some(card) => format!("was live · {}", card.status),
                None => "was live".to_owned(),
            };
            (
                sub,
                theme.body(),
                "This seat was already live and was left as it is.".to_owned(),
            )
        }
        SeatOutcomeKind::NotReopened { reason } => (
            "not reopened".to_owned(),
            theme.muted(),
            reason.detail.clone(),
        ),
    };
    cur.text_line(buf, &subtitle, subtitle_style);
    cur.rule(buf, theme);
    cur.wrapped(buf, &body, theme.body(), None);
    if let Some(card) = published {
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
        let team_val = format!("{} · {}", seat.team, seat.role);
        cur.kv_single(buf, false, "team", &team_val, theme.body(), theme);
    }
    if let Some(failure) = state.launch_failure() {
        render_launch_failure_block(buf, cur, failure, theme);
    }
}

fn continue_seat_strip(seat: &ContinueSeatOutcome) -> String {
    match &seat.kind {
        SeatOutcomeKind::StartedFresh { reason } => {
            format!("@{} · started fresh: {}", seat.role, reason.short)
        }
        SeatOutcomeKind::Resumed => format!("@{} · resumed", seat.role),
        SeatOutcomeKind::WasLive => format!("@{} · was live", seat.role),
        SeatOutcomeKind::NotReopened { reason } => {
            format!("@{} · not reopened: {}", seat.role, reason.short)
        }
    }
}

fn render_action_seats(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    actions: &CardActionsState,
    mark_reopens: bool,
    theme: &PaletteTheme,
) {
    match &actions.team_load {
        TeamSeatLoadState::NotNeeded => {}
        TeamSeatLoadState::Loading { .. } => {
            cur.kv_single(buf, false, "seats", "checking seats…", theme.muted(), theme);
        }
        TeamSeatLoadState::NotDefined => {
            cur.kv_single(
                buf,
                false,
                "seats",
                "team not defined",
                theme.muted(),
                theme,
            );
        }
        TeamSeatLoadState::Failed(_) => {
            cur.kv_single(buf, false, "seats", "unavailable", theme.muted(), theme);
        }
        TeamSeatLoadState::Loaded(_) => {
            let Some(seats) = actions.seat_statuses() else {
                return;
            };
            let pad_w = seats
                .iter()
                .map(|seat| UnicodeWidthStr::width(seat.name.as_str()))
                .max()
                .unwrap_or(0)
                .min(18);
            for (idx, seat) in seats.iter().enumerate() {
                let label = (idx == 0).then_some("seats");
                let name_w = UnicodeWidthStr::width(seat.name.as_str());
                let gap = " ".repeat(pad_w.saturating_sub(name_w) + 2);
                let status = if seat.live {
                    "live"
                } else if mark_reopens {
                    "closed · reopens"
                } else {
                    "closed"
                };
                let segs = [
                    StyledSeg::plain(&seat.name, theme.body()),
                    StyledSeg::plain(&gap, theme.body()),
                    StyledSeg::plain(status, theme.muted()),
                ];
                cur.kv_segments(buf, false, label, &segs, theme);
            }
        }
    }
}

fn prompt_history_summary(
    entry: &rimz::prompt_history::PromptEntry,
    now: jiff::Timestamp,
) -> String {
    let line_count = entry.text.split('\n').count();
    format!(
        "→ {} · {} · {}",
        entry.to,
        rimz::theme::fmt::rel_age(entry.at, now),
        crate::cli::palette::prompt_editor::line_count_label(line_count),
    )
}

fn render_prompt_history_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    theme: &PaletteTheme,
) {
    let Some(setup) = state.launch_setup() else {
        return;
    };
    let Some(entry) = state.selected_prompt_history_entry() else {
        return;
    };
    let header = prompt_history_summary(entry, setup.now());
    cur.text_line(buf, &header, theme.muted());
    cur.rule(buf, theme);
    if cur.y >= cur.bottom {
        return;
    }
    let mut visual_lines = Vec::new();
    for paragraph in entry.text.split('\n') {
        if paragraph.is_empty() {
            visual_lines.push(String::new());
        } else {
            visual_lines.extend(wrap_lines(paragraph, cur.inner_w));
        }
    }
    cur.wrapped_head_lines(buf, &visual_lines, theme.body(), theme.muted());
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
    if let Some(failure) = state.launch_failure() {
        render_launch_failure_block(buf, cur, failure, theme);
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
        Effect::Launch => return,
    };
    cur.kv_wrapped(buf, false, "then", then_text, theme.body(), theme);
}

fn render_new_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    new_draft: Option<&NewDraftView>,
    picker_view: Option<&PickerView>,
    theme: &PaletteTheme,
) {
    let Some(setup) = state.launch_setup() else {
        return;
    };
    let Some(selected) = state.selected_new_row(entries) else {
        return;
    };
    let failure = state.launch_failure();
    match &selected {
        SelectedNewRow::Team(team) => {
            cur.title(buf, &team.name, Some(("team", theme.muted())), theme);
            if failure.is_none()
                && let Some(source) = team.source.as_deref()
            {
                cur.text_line(buf, source, theme.muted());
            }
        }
        SelectedNewRow::Recent { profile, .. } | SelectedNewRow::Profile(profile) => {
            let kind_sec = new_draft
                .and_then(|draft| draft.summary.title_provider())
                .or_else(|| {
                    (!profile.kind.is_empty())
                        .then_some((profile.kind.as_str(), profile.brand_key()))
                })
                .map(|(text, brand_key)| {
                    let style =
                        brand_key.map_or_else(|| theme.muted(), |key| theme.brand(key, false));
                    (text, style)
                });
            cur.title(buf, &profile.name, kind_sec, theme);
            if failure.is_none() && !profile.description.is_empty() {
                cur.wrapped(buf, &profile.description, theme.body(), Some(5));
            }
        }
    }
    cur.rule(buf, theme);

    let active_field = state.active_form_field();
    if let Some(draft) = new_draft {
        for row in &draft.form.rows {
            let active = row.field.is_some() && row.field == active_field;
            cur.kv_form_row(buf, row, active, theme);
        }
    }

    if let Some(failure) = failure {
        render_launch_failure_block(buf, cur, failure, theme);
        return;
    }

    if let Some(picker) = picker_view {
        if !picker.details_extra.is_empty() {
            cur.rule(buf, theme);
            for line in &picker.details_extra {
                cur.wrapped(buf, line, theme.muted(), Some(2));
            }
        } else if let Some(draft) = new_draft {
            render_preview_warnings(buf, cur, &draft.warnings, theme);
            render_preview_error_detail(buf, cur, draft.preview_error_detail.as_deref(), theme);
        }
        return;
    }

    if let Some(draft) = new_draft {
        render_preview_warnings(buf, cur, &draft.warnings, theme);
        render_preview_error_detail(buf, cur, draft.preview_error_detail.as_deref(), theme);
    }

    if let SelectedNewRow::Team(team) = &selected {
        let live_count = state.live_team_count(&team.name);
        if live_count > 0 {
            cur.rule(buf, theme);
            let lanes = state.live_team_lanes(&team.name);
            let line = if lanes.is_empty() {
                format!("{live_count} live")
            } else {
                let tags = lanes
                    .iter()
                    .map(|lane| format!("#{lane}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{live_count} live: {tags}")
            };
            cur.wrapped(buf, &line, theme.muted(), None);
        }
    }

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
                rimz::theme::fmt::rel_age(stats.last_used, setup.now())
            );
            cur.text_line(buf, &last, theme.muted());
        } else {
            cur.text_line(buf, "no launches yet", theme.muted());
        }
    }
}

fn render_launch_failure_block(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    failure: &LaunchFailure,
    theme: &PaletteTheme,
) {
    cur.rule(buf, theme);
    let header = match failure.exit_code {
        Some(code) => format!("LAUNCH FAILED · exit {code}"),
        None => "LAUNCH FAILED".to_owned(),
    };
    cur.text_line(buf, &header, theme.alarm_header());
    cur.wrapped_head(buf, &failure.detail, theme.body(), theme.muted());
}

fn render_preview_error_detail(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    detail: Option<&str>,
    theme: &PaletteTheme,
) {
    let Some(detail) = detail else {
        return;
    };
    cur.rule(buf, theme);
    cur.text_line(buf, "PREVIEW FAILED", theme.warn_header());
    cur.wrapped_head(buf, detail, theme.body(), theme.muted());
}

fn render_preview_warnings(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    warnings: &PreviewWarningsView,
    theme: &PaletteTheme,
) {
    if warnings.is_empty() {
        return;
    }
    cur.rule(buf, theme);
    let warn_style = if warnings.faint {
        theme.faint()
    } else {
        theme.warn()
    };
    let overflow_style = if warnings.faint {
        theme.faint()
    } else {
        theme.muted()
    };
    for line in &warnings.lines {
        cur.warning_item(buf, line, warn_style);
    }
    if warnings.overflow_count > 0 {
        let more = format!("+{} more in the plan · ^o", warnings.overflow_count);
        cur.text_line(buf, &more, overflow_style);
    }
}

fn form_tone_style(tone: &FormTone, theme: &PaletteTheme) -> Style {
    match tone {
        FormTone::Body => theme.body(),
        FormTone::Muted => theme.muted(),
        FormTone::Faint => theme.faint(),
        FormTone::Accent => theme.accent(),
        FormTone::Warn => theme.warn(),
        FormTone::Alarm => theme.alarm(),
        FormTone::Brand(kind) => theme.brand(kind, false),
    }
}

fn push_styled_run(line: &mut Vec<(String, Style)>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some((prev, prev_style)) = line.last_mut()
        && *prev_style == style
    {
        prev.push_str(text);
    } else {
        line.push((text.to_owned(), style));
    }
}

fn wrap_styled_segments_capped(
    segments: &[StyledSeg<'_>],
    max_width: usize,
    max_lines: usize,
    ellipsis_style: Style,
) -> Vec<Vec<(String, Style)>> {
    if max_width == 0 || max_lines == 0 {
        return Vec::new();
    }
    let mut lines: Vec<Vec<(String, Style)>> = Vec::new();
    let mut current: Vec<(String, Style)> = Vec::new();
    let mut current_w = 0usize;
    let mut pending_gap: Option<(String, Style)> = None;

    let push_word = |lines: &mut Vec<Vec<(String, Style)>>,
                     current: &mut Vec<(String, Style)>,
                     current_w: &mut usize,
                     pending_gap: &mut Option<(String, Style)>,
                     word: &str,
                     style: Style| {
        let word_w = UnicodeWidthStr::width(word);
        let gap_w = if *current_w == 0 {
            0
        } else {
            pending_gap
                .as_ref()
                .map_or(0, |(gap, _)| UnicodeWidthStr::width(gap.as_str()))
        };
        if *current_w > 0 && *current_w + gap_w + word_w <= max_width {
            if let Some((gap, gap_style)) = pending_gap.take() {
                push_styled_run(current, &gap, gap_style);
                *current_w += gap_w;
            }
            push_styled_run(current, word, style);
            *current_w += word_w;
            return;
        }
        if *current_w > 0 {
            lines.push(std::mem::take(current));
            *current_w = 0;
        }
        *pending_gap = None;
        if word_w <= max_width {
            push_styled_run(current, word, style);
            *current_w = word_w;
            return;
        }
        let mut chunk = String::new();
        for ch in word.chars() {
            let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if *current_w + w > max_width && (!current.is_empty() || !chunk.is_empty()) {
                if !chunk.is_empty() {
                    push_styled_run(current, &chunk, style);
                    chunk.clear();
                }
                lines.push(std::mem::take(current));
                *current_w = 0;
            }
            chunk.push(ch);
            *current_w += w;
        }
        if !chunk.is_empty() {
            push_styled_run(current, &chunk, style);
        }
    };

    let push_gap =
        |gap: &str, style: Style, current_w: usize, pending_gap: &mut Option<(String, Style)>| {
            if current_w == 0 || gap.is_empty() {
                return;
            }
            match pending_gap {
                Some((existing, _)) => existing.push_str(gap),
                None => *pending_gap = Some((gap.to_owned(), style)),
            }
        };

    for seg in segments {
        if seg.text.starts_with("→ ") {
            push_word(
                &mut lines,
                &mut current,
                &mut current_w,
                &mut pending_gap,
                seg.text,
                seg.style,
            );
            continue;
        }
        for (para_idx, paragraph) in seg.text.split('\n').enumerate() {
            if para_idx > 0 {
                lines.push(std::mem::take(&mut current));
                current_w = 0;
                pending_gap = None;
            }
            let base = paragraph.as_ptr() as usize;
            let mut pos = 0usize;
            for token in split_wrap_tokens(paragraph) {
                let start = token.as_ptr() as usize - base;
                push_gap(
                    &paragraph[pos..start],
                    seg.style,
                    current_w,
                    &mut pending_gap,
                );
                if UnicodeWidthStr::width(token) <= max_width
                    || !token.chars().any(char::is_whitespace)
                {
                    push_word(
                        &mut lines,
                        &mut current,
                        &mut current_w,
                        &mut pending_gap,
                        token,
                        seg.style,
                    );
                } else {
                    for (word_idx, word) in token.split_whitespace().enumerate() {
                        if word_idx > 0 {
                            push_gap(" ", seg.style, current_w, &mut pending_gap);
                        }
                        push_word(
                            &mut lines,
                            &mut current,
                            &mut current_w,
                            &mut pending_gap,
                            word,
                            seg.style,
                        );
                    }
                }
                pos = start + token.len();
            }
            push_gap(&paragraph[pos..], seg.style, current_w, &mut pending_gap);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }

    if lines.len() <= max_lines {
        return lines;
    }
    lines.truncate(max_lines);
    if let Some(last) = lines.last_mut() {
        let budget = max_width.saturating_sub(1);
        let mut used = 0usize;
        let mut clipped: Vec<(String, Style)> = Vec::new();
        for (text, style) in std::mem::take(last) {
            let w = UnicodeWidthStr::width(text.as_str());
            if used + w <= budget {
                clipped.push((text, style));
                used += w;
            } else {
                let rem = budget.saturating_sub(used);
                let cut = cut_to_width(text.chars(), rem);
                if !cut.is_empty() {
                    clipped.push((cut, style));
                }
                break;
            }
        }
        while let Some((text, _)) = clipped.last_mut() {
            let trimmed = text.trim_end();
            if trimmed.is_empty() {
                clipped.pop();
            } else {
                if trimmed.len() != text.len() {
                    *text = trimmed.to_owned();
                }
                break;
            }
        }
        clipped.push(("…".to_owned(), ellipsis_style));
        *last = clipped;
    }
    lines
}

pub(super) fn render_strip(
    buf: &mut Buffer,
    area: Rect,
    state: &PaletteState,
    view: &FrameView<'_>,
    theme: &PaletteTheme,
) {
    if let Some(actions) = state.card_actions() {
        put_truncated(
            buf,
            area.x + 1,
            area.y,
            usize::from(area.width.saturating_sub(1)),
            &actions.strip_text(),
            theme.muted(),
        );
        return;
    }
    if let Some(outcome) = state.continue_outcome() {
        if let Some(seat) = outcome.selected_seat() {
            let text = continue_seat_strip(seat);
            put_truncated(
                buf,
                area.x + 1,
                area.y,
                usize::from(area.width.saturating_sub(1)),
                &text,
                theme.muted(),
            );
        }
        return;
    }
    if state.prompt_history().is_some() {
        if let Some(entry) = state.selected_prompt_history_entry()
            && let Some(setup) = state.launch_setup()
        {
            let summary = prompt_history_summary(entry, setup.now());
            put_truncated(
                buf,
                area.x + 1,
                area.y,
                usize::from(area.width.saturating_sub(1)),
                &summary,
                theme.muted(),
            );
        }
        return;
    }
    if view.picker_view.is_none()
        && (view.list_message.is_some()
            || (state.mode() == Mode::New && state.launch_state().is_loading()))
    {
        return;
    }
    if state.mode() == Mode::New
        && let Some(warning) = view
            .new_draft
            .and_then(|draft| draft.strip_warning.as_ref())
    {
        let warn_style = if warning.faint {
            theme.faint()
        } else {
            theme.warn()
        };
        let extra_style = if warning.faint {
            theme.faint()
        } else {
            theme.muted()
        };
        let max_w = usize::from(area.width.saturating_sub(1));
        let line = format!("⚠ {}", warning.text);
        if warning.extra == 0 {
            put_truncated(buf, area.x + 1, area.y, max_w, &line, warn_style);
        } else {
            let suffix = format!("  +{}", warning.extra);
            let suffix_w = UnicodeWidthStr::width(suffix.as_str());
            if suffix_w >= max_w {
                put_truncated(buf, area.x + 1, area.y, max_w, &line, warn_style);
            } else {
                let text_budget = max_w - suffix_w;
                let fitted = if UnicodeWidthStr::width(line.as_str()) <= text_budget {
                    line
                } else {
                    let mut cut = cut_to_width(line.chars(), text_budget.saturating_sub(1));
                    while cut.ends_with(' ') {
                        cut.pop();
                    }
                    cut.push('…');
                    cut
                };
                let segs = [
                    StyledSeg::plain(&fitted, warn_style),
                    StyledSeg::plain(&suffix, extra_style),
                ];
                put_styled_segments(buf, area.x + 1, area.y, max_w, &segs, extra_style);
            }
        }
        return;
    }
    let Some(text) = strip_text(state, view.entries, view.new_draft) else {
        return;
    };
    put_truncated(
        buf,
        area.x + 1,
        area.y,
        usize::from(area.width.saturating_sub(1)),
        &text,
        theme.muted(),
    );
}

fn strip_text(
    state: &PaletteState,
    entries: &[Entry],
    new_draft: Option<&NewDraftView>,
) -> Option<String> {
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
                Effect::Launch => return None,
            };
            if entry.group == Some(CommandGroup::Target)
                && let Some(target) = state.target()
            {
                Some(format!("{} · {suffix}", target.label))
            } else {
                Some(suffix.to_owned())
            }
        }
        Mode::New => new_draft.map(|draft| draft.strip.clone()),
    }
}
