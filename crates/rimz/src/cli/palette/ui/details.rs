use jiff::Timestamp;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use rimz::address::closed::{ClosedBlock, ClosedClock};
use rimz::config::quick::{CurrentValue, QuickSetting};
use rimz::config::{AnimationRole, GlyphRole};
use rimz::store::snapshot::{
    NeedsYouAsk, ProcessState, SidebarWorktreeKind, WorktreeCi, WorktreeMarker, WorktreePrQueue,
    WorktreePrState,
};
use unicode_width::UnicodeWidthStr;

use super::{
    FrameView, PaletteTheme, StyledSeg, cut_to_width, put_str, put_styled_segments, put_truncated,
    split_wrap_tokens, wrap_lines, wrap_lines_capped,
};
use crate::cli::catalog::Domain;
use crate::cli::palette::Mode;
use crate::cli::palette::actions::{
    ActionTarget, CardActionsState, CardPlace, ContinueStatus, TargetActionKind, TeamSeatLoadState,
};
use crate::cli::palette::command_form::{
    CommandFormFieldId, CommandFormRow, CommandFormView, ParsedCommandLine,
};
use crate::cli::palette::commands::{CommandRowKind, run_kind_details_then, run_kind_strip_then};
use crate::cli::palette::keys::{KeyGroup, KeyRowData, KeyRowKind};
use crate::cli::palette::launch::{
    ContinuePlan, ContinueSeatOutcome, PendingLaunch, SeatOutcomeKind, root_checkout_name,
};
use crate::cli::palette::model::{
    Candidate, ClosedMute, ClosedRow, ContinueOutcomeState, Entry, KeysAttempt, LaunchFailure,
    PaletteState, PendingKeysState, RoomGroup, RowAgeClock, RowStatusHead, SelectedNewRow,
    format_closed_age, format_closed_details_ago, format_details_ago, format_row_age,
};
use crate::cli::palette::mouse::{FormRowHit, FormRowTarget, FrameHits, StripHit};
use crate::cli::palette::new_draft::{
    DisplayRow, FormRow, FormSegment, FormTone, NewDraftView, PreviewWarningsView,
};
use crate::cli::palette::picker::PickerView;
use crate::cli::palette::settings::{
    SettingPickerView, SettingsState, details_in_use_display, details_now_display, setting_by_key,
    setting_undo_text, strip_in_use_display, strip_now_display,
};

struct PaneCursor {
    x: u16,
    y: u16,
    bottom: u16,
    inner_w: usize,
    label_w: usize,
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
            label_w: 7,
        })
    }

    fn set_label_width<'a>(&mut self, labels: impl IntoIterator<Item = &'a str>) {
        let max_cap = if self.inner_w < 35 { 9 } else { 12 };
        let longest = labels
            .into_iter()
            .map(UnicodeWidthStr::width)
            .max()
            .unwrap_or(0);
        self.label_w = longest.clamp(7, max_cap);
    }

    fn has_space(&self) -> bool {
        self.y < self.bottom
    }

    fn val_x(&self) -> u16 {
        self.x + 2 + self.label_w as u16 + 1
    }

    fn val_width(&self) -> usize {
        self.inner_w.saturating_sub(self.label_w + 3)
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

    fn indented_wrapped(
        &mut self,
        buf: &mut Buffer,
        text: &str,
        style: Style,
        max_lines: Option<usize>,
    ) {
        let width = self.inner_w.saturating_sub(2);
        if width == 0 {
            return;
        }
        let lines = match max_lines {
            Some(cap) => wrap_lines_capped(text, width, cap),
            None => wrap_lines(text, width),
        };
        for line in lines {
            if !self.has_space() {
                break;
            }
            put_truncated(buf, self.x + 2, self.y, width, &line, style);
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
        put_truncated(buf, self.x + 2, self.y, self.label_w, label, theme.muted());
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
        put_truncated(buf, self.val_x(), self.y, val_w, value, value_style);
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
        put_styled_segments(buf, self.val_x(), self.y, val_w, segments, theme.muted());
        self.y += 1;
    }

    fn kv_form_row(&mut self, buf: &mut Buffer, row: &FormRow, active: bool, theme: &PaletteTheme) {
        self.kv_styled_form_row(
            buf,
            row.label(),
            &row.segments,
            row.mark.as_deref(),
            row.mark_faint,
            matches!(row.display, Some(DisplayRow::Seats | DisplayRow::MoreSeats)),
            active,
            theme,
        );
    }

    fn kv_command_form_row(
        &mut self,
        buf: &mut Buffer,
        row: &CommandFormRow,
        active: bool,
        theme: &PaletteTheme,
    ) -> Option<u16> {
        self.kv_styled_form_row(
            buf,
            &row.label,
            &row.segments,
            row.mark.as_deref(),
            row.mark_faint,
            false,
            active,
            theme,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "renders one key-value form row with styled segments and optional right mark"
    )]
    fn kv_styled_form_row(
        &mut self,
        buf: &mut Buffer,
        label: &str,
        raw_segments: &[FormSegment],
        mark: Option<&str>,
        mark_faint: bool,
        keep_mark: bool,
        active: bool,
        theme: &PaletteTheme,
    ) -> Option<u16> {
        const MAX_FORM_VALUE_LINES: usize = 3;

        if !self.has_space() {
            return None;
        }
        let segments: Vec<StyledSeg<'_>> = raw_segments
            .iter()
            .map(|seg| StyledSeg::plain(&seg.text, form_tone_style(&seg.tone, theme)))
            .collect();
        let mark_style = if mark_faint {
            theme.faint()
        } else {
            theme.muted()
        };
        let val_x = self.val_x();
        let val_w = self.val_width();
        let mut left_w: usize = segments
            .iter()
            .map(|seg| UnicodeWidthStr::width(seg.text))
            .sum();
        if keep_mark && let Some(mark) = mark {
            left_w = left_w.min(val_w.saturating_sub(UnicodeWidthStr::width(mark) + 2));
        }

        if left_w <= val_w {
            self.write_kv_prefix(buf, active, label, theme);
            if let Some(mark) = mark {
                let mark_w = UnicodeWidthStr::width(mark);
                if left_w + 2 + mark_w <= val_w {
                    put_styled_segments(buf, val_x, self.y, left_w, &segments, mark_style);
                    let mx = val_x + (val_w - mark_w) as u16;
                    put_str(buf, mx, self.y, mx + mark_w as u16, mark, mark_style);
                    self.y += 1;
                    return Some(mx);
                }
            }
            put_styled_segments(buf, val_x, self.y, val_w, &segments, mark_style);
            self.y += 1;
            return None;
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
            put_styled_segments(buf, val_x, self.y, val_w, &segs, mark_style);
            self.y += 1;
        }
        None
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
        put_truncated(buf, self.val_x(), self.y, val_w, text, style);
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
            put_truncated(buf, self.val_x(), self.y, val_w, &line, value_style);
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
    hits: &mut FrameHits,
) {
    let Some(mut cur) = PaneCursor::new(area) else {
        return;
    };
    if let Some(actions) = state.card_actions() {
        render_card_actions_details(buf, &mut cur, state, actions, theme);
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
    if let Some(sp) = view.setting_picker {
        render_setting_details(buf, &mut cur, sp.setting, state.settings(), Some(sp), theme);
        return;
    }
    if view.picker_view.is_none()
        && view.command_picker.is_none()
        && view.setting_picker.is_none()
        && (view.list_message.is_some()
            || (state.mode() == Mode::New && state.launch_state().is_loading()))
    {
        return;
    }
    match state.mode() {
        Mode::Cards => render_agent_details(buf, &mut cur, state, view.entries, theme),
        Mode::Commands => render_command_details(
            buf,
            &mut cur,
            state,
            view.entries,
            view.command_parsed,
            view.command_form,
            theme,
            hits,
        ),
        Mode::New => render_new_details(
            buf,
            &mut cur,
            state,
            view.entries,
            view.new_draft,
            view.picker_view,
            theme,
            hits,
        ),
        Mode::Keys => render_keys_details(buf, &mut cur, state, view.entries, theme),
    }
}

fn render_card_actions_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    actions: &CardActionsState,
    theme: &PaletteTheme,
) {
    let Some(selected) = actions.selected_action() else {
        return;
    };
    cur.title(buf, &selected.details_title, None, theme);
    cur.wrapped(buf, &selected.details_body, theme.body(), None);
    if let Some(warn) = selected.details_warn {
        cur.warning_item(buf, warn, theme.warn());
    }
    cur.rule(buf, theme);

    let continue_ready = selected.kind == TargetActionKind::Continue
        && matches!(
            actions.continue_status(),
            Some(ContinueStatus::Available { .. })
        );
    if continue_ready {
        render_action_seats(buf, cur, actions, true, theme);
        return;
    }

    if matches!(
        selected.kind,
        TargetActionKind::NewAgentHere | TargetActionKind::Continue
    ) {
        match actions.target.place() {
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
            CardPlace::OtherCheckout { display, .. } => {
                cur.kv_single(buf, false, "where", display, theme.body(), theme);
            }
            CardPlace::Unknown => {
                cur.kv_single(buf, false, "where", "not published", theme.muted(), theme);
            }
        }

        if let Some(cohort) = actions.target.cohort() {
            cur.kv_single(
                buf,
                false,
                "team",
                &cohort.instance_label(),
                theme.body(),
                theme,
            );
            render_action_seats(buf, cur, actions, false, theme);
        } else if let Some(group) = actions.target.rowless_group() {
            if let Some(owned) = pr_kv_segments(Some(group), None, false, theme) {
                let segs: Vec<StyledSeg<'_>> = owned
                    .iter()
                    .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
                    .collect();
                cur.kv_segments(buf, false, Some("pr"), &segs, theme);
            }
            if let Some(ci) = group.ci {
                let (glyph, style) = theme.worktree_ci_glyph_and_style(ci);
                let text = format!("{glyph} {}", ci_word(ci));
                cur.kv_single(buf, false, "ci", &text, style, theme);
            }
        }
        return;
    }

    if let Some(card) = actions.target.card() {
        let status_owned = card_status_segments(card, state.now(), theme);
        let status_segs: Vec<StyledSeg<'_>> = status_owned
            .iter()
            .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
            .collect();
        cur.kv_segments(buf, false, Some("status"), &status_segs, theme);
        match card.status_head {
            RowStatusHead::Agent(AnimationRole::Failed | AnimationRole::Paused) => {
                if let Some(reason) = card.error_or_pause_reason.as_deref() {
                    cur.kv_continuation(buf, reason, theme.body());
                }
            }
            RowStatusHead::Agent(AnimationRole::Waiting) => {
                if let Some(ask) = card.ask_detail.as_deref() {
                    cur.kv_continuation(buf, ask, theme.body());
                }
            }
            _ => {}
        }
        render_card_kv_fields(buf, cur, card, None, state.now(), None, false, theme);
        return;
    }

    if let Some(row) = actions.target.closed_row() {
        let closed_ago = format_closed_details_ago(row.agent.closed, state.now());
        cur.kv_single(buf, false, "closed", &closed_ago, theme.body(), theme);
        if actions.target.cohort().is_some()
            && let Some(team) = row.agent.team.as_deref().filter(|s| !s.is_empty())
        {
            let team_val = match row.agent.role.as_deref().filter(|s| !s.is_empty()) {
                Some(role) => format!("{team} · {role}"),
                None => team.to_owned(),
            };
            cur.kv_single(buf, false, "team", &team_val, theme.body(), theme);
            render_action_seats(buf, cur, actions, false, theme);
        } else {
            if row.agent.blocked == Some(ClosedBlock::WorktreeGone)
                && let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty())
            {
                let wt_text = format!("#{wt}");
                let segs = [
                    StyledSeg::plain(&wt_text, theme.body()),
                    StyledSeg::plain(" (removed)", theme.muted()),
                ];
                cur.kv_segments(buf, false, Some("where"), &segs, theme);
            } else {
                let mut where_parts = Vec::new();
                if let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty()) {
                    where_parts.push(format!("#{wt}"));
                }
                if let Some(branch) = row.agent.branch.as_deref().filter(|s| !s.is_empty()) {
                    where_parts.push(format!("branch {branch}"));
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
                } else if let Some(display) = row.worktree_path_display.as_deref() {
                    cur.kv_single(buf, false, "where", display, theme.body(), theme);
                }
            }
            if let Some(parent) = row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
                cur.kv_single(buf, false, "parent", parent, theme.body(), theme);
            }
            if let Some(model) = row.agent.model.as_deref().filter(|s| !s.is_empty()) {
                let model_val = match row.agent.effort.as_deref().filter(|s| !s.is_empty()) {
                    Some(effort) => format!("{model} · {effort}"),
                    None => model.to_owned(),
                };
                cur.kv_single(buf, false, "model", &model_val, theme.body(), theme);
            }
            let session = row.short_session();
            if !session.is_empty() {
                cur.kv_single(buf, false, "session", &session, theme.body(), theme);
            }
        }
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
    let published = state.published_target_card(&seat.focus_target);
    let title = seat.display_handle();
    let kind_sec = published
        .filter(|card| !card.kind.is_empty())
        .map(|card| card.kind.as_str())
        .or_else(|| outcome.report.reopen_kind())
        .map(|kind| (kind, theme.brand(kind, false)));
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
        SeatOutcomeKind::Resumed if outcome.report.is_reopen_child() => (
            "reopened just now · parent's zone".to_owned(),
            theme.body(),
            "Reopened its saved session in its parent's zone.".to_owned(),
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
        let group = state.group_by_key(&card.group_key);
        let fallback_team = seat.team_and_role();
        if has_card_kv_fields(card, group, fallback_team, true) {
            cur.rule(buf, theme);
            render_card_kv_fields(
                buf,
                cur,
                card,
                group,
                state.now(),
                fallback_team,
                true,
                theme,
            );
        }
    }
    if let Some(failure) = state.launch_failure() {
        let heading = if outcome.report.is_reopen() {
            "REOPEN FAILED"
        } else {
            "LAUNCH FAILED"
        };
        render_launch_failure_block_with_heading(buf, cur, heading, failure, theme);
    }
}

fn continue_seat_strip(seat: &ContinueSeatOutcome) -> String {
    let handle = seat.display_handle();
    match &seat.kind {
        SeatOutcomeKind::StartedFresh { reason } => {
            format!("{handle} · started fresh: {}", reason.short)
        }
        SeatOutcomeKind::Resumed => format!("{handle} · resumed"),
        SeatOutcomeKind::WasLive => format!("{handle} · was live"),
        SeatOutcomeKind::NotReopened { reason } => {
            format!("{handle} · not reopened: {}", reason.short)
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

pub(super) fn status_word(head: RowStatusHead) -> &'static str {
    match head {
        RowStatusHead::Agent(AnimationRole::Waiting) => "waiting",
        RowStatusHead::Agent(AnimationRole::Failed) => "failed",
        RowStatusHead::Agent(AnimationRole::Paused) => "paused",
        RowStatusHead::Agent(AnimationRole::Success) => "done",
        RowStatusHead::Agent(AnimationRole::Working | AnimationRole::Thinking) => "working",
        RowStatusHead::Agent(AnimationRole::Compacting) => "compacting",
        RowStatusHead::Agent(AnimationRole::Sleeping) => "sleeping",
        RowStatusHead::Agent(_) => "idle",
        RowStatusHead::Process {
            state: ProcessState::Idle,
            ..
        } => "idle",
        RowStatusHead::Process {
            state: ProcessState::Busy,
            ..
        } => "busy",
        RowStatusHead::Process {
            state: ProcessState::Stuck,
            ..
        } => "stuck",
    }
}

fn ask_kind_label(ask: &NeedsYouAsk) -> String {
    match ask {
        NeedsYouAsk::Kind(kind) => kind.short_label().to_owned(),
        NeedsYouAsk::Delegated { child } => format!("via @{}", child.trim_start_matches('@')),
    }
}

fn ci_word(ci: WorktreeCi) -> &'static str {
    match ci {
        WorktreeCi::Pending => "running",
        WorktreeCi::Passing => "passing",
        WorktreeCi::Failing => "failing",
    }
}

fn pr_stack_badge(group: &RoomGroup, pr_number: u64, theme: &PaletteTheme) -> String {
    if group.pr_stack.is_empty() {
        return format!("#{pr_number}");
    }
    let arrow = theme.glyph(GlyphRole::WorktreePrStack);
    let mut out = String::new();
    for (idx, pr) in group.pr_stack.below.iter().enumerate() {
        if idx > 0 {
            out.push_str(arrow);
        }
        out.push_str(&format!("#{}", pr.number));
    }
    if !out.is_empty() {
        out.push_str(arrow);
    }
    out.push_str(&format!("#{pr_number}"));
    for level in &group.pr_stack.above {
        for (idx, pr) in level.iter().enumerate() {
            out.push_str(if idx == 0 { arrow } else { "," });
            out.push_str(&format!("#{}", pr.number));
        }
    }
    out
}

fn group_shows_pr(group: &RoomGroup) -> bool {
    !group.root_lane
        && !matches!(
            group.kind,
            SidebarWorktreeKind::Root | SidebarWorktreeKind::External
        )
}

fn pr_kv_segments(
    group: Option<&RoomGroup>,
    fallback_pr: Option<u64>,
    include_inline_ci: bool,
    theme: &PaletteTheme,
) -> Option<Vec<(String, Style)>> {
    let Some(group) = group else {
        let pr = fallback_pr?;
        return Some(vec![(format!("#{pr}"), theme.body())]);
    };
    if !group_shows_pr(group) {
        return None;
    }
    let pr_number = group.pr_number.or(fallback_pr)?;
    let mut segs = vec![(pr_stack_badge(group, pr_number, theme), theme.body())];
    if let Some(state) = group.pr_state {
        let (marker, word) = match state {
            WorktreePrState::Open => (WorktreeMarker::PrOpen, "open"),
            WorktreePrState::Merged => (WorktreeMarker::PrMerged, "merged"),
            WorktreePrState::Closed => (WorktreeMarker::PrClosed, "closed"),
        };
        let (glyph, style) = theme.worktree_marker_glyph_and_style(marker);
        segs.push((format!(" {glyph} {word}"), style));
    }
    if group.pr_state == Some(WorktreePrState::Open) {
        if group.pr_conflicting {
            let (glyph, style) = theme.worktree_marker_glyph_and_style(WorktreeMarker::PrConflict);
            segs.push((" · ".to_owned(), theme.muted()));
            segs.push((format!("{glyph} conflicts"), style));
        } else if let Some(queue) = group.pr_queue {
            let (marker, word) = match queue {
                WorktreePrQueue::Queued => (WorktreeMarker::PrQueued, "queued"),
                WorktreePrQueue::Dequeued => (WorktreeMarker::PrDequeued, "dequeued"),
            };
            let (glyph, style) = theme.worktree_marker_glyph_and_style(marker);
            segs.push((" · ".to_owned(), theme.muted()));
            segs.push((format!("{glyph} {word}"), style));
        }
        if include_inline_ci && let Some(ci) = group.ci {
            let (glyph, style) = theme.worktree_ci_glyph_and_style(ci);
            segs.push((" · ".to_owned(), theme.muted()));
            segs.push(("CI ".to_owned(), theme.muted()));
            segs.push((format!("{glyph} {}", ci_word(ci)), style));
        }
    }
    Some(segs)
}

fn card_status_segments(
    card: &Candidate,
    now: Timestamp,
    theme: &PaletteTheme,
) -> Vec<(String, Style)> {
    let (glyph, glyph_style) = theme.row_status_glyph_and_style(card.status_head, false);
    let mut segs = vec![
        (glyph.to_owned(), glyph_style),
        (format!(" {}", status_word(card.status_head)), theme.body()),
    ];
    match card.status_head {
        RowStatusHead::Agent(AnimationRole::Waiting) => {
            if let Some((age, observed)) = format_row_age(card.age_clock, now) {
                let style = if observed {
                    theme.body()
                } else {
                    theme.muted()
                };
                segs.push((format!(" {age}"), style));
            }
        }
        RowStatusHead::Agent(
            AnimationRole::Failed | AnimationRole::Paused | AnimationRole::Success,
        ) => {
            let ts = card.last_activity.or(match card.age_clock {
                RowAgeClock::Activity(ts) => Some(ts),
                _ => None,
            });
            if let Some(ts) = ts {
                segs.push((format!(" {}", format_details_ago(ts, now)), theme.muted()));
            }
        }
        RowStatusHead::Agent(AnimationRole::Idle) => {
            if let Some((age, _)) = format_row_age(card.age_clock, now) {
                segs.push((format!(" {age}"), theme.muted()));
            }
        }
        RowStatusHead::Agent(_) | RowStatusHead::Process { .. } => {}
    }
    if matches!(
        card.status_head,
        RowStatusHead::Agent(AnimationRole::Waiting)
    ) && let Some(ask) = card.ask_kind.as_ref()
    {
        segs.push((" · ".to_owned(), theme.muted()));
        segs.push((ask_kind_label(ask), theme.body()));
    }
    if card.unread {
        segs.push((" · ".to_owned(), theme.muted()));
        segs.push(("unread".to_owned(), theme.body()));
    }
    if card.hibernating {
        segs.push((" · ".to_owned(), theme.muted()));
        segs.push((
            format!("hibernating {}", theme.glyph(GlyphRole::CardHibernating)),
            theme.muted(),
        ));
    }
    segs
}

fn card_where_value(card: &Candidate) -> Option<String> {
    let mut where_parts = Vec::new();
    if !card.worktree.is_empty() {
        where_parts.push(format!("#{}", card.worktree));
    }
    if !card.branch.is_empty() {
        where_parts.push(format!("branch {}", card.branch));
    }
    (!where_parts.is_empty()).then(|| where_parts.join(" · "))
}

fn card_team_value(card: &Candidate, fallback_team: Option<(&str, &str)>) -> Option<String> {
    let team = card
        .team
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_team.map(|(team, _)| team))?;
    let role = card
        .role
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_team.map(|(_, role)| role));
    Some(match role {
        Some(role) => format!("{team} · {role}"),
        None => team.to_owned(),
    })
}

fn card_model_value(card: &Candidate) -> Option<String> {
    let model = card.model_display.as_deref().filter(|s| !s.is_empty())?;
    let mut parts = vec![model];
    if let Some(effort) = card.effort.as_deref().filter(|s| !s.is_empty()) {
        parts.push(effort);
    }
    if card.fast {
        parts.push("fast");
    }
    Some(parts.join(" · "))
}

fn has_card_kv_fields(
    card: &Candidate,
    group: Option<&RoomGroup>,
    fallback_team: Option<(&str, &str)>,
    full: bool,
) -> bool {
    if card_where_value(card).is_some()
        || card_team_value(card, fallback_team).is_some()
        || card_model_value(card).is_some()
    {
        return true;
    }
    if !full {
        return false;
    }
    let has_pr = match group {
        Some(g) => group_shows_pr(g) && g.pr_number.or(card.pr).is_some(),
        None => card.pr.is_some(),
    };
    let has_trunk_ci = group.is_some_and(|g| g.root_lane && g.ci.is_some());
    has_pr || has_trunk_ci || card.last_activity.is_some() || card.registered_at.is_some()
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders shared card key-value rows across Agents, Continue outcome, and ACTIONS panes"
)]
fn render_card_kv_fields(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    card: &Candidate,
    group: Option<&RoomGroup>,
    now: Timestamp,
    fallback_team: Option<(&str, &str)>,
    full: bool,
    theme: &PaletteTheme,
) {
    if let Some(where_val) = card_where_value(card) {
        cur.kv_single(buf, false, "where", &where_val, theme.body(), theme);
    }
    if full {
        if let Some(owned) = pr_kv_segments(group, card.pr, true, theme) {
            let segs: Vec<StyledSeg<'_>> = owned
                .iter()
                .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
                .collect();
            cur.kv_segments(buf, false, Some("pr"), &segs, theme);
        }
        if let Some(group) = group
            && group.root_lane
            && let Some(ci) = group.ci
        {
            let (glyph, style) = theme.worktree_ci_glyph_and_style(ci);
            let branch = if !group.branch.is_empty() {
                group.branch.as_str()
            } else if !card.branch.is_empty() {
                card.branch.as_str()
            } else {
                group.label.as_str()
            };
            let ci_text = format!("{glyph} {}", ci_word(ci));
            let on_text = format!(" on {branch}");
            let segs = [
                StyledSeg::plain(&ci_text, style),
                StyledSeg::plain(&on_text, theme.body()),
            ];
            cur.kv_segments(buf, false, Some("ci"), &segs, theme);
        }
    }
    if let Some(team_val) = card_team_value(card, fallback_team) {
        cur.kv_single(buf, false, "team", &team_val, theme.body(), theme);
    }
    if let Some(model_val) = card_model_value(card) {
        cur.kv_single(buf, false, "model", &model_val, theme.body(), theme);
    }
    if full {
        if let Some(ts) = card.last_activity {
            cur.kv_single(
                buf,
                false,
                "active",
                &format_details_ago(ts, now),
                theme.body(),
                theme,
            );
        }
        if let Some(ts) = card.registered_at {
            cur.kv_single(
                buf,
                false,
                "started",
                &format_details_ago(ts, now),
                theme.body(),
                theme,
            );
        }
    }
}

fn render_rowless_group_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    group: &RoomGroup,
    failure: Option<&LaunchFailure>,
    theme: &PaletteTheme,
) {
    let title = format!("#{}", group.label);
    cur.title(buf, &title, Some(("no agents", theme.muted())), theme);
    if !group.branch.is_empty() {
        cur.text_line(buf, &format!("branch {}", group.branch), theme.muted());
    }
    let pr_segs = pr_kv_segments(Some(group), None, false, theme);
    let has_kv = pr_segs.is_some() || group.ci.is_some() || group.team.is_some();
    if has_kv {
        cur.rule(buf, theme);
        if let Some(owned) = pr_segs {
            let segs: Vec<StyledSeg<'_>> = owned
                .iter()
                .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
                .collect();
            cur.kv_segments(buf, false, Some("pr"), &segs, theme);
        }
        if let Some(ci) = group.ci {
            let (glyph, style) = theme.worktree_ci_glyph_and_style(ci);
            let text = format!("{glyph} {}", ci_word(ci));
            cur.kv_single(buf, false, "ci", &text, style, theme);
        }
        if let Some(team) = group.team.as_deref().filter(|s| !s.is_empty()) {
            cur.kv_single(buf, false, "team", team, theme.body(), theme);
        }
    }
    cur.rule(buf, theme);
    let body = match &group.place {
        CardPlace::Worktree { name, .. } | CardPlace::RoomCheckout { name, .. } => format!(
            "⏎ opens New with where set to {name}. Nothing launches until you pick a profile and press ⏎."
        ),
        CardPlace::OtherCheckout { path, .. } => format!(
            "⏎ opens New with where set to {}. Nothing launches until you pick a profile and press ⏎.",
            root_checkout_name(path)
        ),
        CardPlace::Unknown => {
            "⏎ opens New so you can choose where to launch. Nothing launches until you pick a profile and press ⏎."
                .to_owned()
        }
    };
    cur.wrapped(buf, &body, theme.body(), None);
    if let Some(failure) = failure {
        render_launch_failure_block(buf, cur, failure, theme);
    }
}

fn render_closed_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    row: &ClosedRow,
    theme: &PaletteTheme,
) {
    let kind_text = row.agent.kind.as_str();
    let kind_sec = (!kind_text.is_empty()).then(|| (kind_text, theme.brand(kind_text, false)));
    let title = state.closed_display_label(row);
    cur.title(buf, &title, kind_sec, theme);

    let closed_ago = format_closed_details_ago(row.agent.closed, state.now());
    let reason_suffix = row
        .agent
        .end_reason
        .map(|reason| format!(" · {}", reason.closed_label()));
    let mut subtitle = vec![
        StyledSeg::plain("–", theme.faint()),
        StyledSeg::plain(" closed ", theme.muted()),
        StyledSeg::plain(&closed_ago, theme.muted()),
    ];
    if let Some(reason_suffix) = reason_suffix.as_deref() {
        subtitle.push(StyledSeg::plain(reason_suffix, theme.muted()));
    }
    let suffix = if let Some(team) = row.agent.team.as_deref().filter(|s| !s.is_empty()) {
        Some(format!(" · {team} seat"))
    } else {
        row.agent
            .parent
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|parent| format!(" · under {parent}"))
    };
    if let Some(suffix) = suffix.as_deref() {
        subtitle.push(StyledSeg::plain(suffix, theme.muted()));
    }
    cur.segments_line(buf, &subtitle, theme);

    if matches!(row.agent.closed, ClosedClock::Activity(_)) {
        cur.indented_wrapped(
            buf,
            "~ counts from its last activity; the exit time is not recorded",
            theme.muted(),
            None,
        );
    }

    if let Some(desc) = row.agent.description.as_deref().filter(|s| !s.is_empty()) {
        cur.rule(buf, theme);
        cur.wrapped(buf, desc, theme.body(), None);
    }

    cur.rule(buf, theme);
    if row.agent.blocked == Some(ClosedBlock::WorktreeGone)
        && let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty())
    {
        let wt_text = format!("#{wt}");
        let segs = [
            StyledSeg::plain(&wt_text, theme.body()),
            StyledSeg::plain(" (removed)", theme.muted()),
        ];
        cur.kv_segments(buf, false, Some("where"), &segs, theme);
    } else {
        let mut where_parts = Vec::new();
        if let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty()) {
            where_parts.push(format!("#{wt}"));
        }
        if let Some(branch) = row.agent.branch.as_deref().filter(|s| !s.is_empty()) {
            where_parts.push(format!("branch {branch}"));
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
        } else if let Some(display) = row.worktree_path_display.as_deref() {
            cur.kv_single(buf, false, "where", display, theme.body(), theme);
        }
    }

    if row.agent.blocked != Some(ClosedBlock::WorktreeGone)
        && let Some(group) = state.matched_group_for_closed(row)
        && let Some(owned) = pr_kv_segments(Some(group), None, true, theme)
    {
        let segs: Vec<StyledSeg<'_>> = owned
            .iter()
            .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
            .collect();
        cur.kv_segments(buf, false, Some("pr"), &segs, theme);
    }

    if let Some(team) = row.agent.team.as_deref().filter(|s| !s.is_empty()) {
        let team_val = match row.agent.role.as_deref().filter(|s| !s.is_empty()) {
            Some(role) => format!("{team} · {role}"),
            None => team.to_owned(),
        };
        cur.kv_single(buf, false, "team", &team_val, theme.body(), theme);
    }
    if let Some(parent) = row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
        cur.kv_single(buf, false, "parent", parent, theme.body(), theme);
    }
    if let Some(model) = row.agent.model.as_deref().filter(|s| !s.is_empty()) {
        let model_val = match row.agent.effort.as_deref().filter(|s| !s.is_empty()) {
            Some(effort) => format!("{model} · {effort}"),
            None => model.to_owned(),
        };
        cur.kv_single(buf, false, "model", &model_val, theme.body(), theme);
    }
    let session = row.short_session();
    if !session.is_empty() {
        cur.kv_single(buf, false, "session", &session, theme.body(), theme);
    }

    if let Some(failure) = state.launch_failure() {
        render_launch_failure_block_with_heading(buf, cur, "REOPEN FAILED", failure, theme);
        return;
    }

    cur.rule(buf, theme);
    match row.mute() {
        Some(mute) => {
            cur.wrapped(buf, &mute.details_body(row), theme.muted(), None);
        }
        None if row.is_child() => {
            let body = match row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
                Some(parent) => {
                    format!("⏎ reopens in {parent}'s subagent zone and focuses it.")
                }
                None => "⏎ reopens in its parent's subagent zone and focuses it.".to_owned(),
            };
            cur.wrapped(buf, &body, theme.body(), None);
        }
        None if let Some(clause) = row.solo_clause() => {
            cur.wrapped(
                buf,
                &format!(
                    "⏎ reopens its saved session as a solo agent ({clause}) in a new tab and takes you there."
                ),
                theme.body(),
                None,
            );
        }
        None => {
            cur.wrapped(
                buf,
                "⏎ reopens its saved session in a new tab and takes you there.",
                theme.body(),
                None,
            );
        }
    }
}

fn closed_strip_text(row: &ClosedRow, now: Timestamp) -> String {
    let age = format_closed_age(row.agent.closed, now);
    let closed_head = match row.agent.end_reason {
        Some(reason) => format!("– closed {age} · {}", reason.closed_label()),
        None => format!("– closed {age}"),
    };
    match row.mute() {
        Some(ClosedMute::WorktreeGone) => match row.agent.worktree.as_deref() {
            Some(wt) if !wt.is_empty() => format!("{closed_head} · its worktree {wt} is gone"),
            _ => format!("{closed_head} · its worktree is gone"),
        },
        Some(mute) => format!("{closed_head} · {}", mute.footer_hint()),
        None if row.is_child() => {
            let mut tail = Vec::new();
            if let Some(parent) = row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
                tail.push(format!("under {parent}"));
            }
            if let Some(reason) = row.agent.end_reason {
                tail.push(reason.closed_label().to_owned());
            }
            tail.push("reopens in its parent's zone".to_owned());
            format!("↳ {}", tail.join(" · "))
        }
        None if let Some(clause) = row.solo_clause() => {
            format!("{closed_head} · reopens solo: {clause}")
        }
        None => {
            let mut parts = vec![closed_head];
            if let Some(wt) = row.agent.worktree.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format!("#{wt}"));
            } else if let Some(branch) = row.agent.branch.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format!("branch {branch}"));
            }
            parts.push("reopens and takes you there".to_owned());
            parts.join(" · ")
        }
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
    if let Some(row) = state.closed_entry_row(entry) {
        render_closed_details(buf, cur, state, row, theme);
        return;
    }
    if let Some(group_key) = entry.rowless_group.as_deref() {
        let Some(group) = state.group_by_key(group_key) else {
            return;
        };
        render_rowless_group_details(buf, cur, group, state.launch_failure(), theme);
        return;
    }
    let Some(card) = state.card_by_id(&entry.id) else {
        return;
    };
    let kind_sec =
        (!card.kind.is_empty()).then(|| (card.kind.as_str(), theme.brand(&card.kind, false)));
    let title = state.card_display_label(card);
    cur.title(buf, &title, kind_sec, theme);
    let status_owned = card_status_segments(card, state.now(), theme);
    let status_segs: Vec<StyledSeg<'_>> = status_owned
        .iter()
        .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
        .collect();
    cur.segments_line(buf, &status_segs, theme);
    match card.status_head {
        RowStatusHead::Agent(AnimationRole::Waiting) => {
            if let Some(ask) = card.ask_detail.as_deref() {
                cur.indented_wrapped(buf, ask, theme.body(), Some(4));
            }
            if card.extra_asks > 0 {
                let noun = if card.extra_asks == 1 { "ask" } else { "asks" };
                cur.indented_wrapped(
                    buf,
                    &format!("+{} more {noun}", card.extra_asks),
                    theme.muted(),
                    Some(1),
                );
            }
            if matches!(card.age_clock, RowAgeClock::FallbackWait(_)) {
                cur.indented_wrapped(
                    buf,
                    "~ counts from its last activity; the ask time is not recorded",
                    theme.muted(),
                    None,
                );
            }
        }
        RowStatusHead::Agent(AnimationRole::Failed | AnimationRole::Paused) => {
            if let Some(reason) = card.error_or_pause_reason.as_deref() {
                cur.indented_wrapped(buf, reason, theme.body(), Some(4));
            }
        }
        _ => {}
    }
    if !card.description.is_empty() {
        cur.rule(buf, theme);
        cur.wrapped(buf, &card.description, theme.body(), None);
    }
    let group = state.group_by_key(&card.group_key);
    if has_card_kv_fields(card, group, None, true) {
        cur.rule(buf, theme);
        render_card_kv_fields(buf, cur, card, group, state.now(), None, true, theme);
    }
    if card.hibernating {
        cur.rule(buf, theme);
        cur.wrapped(buf, "⏎ wakes it in about a second", theme.body(), None);
    }
    if let Some(failure) = state.launch_failure() {
        render_launch_failure_block(buf, cur, failure, theme);
    }
}

fn render_setting_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    setting: &'static QuickSetting,
    settings: &SettingsState,
    picker: Option<&SettingPickerView>,
    theme: &PaletteTheme,
) {
    cur.title(
        buf,
        setting.label,
        Some((setting.key, theme.muted())),
        theme,
    );
    cur.wrapped(buf, setting.summary, theme.body(), None);
    cur.rule(buf, theme);
    let current = settings.value_of(setting.key);
    let now_text = details_now_display(setting, current);
    cur.kv_wrapped(buf, false, "now", &now_text, theme.body(), theme);
    if let CurrentValue::NotInEffect { ignored, .. } = current {
        let in_use = details_in_use_display(setting, ignored);
        cur.kv_wrapped(buf, false, "in use", &in_use, theme.body(), theme);
    }
    if setting.key == "theme.scheme"
        && let Some(sp) = picker
        && let Some(selected) = sp.selected_row()
    {
        cur.kv_wrapped(
            buf,
            false,
            "showing",
            &selected.value.display,
            theme.body(),
            theme,
        );
    }
    cur.rule(buf, theme);
    cur.kv_wrapped(
        buf,
        false,
        "then",
        setting.takes_effect,
        theme.body(),
        theme,
    );
    let undo = setting_undo_text(setting);
    cur.kv_wrapped(buf, false, "undo", &undo, theme.muted(), theme);
}

fn render_reload_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    theme: &PaletteTheme,
) {
    cur.title(buf, "reload", None, theme);
    cur.wrapped(
        buf,
        "Rebind open rooms to the saved keymap now.",
        theme.body(),
        None,
    );
    cur.rule(buf, theme);
    if let PendingKeysState::RecordMismatch {
        room_label,
        saved_label,
        attempt,
        ..
    } = state.pending_keys_state()
    {
        cur.kv_wrapped(buf, false, "room", &room_label, theme.body(), theme);
        let saved_display = if room_label == saved_label {
            format!("{saved_label} (keys differ)")
        } else {
            saved_label
        };
        cur.kv_wrapped(buf, false, "saved", &saved_display, theme.body(), theme);
        if let KeysAttempt::NotTaken {
            tried_at: Some(tried_at),
        } = attempt
        {
            let tried = format!("{}, not taken", format_details_ago(tried_at, state.now()));
            cur.kv_wrapped(buf, false, "tried", &tried, theme.body(), theme);
        }
    }
    cur.kv_wrapped(
        buf,
        false,
        "then",
        "rebinds every open room and closes the palette",
        theme.body(),
        theme,
    );
}

fn render_keys_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    theme: &PaletteTheme,
) {
    let Some(row) = entries
        .get(state.selected)
        .and_then(|entry| entry.key_row.as_deref())
    else {
        return;
    };
    if matches!(row.kind, KeyRowKind::ReloadRow) {
        render_reload_details(buf, cur, state, theme);
        return;
    }
    if matches!(row.kind, KeyRowKind::NativeRoomStyle) {
        if let Some(setting) = setting_by_key("room.style") {
            render_setting_details(buf, cur, setting, state.settings(), None, theme);
        }
        return;
    }
    cur.title(buf, &row.label, None, theme);
    let sub = format!("{} · {}", row.action_id, row.mode_label);
    cur.text_line(buf, &sub, theme.muted());
    cur.rule(buf, theme);
    if row.details_replaces.is_some() {
        cur.set_label_width(["replaces"]);
    }
    if !row.details_runs.is_empty() {
        cur.kv_wrapped(buf, false, "runs", &row.details_runs, theme.body(), theme);
    }
    if let Some(sidebar) = row.details_sidebar.as_deref() {
        cur.kv_wrapped(buf, false, "sidebar", sidebar, theme.body(), theme);
    }
    if let Some(replaces) = row.details_replaces {
        cur.kv_wrapped(buf, false, "replaces", replaces, theme.muted(), theme);
    }
    if !row.also.is_empty() {
        let also = row.also.join(", ");
        cur.kv_wrapped(buf, false, "also", &also, theme.muted(), theme);
    }
    if !row.origin.is_empty() {
        let origin = if state.is_pending_reload() && matches!(row.group, KeyGroup::Mode { .. }) {
            format!("{} · after reload", row.origin)
        } else {
            row.origin.clone()
        };
        cur.kv_wrapped(buf, false, "from", &origin, theme.muted(), theme);
    }
    if let KeyRowKind::CustomExcluded(class) = row.kind {
        cur.rule(buf, theme);
        cur.wrapped(buf, class.details_note(), theme.muted(), None);
    }
}

fn form_row_holds_target(
    entry: Option<&crate::cli::catalog::CatalogEntry>,
    form_row: &CommandFormRow,
    target: &ActionTarget,
) -> bool {
    let CommandFormFieldId::Arg(arg_id) = &form_row.id else {
        return false;
    };
    let is_target_arg = entry.is_some_and(|spec| {
        spec.args.iter().any(|arg| {
            arg.id == *arg_id && (arg.domain == Domain::AgentRef || arg.positional_index.is_some())
        })
    });
    if !is_target_arg || form_row.segments.len() != 1 || form_row.segments[0].tone != FormTone::Body
    {
        return false;
    }
    let val = form_row.segments[0].text.as_str();
    match target {
        ActionTarget::LiveCard { card, label } => {
            val == card.target || val == card.focus_target() || val == card.label || val == label
        }
        ActionTarget::Closed { row, label, .. } => {
            val == format!("@{}", row.agent.session)
                || val == label
                || val == row.agent.handle
                || val == row.display_handle()
        }
        ActionTarget::RowlessGroup(_) => false,
    }
}

fn render_merged_target_form_row(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    form_row: &CommandFormRow,
    target: &ActionTarget,
    now: Timestamp,
    active: bool,
    theme: &PaletteTheme,
) {
    let arg_val = form_row.segments[0].text.as_str();
    let val_w = cur.val_width();
    match target {
        ActionTarget::LiveCard { card, .. } => {
            let kind = card.kind.as_str();
            let fits_inline = !kind.is_empty()
                && UnicodeWidthStr::width(arg_val) + 3 + UnicodeWidthStr::width(kind) <= val_w;
            if fits_inline {
                let line1 = [
                    StyledSeg::plain(arg_val, theme.body()),
                    StyledSeg::plain(" · ", theme.muted()),
                    StyledSeg::plain(kind, theme.brand(kind, false)),
                ];
                cur.kv_segments(buf, active, Some(&form_row.label), &line1, theme);
            } else {
                cur.kv_command_form_row(buf, form_row, active, theme);
            }
            let status_owned = card_status_segments(card, now, theme);
            let mut status_segs: Vec<StyledSeg<'_>> = Vec::with_capacity(status_owned.len() + 2);
            if !fits_inline && !kind.is_empty() {
                status_segs.push(StyledSeg::plain(kind, theme.brand(kind, false)));
                status_segs.push(StyledSeg::plain(" · ", theme.muted()));
            }
            for (text, style) in &status_owned {
                status_segs.push(StyledSeg::plain(text.as_str(), *style));
            }
            cur.kv_segments(buf, false, None, &status_segs, theme);
            match card.status_head {
                RowStatusHead::Agent(AnimationRole::Failed | AnimationRole::Paused) => {
                    if let Some(reason) = card.error_or_pause_reason.as_deref() {
                        cur.kv_continuation(buf, reason, theme.body());
                    }
                }
                RowStatusHead::Agent(AnimationRole::Waiting) => {
                    if let Some(ask) = card.ask_detail.as_deref() {
                        cur.kv_continuation(buf, ask, theme.body());
                    }
                }
                _ => {}
            }
        }
        ActionTarget::Closed { row: closed, .. } => {
            let kind = closed.agent.kind.as_str();
            let fits_inline = !kind.is_empty()
                && UnicodeWidthStr::width(arg_val) + 3 + UnicodeWidthStr::width(kind) <= val_w;
            if fits_inline {
                let line1 = [
                    StyledSeg::plain(arg_val, theme.body()),
                    StyledSeg::plain(" · ", theme.muted()),
                    StyledSeg::plain(kind, theme.brand(kind, false)),
                ];
                cur.kv_segments(buf, active, Some(&form_row.label), &line1, theme);
            } else {
                cur.kv_command_form_row(buf, form_row, active, theme);
            }
            let closed_line = format!(
                "closed {}",
                format_closed_details_ago(closed.agent.closed, now)
            );
            if !fits_inline && !kind.is_empty() {
                let segs = [
                    StyledSeg::plain(kind, theme.brand(kind, false)),
                    StyledSeg::plain(" · ", theme.muted()),
                    StyledSeg::plain(&closed_line, theme.muted()),
                ];
                cur.kv_segments(buf, false, None, &segs, theme);
            } else {
                cur.kv_continuation(buf, &closed_line, theme.muted());
            }
        }
        ActionTarget::RowlessGroup(_) => {
            cur.kv_command_form_row(buf, form_row, active, theme);
        }
    }
}

fn setting_strip_effect(setting: &QuickSetting) -> &'static str {
    match setting.key {
        "theme.scheme" | "theme.style" | "theme.mode" => "sidebars in 2 s; this palette at once",
        _ => setting.takes_effect,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders command details with parsed line, form view, theme, and frame hit map"
)]
fn render_command_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    command_parsed: Option<&ParsedCommandLine>,
    command_form: Option<&CommandFormView>,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let Some(entry) = entries.get(state.selected) else {
        return;
    };
    let Some(row) = entry.command_row.as_deref() else {
        return;
    };

    if let CommandRowKind::Setting(setting) = row.kind {
        render_setting_details(buf, cur, setting, state.settings(), None, theme);
        return;
    }
    if matches!(row.kind, CommandRowKind::Reload) {
        render_reload_details(buf, cur, state, theme);
        return;
    }

    let title = row
        .entry
        .map(|spec| spec.path.join(" "))
        .unwrap_or_else(|| entry.label.clone());
    let suffix_sec = entry
        .command_muted_suffix
        .as_deref()
        .map(|suffix| (suffix, theme.muted()));
    cur.title(buf, &title, suffix_sec, theme);
    if entry.continue_launch.is_none() && !row.about.is_empty() {
        cur.wrapped(buf, &row.about, theme.body(), Some(4));
    }
    cur.rule(buf, theme);

    let command_target = matches!(row.kind, CommandRowKind::Target { .. })
        .then(|| state.command_target())
        .flatten();
    let mut merged_target = false;

    let allow_form_hits = !state.has_launch_takeover();
    if let Some(form) = command_form
        && !form.rows.is_empty()
    {
        cur.set_label_width(form.rows.iter().map(|form_row| form_row.label.as_str()));
        let active_id = state.command_field().map(|field| &field.field_id);
        for form_row in &form.rows {
            let active = active_id == Some(&form_row.id);
            let start_y = cur.y;
            let mark_start = if !merged_target
                && let Some(target) = command_target.as_ref()
                && form_row_holds_target(row.entry, form_row, target)
            {
                render_merged_target_form_row(
                    buf,
                    cur,
                    form_row,
                    target,
                    state.now(),
                    active,
                    theme,
                );
                merged_target = true;
                None
            } else {
                cur.kv_command_form_row(buf, form_row, active, theme)
            };
            if allow_form_hits && cur.y > start_y {
                let mut col_end = cur.x + cur.inner_w as u16;
                if matches!(form_row.id, CommandFormFieldId::MoreOptions)
                    && let Some(mx) = mark_start
                {
                    col_end = mx;
                }
                hits.form_rows.push(FormRowHit {
                    rows: start_y..cur.y,
                    columns: cur.x..col_end,
                    target: FormRowTarget::CommandField(form_row.id.clone()),
                });
            }
        }
        cur.rule(buf, theme);
    }

    if !merged_target && let Some(target) = command_target.as_ref() {
        match target {
            ActionTarget::LiveCard { card, label } => {
                let mut segments = vec![StyledSeg::plain(label, theme.body())];
                if !card.kind.is_empty() {
                    segments.push(StyledSeg::plain(" · ", theme.muted()));
                    segments.push(StyledSeg::plain(&card.kind, theme.brand(&card.kind, false)));
                }
                cur.kv_segments(buf, false, Some("target"), &segments, theme);
                let status_owned = card_status_segments(card, state.now(), theme);
                let status_segs: Vec<StyledSeg<'_>> = status_owned
                    .iter()
                    .map(|(text, style)| StyledSeg::plain(text.as_str(), *style))
                    .collect();
                cur.kv_segments(buf, false, None, &status_segs, theme);
                match card.status_head {
                    RowStatusHead::Agent(AnimationRole::Failed | AnimationRole::Paused) => {
                        if let Some(reason) = card.error_or_pause_reason.as_deref() {
                            cur.kv_continuation(buf, reason, theme.body());
                        }
                    }
                    RowStatusHead::Agent(AnimationRole::Waiting) => {
                        if let Some(ask) = card.ask_detail.as_deref() {
                            cur.kv_continuation(buf, ask, theme.body());
                        }
                    }
                    _ => {}
                }
            }
            ActionTarget::Closed {
                row: closed, label, ..
            } => {
                let display = closed.display_with_label(label);
                let kind_text = closed.agent.kind.as_str();
                let mut segments = vec![StyledSeg::plain(&display, theme.body())];
                if !kind_text.is_empty() {
                    segments.push(StyledSeg::plain(" · ", theme.muted()));
                    segments.push(StyledSeg::plain(kind_text, theme.brand(kind_text, false)));
                }
                cur.kv_segments(buf, false, Some("target"), &segments, theme);
                let closed_line = format!(
                    "closed {}",
                    format_closed_details_ago(closed.agent.closed, state.now())
                );
                cur.kv_continuation(buf, &closed_line, theme.muted());
            }
            ActionTarget::RowlessGroup(_) => {}
        }
    }

    if let CommandRowKind::Target {
        details_body,
        details_warn,
        ..
    } = &row.kind
        && !details_body.is_empty()
    {
        cur.kv_wrapped(buf, false, "then", details_body, theme.body(), theme);
        if let Some(warn) = details_warn {
            cur.warning_item(buf, warn, theme.warn());
        }
    } else if let Some(pending) = entry.continue_launch.as_deref() {
        let then_text = if pending
            .continue_plan()
            .is_some_and(ContinuePlan::is_reopen_child)
        {
            "reopens in its parent's subagent zone, focuses it and closes"
        } else if pending.continue_plan().is_some_and(ContinuePlan::is_reopen) {
            "reopens its saved session in a new tab and takes you there"
        } else {
            "resumes closed seats in background tabs, focuses the first reopened pane and closes"
        };
        cur.kv_wrapped(buf, false, "then", then_text, theme.body(), theme);
    } else {
        let run = command_parsed.map_or(row.run, |parsed| parsed.effective_run);
        cur.kv_wrapped(
            buf,
            false,
            "then",
            run_kind_details_then(run),
            theme.body(),
            theme,
        );
    }

    if let Some(hist) = &row.history_use {
        let noun = if hist.count == 1 { "time" } else { "times" };
        let used = format!(
            "{} {noun} · last {}",
            hist.count,
            format_details_ago(hist.last_used, state.now())
        );
        cur.kv_single(buf, false, "used", &used, theme.body(), theme);
    }

    if row.entry.is_some() {
        if let Some(primary) = row.chord.primary.as_deref() {
            if state.is_pending_reload() {
                let segs = [
                    StyledSeg::plain(primary, theme.faint()),
                    StyledSeg::plain(" after ↻ reload", theme.muted()),
                ];
                cur.kv_segments(buf, false, Some("key"), &segs, theme);
            } else {
                cur.kv_single(buf, false, "key", primary, theme.body(), theme);
            }
            if row.chord.all.len() > 1 {
                let also = row.chord.all[1..].join(", ");
                let also_style = if state.is_pending_reload() {
                    theme.faint()
                } else {
                    theme.muted()
                };
                cur.kv_single(buf, false, "also", &also, also_style, theme);
            }
        } else {
            cur.kv_single(buf, false, "key", "none bound", theme.muted(), theme);
        }
    }

    if let Some(failure) = state.launch_failure() {
        let heading = if entry
            .continue_launch
            .as_deref()
            .and_then(PendingLaunch::continue_plan)
            .is_some_and(ContinuePlan::is_reopen)
        {
            "REOPEN FAILED"
        } else {
            "LAUNCH FAILED"
        };
        render_launch_failure_block_with_heading(buf, cur, heading, failure, theme);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "renders New details pane with draft, picker, theme, and frame hit map"
)]
fn render_new_details(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    state: &PaletteState,
    entries: &[Entry],
    new_draft: Option<&NewDraftView>,
    picker_view: Option<&PickerView>,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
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
    let allow_form_hits = !state.has_launch_takeover();
    if let Some(draft) = new_draft {
        for row in &draft.form.rows {
            let active = row.field.is_some() && row.field == active_field;
            let start_y = cur.y;
            cur.kv_form_row(buf, row, active, theme);
            if allow_form_hits
                && cur.y > start_y
                && let Some(field) = row.field
                && field.is_available(&draft.summary)
            {
                hits.form_rows.push(FormRowHit {
                    rows: start_y..cur.y,
                    columns: cur.x..cur.x + cur.inner_w as u16,
                    target: FormRowTarget::NewField(field),
                });
            }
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
            render_preview_refused_detail(buf, cur, draft.preview_refused_detail(), theme);
            render_preview_error_detail(buf, cur, draft.preview_error_detail.as_deref(), theme);
        }
        return;
    }

    if let Some(draft) = new_draft {
        render_preview_warnings(buf, cur, &draft.warnings, theme);
        render_preview_refused_detail(buf, cur, draft.preview_refused_detail(), theme);
        render_preview_error_detail(buf, cur, draft.preview_error_detail.as_deref(), theme);
    }

    if let SelectedNewRow::Team(team) = &selected {
        if let Some(note) = state.partly_live_fresh_session_note(team, new_draft) {
            cur.rule(buf, theme);
            cur.wrapped(buf, &note, theme.muted(), None);
        }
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

    if let Some(row) = state.draft_history_row(new_draft)
        && (row.pinned || row.stats.is_some())
    {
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
        }
    }
}

fn render_launch_failure_block(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    failure: &LaunchFailure,
    theme: &PaletteTheme,
) {
    render_launch_failure_block_with_heading(buf, cur, "LAUNCH FAILED", failure, theme);
}

fn render_launch_failure_block_with_heading(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    label: &str,
    failure: &LaunchFailure,
    theme: &PaletteTheme,
) {
    cur.rule(buf, theme);
    let header = match failure.exit_code {
        Some(code) => format!("{label} · exit {code}"),
        None => label.to_owned(),
    };
    cur.text_line(buf, &header, theme.alarm_header());
    cur.wrapped_head(buf, &failure.detail, theme.body(), theme.muted());
}

fn render_preview_refused_detail(
    buf: &mut Buffer,
    cur: &mut PaneCursor,
    detail: Option<&str>,
    theme: &PaletteTheme,
) {
    let Some(detail) = detail else {
        return;
    };
    cur.rule(buf, theme);
    cur.text_line(buf, "REFUSED", theme.alarm_header());
    cur.wrapped_head(buf, detail, theme.body(), theme.muted());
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
    hits: &mut FrameHits,
) {
    if let Some(actions) = state.card_actions() {
        let Some(selected) = actions.selected_action() else {
            return;
        };
        let max_w = usize::from(area.width.saturating_sub(1));
        if let Some(warn) = selected.details_warn {
            let text = format!("⚠ {warn}");
            put_truncated(buf, area.x + 1, area.y, max_w, &text, theme.warn());
            return;
        }
        let text = if let Some(card) = actions.target.card() {
            if !card.agent {
                card_strip_text(
                    card,
                    state.group_by_key(&card.group_key),
                    state.now(),
                    theme,
                )
            } else if matches!(
                selected.kind,
                TargetActionKind::NewAgentHere | TargetActionKind::Continue
            ) {
                actions.cohort_strip_text()
            } else {
                let (glyph, _) = theme.row_status_glyph_and_style(card.status_head, false);
                let mut head = format!("{glyph} {}", status_word(card.status_head));
                if let Some((age, _)) = format_row_age(card.age_clock, state.now()) {
                    head.push(' ');
                    head.push_str(&age);
                }
                if selected.right.is_empty() {
                    head
                } else {
                    format!("{head} · {}", selected.right)
                }
            }
        } else if let Some(group) = actions.target.rowless_group() {
            if selected.kind == TargetActionKind::Continue {
                actions.cohort_strip_text()
            } else {
                rowless_group_strip(group)
            }
        } else if let Some(row) = actions.target.closed_row() {
            if matches!(
                selected.kind,
                TargetActionKind::NewAgentHere | TargetActionKind::Continue
            ) {
                actions.cohort_strip_text()
            } else if selected.kind == TargetActionKind::Reopen
                && row.mute().is_none()
                && let Some(cohort) = actions.target.cohort()
                && let Some(role) = row.agent.role.as_deref().filter(|s| !s.is_empty())
            {
                format!(
                    "{} · {role} closed {}",
                    cohort.instance_label(),
                    format_closed_age(row.agent.closed, state.now())
                )
            } else {
                let age = format_closed_age(row.agent.closed, state.now());
                if selected.right.is_empty() {
                    format!("– closed {age}")
                } else {
                    format!("– closed {age} · {}", selected.right)
                }
            }
        } else {
            return;
        };
        put_truncated(buf, area.x + 1, area.y, max_w, &text, theme.muted());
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
        && view.command_picker.is_none()
        && view.setting_picker.is_none()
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
    let max_w = usize::from(area.width.saturating_sub(1));
    let Some(text) = strip_text(state, view, theme, max_w) else {
        return;
    };
    put_truncated(buf, area.x + 1, area.y, max_w, &text, theme.muted());
    hits.strip = Some(StripHit {
        rect: area,
        opens_tab: text.starts_with('⇥'),
    });
}

fn rowless_group_strip(group: &RoomGroup) -> String {
    let mut parts = vec![format!("#{}", group.label)];
    if group_shows_pr(group)
        && let Some(pr) = group.pr_number
    {
        let pr_part = match group.pr_state {
            Some(WorktreePrState::Open) if group.pr_conflicting => format!("PR #{pr} conflicts"),
            Some(WorktreePrState::Open) if group.pr_queue == Some(WorktreePrQueue::Dequeued) => {
                format!("PR #{pr} dequeued")
            }
            Some(WorktreePrState::Open) if group.pr_queue == Some(WorktreePrQueue::Queued) => {
                format!("PR #{pr} queued")
            }
            Some(WorktreePrState::Open) => format!("PR #{pr} open"),
            Some(WorktreePrState::Merged) => format!("PR #{pr} merged"),
            Some(WorktreePrState::Closed) => format!("PR #{pr} closed"),
            None => format!("PR #{pr}"),
        };
        parts.push(pr_part);
    }
    if let Some(ci) = group.ci {
        parts.push(format!("CI {}", ci_word(ci)));
    }
    if parts.len() == 1 {
        parts.push("no agents".to_owned());
    }
    parts.join(" · ")
}

fn card_strip_text(
    card: &Candidate,
    group: Option<&RoomGroup>,
    now: Timestamp,
    theme: &PaletteTheme,
) -> String {
    if matches!(card.status_head, RowStatusHead::Process { .. }) {
        let mut parts = vec!["process".to_owned()];
        if !card.worktree.is_empty() {
            parts.push(format!("#{}", card.worktree));
        }
        parts.push(status_word(card.status_head).to_owned());
        return parts.join(" · ");
    }
    let (glyph, _) = theme.row_status_glyph_and_style(card.status_head, false);
    let word = status_word(card.status_head);
    if matches!(
        card.status_head,
        RowStatusHead::Agent(AnimationRole::Waiting)
    ) {
        let mut head = glyph.to_owned();
        if let Some((age, _)) = format_row_age(card.age_clock, now) {
            head.push(' ');
            head.push_str(&age);
        }
        if let Some(ask) = card.ask_kind.as_ref() {
            head.push(' ');
            head.push_str(&ask_kind_label(ask));
        }
        if matches!(card.age_clock, RowAgeClock::FallbackWait(_)) {
            return format!("{head} · age from its last activity");
        }
        let detail = card.ask_detail.as_deref().or_else(|| {
            (!card.row_description.is_empty()).then_some(card.row_description.as_str())
        });
        return match detail {
            Some(detail) => format!("{head} · {detail}"),
            None => head,
        };
    }
    if matches!(
        card.status_head,
        RowStatusHead::Agent(AnimationRole::Failed | AnimationRole::Paused)
    ) {
        let mut head = format!("{glyph} {word}");
        if let Some((age, _)) = format_row_age(card.age_clock, now) {
            head.push(' ');
            head.push_str(&age);
        }
        let reason = card.error_or_pause_reason.as_deref().or_else(|| {
            (!card.row_description.is_empty()).then_some(card.row_description.as_str())
        });
        return match reason {
            Some(reason) => format!("{head} · {reason}"),
            None => head,
        };
    }
    let mut head = format!("{glyph} {word}");
    if let Some((age, _)) = format_row_age(card.age_clock, now) {
        head.push(' ');
        head.push_str(&age);
    }
    if card.hibernating {
        return format!(
            "{head} · hibernating {} · ⏎ wakes it in about a second",
            theme.glyph(GlyphRole::CardHibernating)
        );
    }
    let mut parts = vec![head];
    if !card.worktree.is_empty() {
        parts.push(format!("#{}", card.worktree));
    }
    if let Some(team) = card.team.as_deref().filter(|s| !s.is_empty()) {
        parts.push(team.to_owned());
        if let Some(role) = card.role.as_deref().filter(|s| !s.is_empty()) {
            parts.push(role.to_owned());
        }
    } else if group.is_some_and(|g| g.landed_glyph) {
        parts.push(format!("{} landed", theme.glyph(GlyphRole::WorktreeMerge)));
    } else if !card.branch.is_empty() {
        parts.push(format!("branch {}", card.branch));
    }
    parts.join(" · ")
}

fn strip_text(
    state: &PaletteState,
    view: &FrameView<'_>,
    theme: &PaletteTheme,
    max_w: usize,
) -> Option<String> {
    if let Some(sp) = view.setting_picker {
        if sp.setting.key == "theme.scheme"
            && let Some(selected) = sp.selected_row()
        {
            let current = state.settings().value_of(sp.setting.key);
            return Some(format!(
                "showing {} · now {}",
                selected.value.display,
                strip_now_display(sp.setting, current)
            ));
        }
        return Some(format!(
            "{} · {}",
            sp.setting.key,
            setting_strip_effect(sp.setting)
        ));
    }
    let entries = view.entries;
    match state.mode() {
        Mode::Cards => {
            let entry = entries.get(state.selected)?;
            if let Some(row) = state.closed_entry_row(entry) {
                return Some(closed_strip_text(row, state.now()));
            }
            if let Some(group_key) = entry.rowless_group.as_deref() {
                let group = state.group_by_key(group_key)?;
                return Some(rowless_group_strip(group));
            }
            let card = state.card_by_id(&entry.id)?;
            Some(card_strip_text(
                card,
                state.group_by_key(&card.group_key),
                state.now(),
                theme,
            ))
        }
        Mode::Commands => {
            if view.command_picker.is_some() {
                return view
                    .command_form
                    .and_then(|form| form.strip_summary.as_deref())
                    .map(|summary| format!("⇥ {summary}"));
            }
            let entry = entries.get(state.selected)?;
            let row = entry.command_row.as_deref()?;
            if let CommandRowKind::Setting(setting) = row.kind {
                if let CurrentValue::NotInEffect { ignored, .. } =
                    state.settings().value_of(setting.key)
                {
                    return Some(strip_in_use_display(setting, ignored));
                }
                return Some(format!(
                    "{} · {}",
                    setting.key,
                    setting_strip_effect(setting)
                ));
            }
            if matches!(row.kind, CommandRowKind::Reload) {
                return Some("rebinds open rooms now".to_owned());
            }
            let run = view
                .command_parsed
                .map_or(row.run, |parsed| parsed.effective_run);
            let pending_qualifier = (state.is_pending_reload() && row.entry.is_some())
                .then_some(row.chord.primary.as_deref())
                .flatten()
                .map(|primary| format!("{primary} after ↻ reload"));
            let after_pending_chord = |then: &str| -> String {
                match &pending_qualifier {
                    Some(qualifier) => format!("{qualifier} · {then}"),
                    None => then.to_owned(),
                }
            };
            let with_lead = |lead: &str, then: &str| -> String {
                let Some(qualifier) = &pending_qualifier else {
                    return format!("{lead} · {then}");
                };
                let budget = max_w.saturating_sub(UnicodeWidthStr::width(
                    format!(" · {qualifier} · …").as_str(),
                ));
                let lead = if budget >= 2 {
                    crate::cli::render::clip_to_width(lead, budget)
                } else if lead.starts_with('⇥') {
                    "⇥".to_owned()
                } else {
                    return after_pending_chord(then);
                };
                format!("{lead} · {}", after_pending_chord(then))
            };
            if row.command_line_mode
                && let Some(summary) = view
                    .command_form
                    .and_then(|form| form.strip_summary.as_deref())
            {
                return Some(with_lead(&format!("⇥ {summary}"), run_kind_strip_then(run)));
            }
            if let CommandRowKind::Target {
                action_kind,
                target_handle,
                details_warn,
                resumable,
                ..
            } = &row.kind
            {
                if let Some(warn) = details_warn {
                    let short_warn = warn.trim_end_matches('.');
                    let mut chars = short_warn.chars();
                    let lowered = match chars.next() {
                        Some(first) => format!("{}{}", first.to_lowercase(), chars.as_str()),
                        None => String::new(),
                    };
                    return Some(with_lead(target_handle, &lowered));
                }
                if *action_kind == TargetActionKind::Reopen {
                    if let Some(clause) = state
                        .command_target()
                        .and_then(|target| target.closed_row().and_then(ClosedRow::solo_clause))
                    {
                        return Some(format!(
                            "{target_handle} · reopens as a solo agent · {clause}"
                        ));
                    }
                    if let Some(pending) = entry.continue_launch.as_deref() {
                        let msg = if pending
                            .continue_plan()
                            .is_some_and(ContinuePlan::is_reopen_child)
                        {
                            "reopens in its parent's subagent zone"
                        } else {
                            "reopens and takes you there"
                        };
                        return Some(format!("{target_handle} · {msg}"));
                    }
                }
                if *action_kind == TargetActionKind::Compact {
                    return Some(with_lead(
                        target_handle,
                        "compacts at its next turn boundary",
                    ));
                }
                if *action_kind == TargetActionKind::Stop && *resumable {
                    return Some(with_lead(
                        target_handle,
                        "closes pane & children; stays resumable",
                    ));
                }
                if entry.continue_launch.is_some() {
                    return Some(format!(
                        "{target_handle} · resumes closed seats in background tabs"
                    ));
                }
                return Some(with_lead(target_handle, run_kind_strip_then(run)));
            }
            let mut text = after_pending_chord(run_kind_strip_then(run));
            if let Some(hist) = &row.history_use {
                let noun = if hist.count == 1 { "time" } else { "times" };
                text.push_str(&format!(
                    " · used {} {noun}, last {}",
                    hist.count,
                    format_details_ago(hist.last_used, state.now())
                ));
            }
            Some(text)
        }
        Mode::New => view.new_draft.map(|draft| draft.strip.clone()),
        Mode::Keys => entries
            .get(state.selected)?
            .key_row
            .as_deref()
            .map(KeyRowData::strip_text),
    }
}
