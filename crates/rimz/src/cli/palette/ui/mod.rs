//! Theme-resolved frame renderer for the palette (regions, tabs, input, notice, footer, and
//! shared cell-drawing primitives).

mod details;
mod list;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use rimz::config::{GlyphRole, SchemeSwatch, ThemeConfig, ThemeProviderStyle};
use rimz::store::snapshot::{ProcessState, WorktreeCi, WorktreeMarker};
use rimz::theme::{Palette, Tone, resolve_provider_brand, theme_glyphs};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::Mode;
use super::command_form::{
    CommandFieldState, CommandFormView, CommandParseStatus, CommandPickerKind, CommandPickerView,
    ParsedCommandLine,
};
use super::commands::{CommandRowKind, destructive_verb};
use super::keys::{KeyRowKind, NOT_TAKEN_TAIL, PrefixHint, RESOLVER_MORE_TAIL};
use super::launch::ContinueSeatOutcome;
use super::model::{
    Entry, InputMode, LaunchAskState, ListMessage, NewRowRef, NoticeTone, PaletteState,
    RefusalOption, RowStatusHead,
};
use super::mouse::{
    BreadcrumbHit, BreadcrumbTarget, FrameHits, InputFieldHit, TabHit, WheelZone, WheelZoneKind,
};
use super::new_draft::{NewDraftView, PREVIEW_FAILED_TAIL, PreviewRequest, PreviewViewState};
use super::picker::{FormField, PickerView};
use super::settings::{SettingPickerView, crumb_label};
use crate::cli::agents_cmd::draft::quote_word;
use crate::cli::catalog::RunKind;
use crate::cli::render::tui_color;
use crate::cli::spinner::{SPINNER_FRAMES, format_elapsed};

const MIN_WIDTH: u16 = 32;
const MIN_HEIGHT: u16 = 8;
const LARGE_WIDTH: u16 = 80;
const TOP_RULE_HEIGHT: u16 = 20;
const MIN_FOOTER_CMD_WIDTH: usize = 24;

pub(super) fn is_too_small(width: u16, height: u16) -> bool {
    width < MIN_WIDTH || height < MIN_HEIGHT
}

pub(super) struct PaletteTheme {
    palette: Palette,
    providers: BTreeMap<String, ThemeProviderStyle>,
    glyphs: BTreeMap<GlyphRole, String>,
    no_color: bool,
}

impl PaletteTheme {
    pub(super) fn resolve(config: &ThemeConfig, truecolor: bool, no_color: bool) -> Self {
        let resolve_glyph = theme_glyphs(config);
        let glyphs = GlyphRole::ALL
            .iter()
            .map(|&role| (role, resolve_glyph(role)))
            .collect();
        Self {
            palette: Palette::resolve(config, config.effective_theme_mode().depth(truecolor)),
            providers: config.providers.clone(),
            glyphs,
            no_color,
        }
    }

    pub(super) fn glyph(&self, role: GlyphRole) -> &str {
        self.glyphs.get(&role).map_or("", String::as_str)
    }

    pub(super) fn row_status_glyph_and_style(
        &self,
        head: RowStatusHead,
        selected: bool,
    ) -> (&str, Style) {
        match head {
            RowStatusHead::Agent(role) => {
                let (glyph, tone) = self.palette.status_head_appearance(role);
                let mut style = match tone {
                    Some(tone) => self.fg(tone),
                    None => self.body(),
                };
                if selected {
                    style = self.on_selection(style);
                }
                (self.glyph(glyph), style)
            }
            RowStatusHead::Process { state, role } => {
                let (glyph, tone) = self.palette.status_head_appearance(role);
                let mut style = match state {
                    ProcessState::Stuck => match tone {
                        Some(tone) => self.fg(tone).add_modifier(Modifier::BOLD),
                        None => self.alarm().add_modifier(Modifier::BOLD),
                    },
                    ProcessState::Idle | ProcessState::Busy => self.muted(),
                };
                if selected {
                    style = self.on_selection(style);
                }
                (self.glyph(glyph), style)
            }
        }
    }

    pub(super) fn worktree_ci_glyph_and_style(&self, ci: WorktreeCi) -> (&str, Style) {
        (self.glyph(ci.glyph()), self.fg(ci.tone(&self.palette)))
    }

    pub(super) fn worktree_marker_glyph_and_style(&self, marker: WorktreeMarker) -> (&str, Style) {
        (
            self.glyph(marker.glyph()),
            self.fg(marker.tone(&self.palette)),
        )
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
            style.bg(tui_color(self.palette.selection_bg))
        }
    }

    pub(super) fn active_tab(&self) -> Style {
        self.on_selection(self.fg(self.palette.selection))
            .add_modifier(Modifier::BOLD)
    }

    pub(super) fn body(&self) -> Style {
        self.fg(self.palette.body)
    }

    pub(super) fn title(&self) -> Style {
        self.body().add_modifier(Modifier::BOLD)
    }

    pub(super) fn muted(&self) -> Style {
        self.fg(self.palette.muted)
    }

    pub(super) fn header(&self) -> Style {
        self.muted().add_modifier(Modifier::BOLD)
    }

    pub(super) fn faint(&self) -> Style {
        self.fg(self.palette.faint)
    }

    pub(super) fn rule(&self) -> Style {
        self.fg(self.palette.rule)
    }

    pub(super) fn accent(&self) -> Style {
        self.fg(self.palette.accent)
    }

    pub(super) fn nav_badge(&self) -> Style {
        self.accent().add_modifier(Modifier::BOLD)
    }

    pub(super) fn selection_bg(&self) -> Style {
        self.on_selection(Style::default())
    }

    pub(super) fn selection_primary(&self) -> Style {
        self.on_selection(self.fg(self.palette.selection))
    }

    pub(super) fn match_style(&self, selected: bool) -> Style {
        let base = if self.no_color {
            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            self.fg(self.palette.accent).add_modifier(Modifier::BOLD)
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

    pub(super) fn swatch_styles(&self, swatch: &SchemeSwatch, selected: bool) -> [Style; 6] {
        [
            swatch.red,
            swatch.green,
            swatch.yellow,
            swatch.blue,
            swatch.magenta,
            swatch.cyan,
        ]
        .map(|rgb| {
            let style = self.fg(self.palette.rgb_tone(rgb));
            if selected {
                self.on_selection(style)
            } else {
                style
            }
        })
    }

    pub(super) fn warn(&self) -> Style {
        self.fg(self.palette.warn)
    }

    pub(super) fn warn_header(&self) -> Style {
        self.warn().add_modifier(Modifier::BOLD)
    }

    pub(super) fn alarm(&self) -> Style {
        self.fg(self.palette.alarm)
    }

    pub(super) fn alarm_header(&self) -> Style {
        self.alarm().add_modifier(Modifier::BOLD)
    }

    pub(super) fn cli_muted(&self) -> anstyle::Style {
        if self.no_color {
            anstyle::Style::new()
        } else {
            crate::cli::render::palette::muted()
        }
    }

    pub(super) fn cli_alarm(&self) -> anstyle::Style {
        if self.no_color {
            anstyle::Style::new()
        } else {
            crate::cli::render::palette::alarm()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ScrollState {
    pub(super) offset: usize,
}

impl ScrollState {
    pub(super) fn clamp(&mut self, total: usize, viewport: usize) {
        let max_offset = total.saturating_sub(viewport);
        if self.offset > max_offset {
            self.offset = max_offset;
        }
    }

    pub(super) fn scroll_by(&mut self, delta: isize, total: usize, viewport: usize) {
        let max_offset = total.saturating_sub(viewport);
        let next = if delta < 0 {
            self.offset.saturating_sub(delta.unsigned_abs())
        } else {
            self.offset.saturating_add(delta as usize)
        };
        self.offset = next.min(max_offset);
    }

    pub(super) fn can_up(self) -> bool {
        self.offset > 0
    }

    pub(super) fn can_down(self, total: usize, viewport: usize) -> bool {
        self.offset + viewport < total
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
        Self::compute_with_takeover(area, false)
    }

    fn compute_with_takeover(area: Rect, full_width: bool) -> Option<Self> {
        if is_too_small(area.width, area.height) {
            return None;
        }
        let large = area.width >= LARGE_WIDTH;
        let has_top_rule = large && area.height >= TOP_RULE_HEIGHT;
        let body_y = area.y + 2 + u16::from(has_top_rule);
        let footer_y = area.bottom() - 1;
        let bottom_y = footer_y - 1;
        let body_h = bottom_y.saturating_sub(body_y);
        let (list_w, sep_x, details_area) = if large && !full_width {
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

pub(super) fn body_width(area: Rect) -> usize {
    FrameLayout::compute_with_takeover(area, true)
        .map(|layout| usize::from(layout.list_area.width).saturating_sub(2))
        .unwrap_or(78)
        .max(20)
}

pub(super) struct FrameView<'a> {
    pub(super) entries: &'a [Entry],
    pub(super) new_draft: Option<&'a NewDraftView>,
    pub(super) picker_view: Option<&'a PickerView>,
    pub(super) command_parsed: Option<&'a ParsedCommandLine>,
    pub(super) command_form: Option<&'a CommandFormView>,
    pub(super) command_picker: Option<&'a CommandPickerView>,
    pub(super) setting_picker: Option<&'a SettingPickerView>,
    pub(super) list_message: Option<&'a ListMessage>,
}

#[derive(Default)]
pub(super) struct RenderOutcome {
    pub(super) preview_needed: Vec<PreviewRequest>,
    pub(super) hits: FrameHits,
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    state: &mut PaletteState,
    theme: &PaletteTheme,
) -> RenderOutcome {
    let area = frame.area();
    state.set_viewport_too_small(is_too_small(area.width, area.height));
    if area.is_empty() {
        return RenderOutcome::default();
    }
    let buf = frame.buffer_mut();
    let full_width_takeover = state
        .takeover()
        .is_some_and(super::model::BodyTakeover::is_full_width);
    let Some(layout) = FrameLayout::compute_with_takeover(area, full_width_takeover) else {
        render_too_small(buf, area, theme);
        return RenderOutcome::default();
    };

    let entries = state.entries();
    let (new_draft, picker_view) = state.resolve_new_draft_and_picker(&entries);
    let (command_parsed, command_form, command_picker) = state.resolve_command_view(&entries);
    let setting_picker = state.resolve_setting_picker();
    state.set_last_drawn_preview(new_draft.as_ref().and_then(|d| {
        d.preview_key
            .clone()
            .map(|key| (key, d.expected_preview_seats))
    }));
    let list_message = state.list_message_for(entries.is_empty(), picker_view.as_ref());
    let view = FrameView {
        entries: &entries,
        new_draft: new_draft.as_ref(),
        picker_view: picker_view.as_ref(),
        command_parsed: command_parsed.as_ref(),
        command_form: command_form.as_ref(),
        command_picker: command_picker.as_ref(),
        setting_picker: setting_picker.as_ref(),
        list_message: list_message.as_ref(),
    };
    let mut hits = FrameHits::for_area(area);
    render_tabs(buf, area, state, theme, &mut hits);
    render_input(buf, area, state, &view, theme, &mut hits);

    if layout.has_top_rule {
        render_horizontal_rule(
            buf,
            area.x,
            area.y + 2,
            area.width,
            layout.sep_x,
            '┬',
            theme,
        );
    }

    let mut list_wheel_active = false;
    if let Some(output) = state.output_view_mut() {
        super::output::render_output_view(buf, layout.list_area, output, theme);
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::OutputView,
        });
    } else if let Some(plan) = state.plan_view_mut() {
        super::plan::render_plan_view(buf, layout.list_area, plan, theme);
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::PlanView,
        });
    } else if let Some(ask) = state.launch_ask_mut() {
        list::render_launch_ask(buf, layout.list_area, ask, theme, &mut hits);
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::List,
        });
        list_wheel_active = true;
    } else if let Some(refused) = state.launch_refused_mut() {
        list::render_launch_refused(buf, layout.list_area, refused, theme, &mut hits);
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::List,
        });
        list_wheel_active = true;
    } else if state.continue_outcome().is_some() {
        let suppress_header_snap = state.suppress_leading_header_snap();
        if let Some(outcome) = state.continue_outcome_mut() {
            list::render_continue_outcome(
                buf,
                layout.list_area,
                outcome,
                suppress_header_snap,
                theme,
                &mut hits,
            );
        }
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::List,
        });
        list_wheel_active = true;
    } else if let Some(actions) = state.card_actions_mut() {
        list::render_card_actions(buf, layout.list_area, actions, theme, &mut hits);
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::List,
        });
        list_wheel_active = true;
    } else if state.prompt_editor().is_some() {
        let profile_name = state
            .selected_new_row(view.entries)
            .map(|row| row.name().to_owned())
            .unwrap_or_default();
        let (history_enabled, history_count, editor_name) = state
            .launch_setup()
            .map(|setup| {
                (
                    setup.prompt_history_enabled,
                    setup.prompt_history.len(),
                    setup.editor_name.clone(),
                )
            })
            .unwrap_or_else(|| (true, 0, "vi".to_owned()));
        let show_cursor = !(state.is_launching() || state.is_checking());
        let meta = super::prompt_editor::EditorRenderMeta {
            profile_name: &profile_name,
            history_enabled,
            history_count,
            editor_name: &editor_name,
            room_takes_ctrl_g: state.keys_data().takes_ctrl_g(state.mux()),
            show_cursor,
            large: layout.large,
        };
        if let Some(editor) = state.prompt_editor_mut() {
            super::prompt_editor::render_prompt_editor(
                buf,
                layout.list_area,
                editor,
                &meta,
                theme,
                &mut hits,
            );
        }
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::PromptEditor,
        });
    } else if state.prompt_history().is_some() {
        let (entries_hist, now) = state
            .launch_setup()
            .map(|setup| (setup.prompt_history.clone(), setup.now()))
            .unwrap_or_else(|| (Vec::new(), jiff::Timestamp::UNIX_EPOCH));
        if let Some(history) = state.prompt_history_mut() {
            super::prompt_editor::render_prompt_history(
                buf,
                layout.list_area,
                history,
                &entries_hist,
                now,
                theme,
                &mut hits,
            );
        }
        hits.wheel_zones.push(WheelZone {
            rect: layout.list_area,
            kind: WheelZoneKind::List,
        });
        list_wheel_active = true;
    } else {
        list::render_list(
            buf,
            layout.list_area,
            state,
            &view,
            area.width <= 60,
            theme,
            &mut hits,
        );
        if !(state.mode() == Mode::New && state.launch_state().is_loading()) {
            hits.wheel_zones.push(WheelZone {
                rect: layout.list_area,
                kind: WheelZoneKind::List,
            });
            list_wheel_active = true;
        }
    }

    if let (Some(sep_x), Some(details_area)) = (layout.sep_x, layout.details_area) {
        let rule_style = theme.rule();
        for y in layout.list_area.y..layout.bottom_y {
            put_char(buf, sep_x, y, '│', rule_style);
        }
        details::render_details_pane(buf, details_area, state, &view, theme, &mut hits);
        if list_wheel_active {
            hits.wheel_zones.push(WheelZone {
                rect: details_area,
                kind: WheelZoneKind::List,
            });
        }
    }

    if let Some(hint) = state.room_prefix_hint() {
        render_prefix_hint(
            buf,
            area.x,
            layout.bottom_y,
            area.width,
            &hint,
            layout.large,
            theme,
        );
    } else if let Some(notice) = state.active_notice_with_draft_and_picker(
        view.new_draft,
        view.picker_view,
        view.command_parsed,
        layout.large,
    ) {
        let ask_short = state.launch_ask().map(LaunchAskState::short_notice);
        let draft_short = state.kept_draft_offer_short_notice(&notice);
        let fit = if let Some(short) = ask_short.as_deref().or(draft_short.as_deref()) {
            NoticeFit::ShortFallback(short)
        } else if notice.tone == NoticeTone::Warn && notice.text.ends_with(PREVIEW_FAILED_TAIL) {
            NoticeFit::KeepTail(PREVIEW_FAILED_TAIL)
        } else if notice.tone == NoticeTone::Warn && notice.text.ends_with(NOT_TAKEN_TAIL) {
            NoticeFit::KeepTail(NOT_TAKEN_TAIL)
        } else if notice.tone == NoticeTone::Warn
            && let Some(pos) = notice
                .text
                .rfind(" · +")
                .or_else(|| notice.text.rfind(" +"))
            && notice.text[pos..].ends_with(RESOLVER_MORE_TAIL)
        {
            NoticeFit::KeepTail(&notice.text[pos..])
        } else {
            NoticeFit::TruncateEnd
        };
        render_notice(
            buf,
            area.x,
            layout.bottom_y,
            area.width,
            &notice,
            fit,
            theme,
        );
    } else if layout.large {
        render_horizontal_rule(
            buf,
            area.x,
            layout.bottom_y,
            area.width,
            layout.sep_x,
            '┴',
            theme,
        );
    } else if !full_width_takeover {
        let strip_area = Rect::new(area.x, layout.bottom_y, area.width, 1);
        details::render_strip(buf, strip_area, state, &view, theme, &mut hits);
        if list_wheel_active {
            hits.wheel_zones.push(WheelZone {
                rect: strip_area,
                kind: WheelZoneKind::List,
            });
        }
    }

    render_footer(
        buf,
        area.x,
        layout.footer_y,
        area.width,
        state,
        &view,
        theme,
    );
    RenderOutcome {
        preview_needed: new_draft
            .map(|draft| draft.preview_needed)
            .unwrap_or_default(),
        hits,
    }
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

fn render_tabs(
    buf: &mut Buffer,
    area: Rect,
    state: &PaletteState,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let active_mode = state.mode();
    let tabs = [
        (Mode::Cards, "Agents", "A"),
        (Mode::New, "+ New", "+"),
        (Mode::Commands, "> Commands", ">"),
        (Mode::Keys, "? Keys", "?"),
    ];
    let full_width: usize = 1
        + tabs
            .iter()
            .map(|(_, full, _)| UnicodeWidthStr::width(*full) + 2)
            .sum::<usize>()
        + tabs.len().saturating_sub(1);
    let shrink_inactive = usize::from(area.width) < full_width;
    let mut x = area.x + 1;
    let y = area.y;
    for (idx, (mode, full, short)) in tabs.into_iter().enumerate() {
        let start_x = x;
        let (text, style) = if mode == active_mode {
            (format!("[{full}]"), theme.active_tab())
        } else {
            let label = if shrink_inactive { short } else { full };
            (format!(" {label} "), theme.muted())
        };
        x = put_str(buf, x, y, area.right(), &text, style);
        let has_trailing_gap = !shrink_inactive && idx + 1 < tabs.len();
        let hit_end = if has_trailing_gap && x < area.right() {
            x + 1
        } else {
            x
        };
        if x > start_x + 1 {
            hits.tabs.push(TabHit {
                y,
                columns: start_x..hit_end,
                mode,
            });
        }
        x = hit_end;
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
    view: &FrameView<'_>,
    theme: &PaletteTheme,
    hits: &mut FrameHits,
) {
    let y = area.y + 1;
    if let Some(output) = state.output_view() {
        super::output::render_output_input(
            buf,
            Rect::new(area.x, y, area.width, 1),
            output,
            theme,
            hits,
        );
        return;
    }
    if let Some(actions) = state.card_actions() {
        let count_text = actions.row_count().to_string();
        let count_w = UnicodeWidthStr::width(count_text.as_str());
        let right_x = area.right().saturating_sub((count_w + 1) as u16);
        put_str(buf, right_x, y, area.right(), &count_text, theme.muted());
        let left_limit = right_x.saturating_sub(1);
        let (x, parent_span) = render_query_breadcrumb(
            buf,
            area.x + 1,
            y,
            left_limit,
            "",
            &actions.input_label(),
            "actions",
            1,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::CloseCardActions,
            });
        }
        if x < left_limit {
            put_char(buf, x, y, '█', theme.body());
        }
        return;
    }
    if let Some(outcome) = state.continue_outcome() {
        let count_text = outcome.report.seats.len().to_string();
        let count_w = UnicodeWidthStr::width(count_text.as_str());
        let right_x = area.right().saturating_sub((count_w + 1) as u16);
        put_str(buf, right_x, y, area.right(), &count_text, theme.muted());
        let left_limit = right_x.saturating_sub(1);
        let crumb = if outcome.report.is_reopen() {
            "reopen"
        } else {
            "continue"
        };
        let (_, parent_span) = render_query_breadcrumb(
            buf,
            area.x + 1,
            y,
            left_limit,
            "",
            &outcome.report.opener_label,
            crumb,
            0,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::CloseContinueOutcome,
            });
        }
        return;
    }
    if state.plan_view().is_some() {
        let left_limit = area.right().saturating_sub(1);
        let query_body = state.query.strip_prefix('+').unwrap_or("").trim();
        let (_, parent_span) = render_query_breadcrumb(
            buf,
            area.x + 1,
            y,
            left_limit,
            "+",
            query_body,
            "plan",
            0,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::ClosePlan,
            });
        }
        return;
    }
    if state.prompt_editor().is_some() {
        let left_limit = area.right().saturating_sub(1);
        let query_body = state.query.strip_prefix('+').unwrap_or("").trim();
        let (_, parent_span) = render_query_breadcrumb(
            buf,
            area.x + 1,
            y,
            left_limit,
            "+",
            query_body,
            "prompt",
            0,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::ClosePromptEditor,
            });
        }
        return;
    }
    if let Some(history) = state.prompt_history() {
        let filter = history.filter.clone();
        let match_count = state.launch_setup().map_or(0, |setup| {
            super::prompt_editor::matching_history_indices(&setup.prompt_history, &filter).len()
        });
        let count_text = match_count.to_string();
        let count_w = UnicodeWidthStr::width(count_text.as_str());
        let right_x = area.right().saturating_sub((count_w + 1) as u16);
        put_str(buf, right_x, y, area.right(), &count_text, theme.muted());
        let left_limit = right_x.saturating_sub(1);
        let query_body = state.query.strip_prefix('+').unwrap_or("").trim();
        let avail = usize::from(left_limit.saturating_sub(area.x + 1));
        let min_input = if avail >= 32 { 10 } else { 6 }.min(avail);
        let tail_w = UnicodeWidthStr::width("prompt › history: ");
        let (prompt_start, parent_span) = render_query_breadcrumb(
            buf,
            area.x + 1,
            y,
            left_limit,
            "+",
            query_body,
            "",
            min_input + tail_w,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::ClosePromptHistoryToList,
            });
        }
        let prompt_end = put_str(buf, prompt_start, y, left_limit, "prompt", theme.muted());
        if prompt_end > prompt_start {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns: prompt_start..prompt_end,
                target: BreadcrumbTarget::ClosePromptHistoryToEditor,
            });
        }
        let x = put_str(
            buf,
            prompt_end,
            y,
            left_limit,
            " › history: ",
            theme.muted(),
        );
        let field_avail = usize::from(left_limit.saturating_sub(x));
        let text_budget = field_avail.saturating_sub(1);
        let scroll = PaletteState::clamp_scroll_for_text(&filter, text_budget);
        let x = put_scrolled_text(buf, x, y, text_budget, &filter, scroll, theme.body());
        if x < left_limit {
            put_char(buf, x, y, '█', theme.body());
        }
        return;
    }
    let active_kind = state.field.as_ref().map(|f| f.kind);
    let active_cmd_text = state
        .command_field()
        .is_some_and(CommandFieldState::is_text_editor);
    let has_cmd_field = state.command_field().is_some();
    let has_setting_picker = state.setting_picker().is_some();
    let launching = state.is_launching() || state.is_checking() || state.has_launch_takeover();
    let cmd_loading = state.command_field().is_some_and(|field| {
        matches!(
            field.completer_state,
            super::command_form::CompleterLoadState::Loading { .. }
        )
    });
    let count_text = if has_setting_picker {
        Some(
            view.setting_picker
                .map_or(0, |picker| picker.rows.len())
                .to_string(),
        )
    } else if has_cmd_field {
        (!active_cmd_text && !cmd_loading).then(|| {
            view.command_picker
                .map_or(0, |picker| picker.count)
                .to_string()
        })
    } else if let Some(kind) = active_kind {
        (!kind.is_text()).then(|| {
            view.picker_view
                .map_or(0, PickerView::selectable_count)
                .to_string()
        })
    } else {
        let show_count = !(state.mode() == Mode::New && state.launch_state().is_loading());
        show_count.then(|| view.entries.len().to_string())
    };
    let navigating = !launching
        && !active_kind.is_some_and(FormField::is_text)
        && !active_cmd_text
        && state.input_mode == InputMode::Navigating;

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

    if let Some(sp) = state.setting_picker() {
        let sigil = if sp.return_mode == Mode::Keys {
            "?"
        } else {
            ">"
        };
        let field_label = format!("{}: ", crumb_label(sp.setting));
        let avail = usize::from(left_limit.saturating_sub(x));
        let min_input = if avail >= 32 { 12 } else { 6 }.min(avail);
        let (after_crumb, parent_span) = render_query_breadcrumb(
            buf,
            x,
            y,
            left_limit,
            sigil,
            sp.setting.label,
            &field_label,
            min_input,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::CloseSettingPicker,
            });
        }
        x = after_crumb;
        if !launching && left_limit > x {
            hits.input_field = Some(InputFieldHit::plain(Rect::new(x, y, left_limit - x, 1)));
        }
        let field_avail = usize::from(left_limit.saturating_sub(x));
        let typing = !launching && state.input_mode == InputMode::Typing;
        let text_style = if navigating {
            theme.muted()
        } else {
            theme.body()
        };
        let text_budget = if typing {
            field_avail.saturating_sub(1)
        } else {
            field_avail
        };
        let scroll = PaletteState::clamp_scroll_for_text(&sp.filter, text_budget);
        x = put_scrolled_text(buf, x, y, text_budget, &sp.filter, scroll, text_style);
        if typing && x < left_limit {
            put_char(buf, x, y, '█', theme.body());
        }
        return;
    }

    if let Some(cmd_field) = state.command_field() {
        let cmd_name = cmd_field.entry.path.join(" ");
        let field_label = format!("{}: ", cmd_field.field_id.breadcrumb_label(cmd_field.entry));
        let avail = usize::from(left_limit.saturating_sub(x));
        let min_input = if avail >= 32 { 12 } else { 6 }.min(avail);
        let (after_crumb, parent_span) = render_query_breadcrumb(
            buf,
            x,
            y,
            left_limit,
            ">",
            &cmd_name,
            &field_label,
            min_input,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::CloseCommandField,
            });
        }
        x = after_crumb;
        if !launching && left_limit > x {
            hits.input_field = Some(InputFieldHit::plain(Rect::new(x, y, left_limit - x, 1)));
        }
        let field_avail = usize::from(left_limit.saturating_sub(x));
        let typing = !launching && (active_cmd_text || state.input_mode == InputMode::Typing);
        let text_style = if navigating {
            theme.muted()
        } else {
            theme.body()
        };
        let text_budget = if typing {
            field_avail.saturating_sub(1)
        } else {
            field_avail
        };
        let scroll = PaletteState::clamp_scroll_for_text(&cmd_field.text, text_budget);
        x = put_scrolled_text(buf, x, y, text_budget, &cmd_field.text, scroll, text_style);
        if typing && x < left_limit {
            put_char(buf, x, y, '█', theme.body());
        }
        return;
    }

    if let Some(kind) = active_kind {
        let query_body = state.query.strip_prefix('+').unwrap_or("").trim();
        let field_label = format!("{}: ", kind.label());
        let avail = usize::from(left_limit.saturating_sub(x));
        let min_input = if avail >= 32 { 12 } else { 6 }.min(avail);
        let (after_crumb, parent_span) = render_query_breadcrumb(
            buf,
            x,
            y,
            left_limit,
            "+",
            query_body,
            &field_label,
            min_input,
            theme,
        );
        if let Some(columns) = parent_span {
            hits.breadcrumbs.push(BreadcrumbHit {
                y,
                columns,
                target: BreadcrumbTarget::CloseNewField,
            });
        }
        x = after_crumb;
        if !launching && left_limit > x {
            hits.input_field = Some(InputFieldHit::plain(Rect::new(x, y, left_limit - x, 1)));
        }

        let field_avail = usize::from(left_limit.saturating_sub(x));
        let typing = !launching && (kind.is_text() || state.input_mode == InputMode::Typing);
        let text_style = if navigating {
            theme.muted()
        } else {
            theme.body()
        };
        if let Some(active) = state.field.as_ref() {
            let text_budget = if typing {
                field_avail.saturating_sub(1)
            } else {
                field_avail
            };
            let scroll = PaletteState::clamp_scroll_for_text(&active.text, text_budget);
            x = put_scrolled_text(buf, x, y, text_budget, &active.text, scroll, text_style);
            if typing && x < left_limit {
                put_char(buf, x, y, '█', theme.body());
            }
        }
        return;
    }

    let field_start_x = x;
    let mode_sigil = state.input_sigil();
    if let Some(sigil) = mode_sigil {
        x = put_str(buf, x, y, left_limit, sigil, theme.accent());
        x = put_str(buf, x, y, left_limit, " ", theme.body());
    }
    let text_x = x;
    let (_, editable_ref, cursor_in_editable) = state.editable_query_parts();
    let editable = editable_ref.to_owned();
    let (before, after) = editable.split_at(cursor_in_editable);

    let typing = !launching && state.input_mode == InputMode::Typing;
    let avail = usize::from(left_limit.saturating_sub(x));
    let text_style = if navigating {
        theme.muted()
    } else {
        theme.body()
    };
    let (cursor_x, nav_trimmed_leading_space) = if typing {
        let text_budget = avail.saturating_sub(1);
        state.clamp_input_scroll(before, text_budget);
        x = put_scrolled_text(
            buf,
            x,
            y,
            text_budget,
            before,
            state.input_scroll,
            text_style,
        );
        let cx = if x < left_limit {
            put_char(buf, x, y, '█', theme.body());
            let drawn_x = x;
            x += 1;
            Some(drawn_x)
        } else {
            None
        };
        if !after.is_empty() && x < left_limit {
            put_truncated(buf, x, y, usize::from(left_limit - x), after, text_style);
        }
        (cx, false)
    } else {
        let trimmed = mode_sigil.is_some() && before.is_empty() && after.starts_with(' ');
        let nav_text = if trimmed {
            &editable[1..]
        } else {
            editable.as_str()
        };
        state.clamp_input_scroll(nav_text, avail);
        put_scrolled_text(buf, x, y, avail, nav_text, state.input_scroll, text_style);
        (None, trimmed)
    };
    if !launching && left_limit > field_start_x {
        hits.input_field = Some(InputFieldHit {
            rect: Rect::new(field_start_x, y, left_limit - field_start_x, 1),
            text_x,
            cursor_x,
            scroll: state.input_scroll,
            nav_trimmed_leading_space,
        });
    }
}

pub(super) fn grapheme_clusters(text: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut char_idx = 0usize;
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            let first = rest.chars().next()?;
            if first.is_control() {
                rest = &rest[first.len_utf8()..];
                char_idx += 1;
                continue;
            }
            let len = Span::raw(rest)
                .styled_graphemes(Style::default())
                .next()
                .map_or(first.len_utf8(), |grapheme| grapheme.symbol.len());
            let (cluster, tail) = rest.split_at(len);
            let start = char_idx;
            char_idx += cluster.chars().count();
            rest = tail;
            return Some((start..char_idx, cluster));
        }
    })
}

pub(super) fn scrolled_text_slice(text: &str, scroll: usize) -> &str {
    if scroll == 0 {
        return text;
    }
    let start = text
        .char_indices()
        .nth(scroll)
        .map_or(text.len(), |(idx, _)| idx);
    &text[start..]
}

pub(super) fn put_scrolled_text(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    budget: usize,
    text: &str,
    scroll: usize,
    style: Style,
) -> u16 {
    if budget == 0 {
        return x;
    }
    let max_x = x + budget as u16;
    if scroll > 0 {
        let visible = format!("…{}", scrolled_text_slice(text, scroll));
        put_str(buf, x, y, max_x, &visible, style)
    } else {
        put_str(buf, x, y, max_x, text, style)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared breadcrumb draws sigil, query, separator, and tail across pickers and takeovers"
)]
pub(super) fn render_query_breadcrumb(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    left_limit: u16,
    sigil: &str,
    query_body: &str,
    crumb: &str,
    min_tail: usize,
    theme: &PaletteTheme,
) -> (u16, Option<Range<u16>>) {
    let start_x = x;
    let mut cur_x = x;
    let mut sigil_end = x;
    if !sigil.is_empty() {
        cur_x = put_str(buf, cur_x, y, left_limit, sigil, theme.accent());
        sigil_end = cur_x;
        cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.body());
    }
    let avail = usize::from(left_limit.saturating_sub(cur_x));
    let crumb_w = UnicodeWidthStr::width(crumb);
    let parent_end = if !query_body.is_empty() {
        let query_w = UnicodeWidthStr::width(query_body);
        if query_w + 3 + crumb_w + min_tail <= avail {
            cur_x = put_str(buf, cur_x, y, left_limit, query_body, theme.muted());
            let end = cur_x;
            cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.faint());
            cur_x = put_str(buf, cur_x, y, left_limit, "›", theme.faint());
            cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.faint());
            end
        } else {
            let q_budget = avail.saturating_sub(3 + crumb_w + min_tail);
            if q_budget >= 3 {
                let cut = format!("{}…", cut_to_width(query_body.chars(), q_budget - 1));
                cur_x = put_str(buf, cur_x, y, left_limit, &cut, theme.muted());
                let end = cur_x;
                cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.faint());
                cur_x = put_str(buf, cur_x, y, left_limit, "›", theme.faint());
                cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.faint());
                end
            } else {
                cur_x = put_str(buf, cur_x, y, left_limit, "›", theme.faint());
                cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.faint());
                sigil_end
            }
        }
    } else {
        cur_x = put_str(buf, cur_x, y, left_limit, "›", theme.faint());
        cur_x = put_str(buf, cur_x, y, left_limit, " ", theme.faint());
        sigil_end
    };
    let end_x = put_str(buf, cur_x, y, left_limit, crumb, theme.muted());
    let parent_span = (parent_end > start_x).then_some(start_x..parent_end);
    (end_x, parent_span)
}

pub(super) fn render_scroll_gutter(
    buf: &mut Buffer,
    area: Rect,
    can_up: bool,
    can_down: bool,
    theme: &PaletteTheme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let gx = area.right() - 1;
    let style = theme.muted();
    if can_up {
        put_char(buf, gx, area.y, '↑', style);
    }
    if can_down {
        put_char(buf, gx, area.bottom() - 1, '↓', style);
    }
}

fn render_horizontal_rule(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    sep_x: Option<u16>,
    junction: char,
    theme: &PaletteTheme,
) {
    let style = theme.rule();
    for cx in x..x + width {
        let ch = if sep_x == Some(cx) { junction } else { '─' };
        put_char(buf, cx, y, ch, style);
    }
}

enum NoticeFit<'a> {
    TruncateEnd,
    ShortFallback(&'a str),
    KeepTail(&'a str),
}

fn split_exit_code_tail(text: &str) -> Option<(&str, &str)> {
    let (head, code) = text.rsplit_once(" · exit ")?;
    if !code.is_empty() && code.parse::<i32>().is_ok() {
        let tail_start = head.len();
        Some((head, &text[tail_start..]))
    } else {
        None
    }
}

fn render_notice(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    notice: &super::model::Notice,
    fit: NoticeFit<'_>,
    theme: &PaletteTheme,
) {
    let max_w = usize::from(width.saturating_sub(1));
    if notice.tone == NoticeTone::Alarm
        && matches!(fit, NoticeFit::TruncateEnd)
        && let Some((head, tail)) = split_exit_code_tail(&notice.text)
    {
        let prefix_head = format!("✗ {head}");
        let tail_w = UnicodeWidthStr::width(tail);
        let head_w = UnicodeWidthStr::width(prefix_head.as_str());
        let fitted_head = if head_w + tail_w <= max_w {
            Cow::Borrowed(prefix_head.as_str())
        } else if max_w > tail_w + 2 {
            let head_budget = max_w - tail_w - 1;
            let cut = cut_to_width(prefix_head.chars(), head_budget);
            Cow::Owned(format!("{}…", cut.trim_end()))
        } else {
            Cow::Borrowed(prefix_head.as_str())
        };
        let segs = [
            StyledSeg::plain(fitted_head.as_ref(), theme.alarm()),
            StyledSeg::plain(tail, theme.muted()),
        ];
        put_styled_segments(buf, x + 1, y, max_w, &segs, theme.muted());
        return;
    }
    let (prefix, style) = match notice.tone {
        NoticeTone::Muted => ("", theme.muted()),
        NoticeTone::Warn => ("⚠ ", theme.warn()),
        NoticeTone::Alarm => ("✗ ", theme.alarm()),
        NoticeTone::Success => {
            if max_w < 2 {
                return;
            }
            let segs = [
                StyledSeg::plain("✓ ", theme.accent()),
                StyledSeg::plain(&notice.text, theme.body()),
            ];
            put_styled_segments(buf, x + 1, y, max_w, &segs, theme.body());
            return;
        }
    };
    let full = format!("{prefix}{}", notice.text);
    let text = if UnicodeWidthStr::width(full.as_str()) > max_w {
        match fit {
            NoticeFit::TruncateEnd => full,
            NoticeFit::ShortFallback(short) => format!("{prefix}{short}"),
            NoticeFit::KeepTail(tail) => {
                let tail_w = UnicodeWidthStr::width(tail);
                if let Some(head) = full.strip_suffix(tail)
                    && max_w > tail_w + 1
                {
                    let head_budget = max_w - tail_w - 1;
                    let kept = cut_to_width(head.chars(), head_budget);
                    format!("{}…{tail}", kept.trim_end())
                } else {
                    full
                }
            }
        }
    } else {
        full
    };
    put_truncated(buf, x + 1, y, max_w, &text, style);
}

fn render_prefix_hint(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    hint: &PrefixHint,
    large: bool,
    theme: &PaletteTheme,
) {
    let gap = if large { "   " } else { "  " };
    let head = format!("{}, then", hint.prefix);
    let keys: Vec<String> = hint
        .tab_keys
        .iter()
        .map(|(key, _)| key.to_string())
        .collect();
    let mut segs = vec![StyledSeg::plain(&head, theme.muted())];
    for (idx, (key, (_, tab))) in keys.iter().zip(&hint.tab_keys).enumerate() {
        segs.push(StyledSeg::plain(
            if idx == 0 { "  " } else { gap },
            theme.muted(),
        ));
        segs.push(StyledSeg::plain(key, theme.title()));
        segs.push(StyledSeg::plain(" ", theme.muted()));
        segs.push(StyledSeg::plain(tab, theme.muted()));
    }
    put_styled_segments(
        buf,
        x + 1,
        y,
        usize::from(width.saturating_sub(1)),
        &segs,
        theme.muted(),
    );
}

fn render_footer(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    state: &PaletteState,
    view: &FrameView<'_>,
    theme: &PaletteTheme,
) {
    if state.launch_ask().is_none()
        && let Some(status) = state.launching_status()
        && status.is_visible()
    {
        let full = status.summary.footer_text(false);
        let short = status.summary.footer_text(true);
        render_running_footer(
            buf,
            x,
            y,
            width,
            status.frame,
            status.elapsed,
            false,
            false,
            &full,
            Some(&short),
            theme,
        );
        return;
    }
    if let Some(checking) = state.checking_status()
        && checking.is_visible()
    {
        let text = checking.footer_text();
        render_running_footer(
            buf,
            x,
            y,
            width,
            checking.frame,
            checking.elapsed,
            false,
            true,
            &text,
            None,
            theme,
        );
        return;
    }
    if let Some(act) = state.act_running()
        && act.is_visible()
    {
        render_running_footer(
            buf,
            x,
            y,
            width,
            act.frame,
            act.elapsed,
            act.canceling,
            true,
            &act.display_command,
            None,
            theme,
        );
        return;
    }
    let footer = state.footer_display_with_draft(view.entries, view.new_draft, view.command_parsed);
    let cmd_style = if footer.enabled {
        theme.accent()
    } else {
        theme.muted()
    };
    let (all_hints, protected_hints) = footer_hints(
        state,
        view.entries,
        view.new_draft,
        view.picker_view,
        view.command_parsed,
        view.command_picker,
        view.setting_picker,
    );
    let prompt = footer
        .prompt
        .as_ref()
        .map(|(prefix, value)| (prefix.as_str(), value.as_str()));
    let suffix = footer.muted_suffix.as_deref();
    let suffix_w = suffix.map_or(0, |text| 2 + UnicodeWidthStr::width(text));
    let show_suffix = suffix_w > 0 && usize::from(width) > suffix_w + 4;
    let fit_w = if show_suffix {
        usize::from(width) - suffix_w
    } else {
        usize::from(width)
    };
    let (fitted, hints, right_pad) =
        fit_footer_protected(&footer.text, prompt, all_hints, fit_w, protected_hints);
    let cmd_end = put_str(buf, x + 1, y, x + width, &fitted, cmd_style);
    if show_suffix && let Some(suffix) = suffix {
        put_str(buf, cmd_end + 2, y, x + width, suffix, theme.muted());
    }
    if !hints.is_empty() {
        let hints_w = hints_display_width(&hints);
        let mut hx = x + width - (hints_w + right_pad) as u16;
        for (idx, (key, word)) in hints.iter().enumerate() {
            if idx > 0 {
                hx += 2;
            }
            if !key.is_empty() {
                hx = put_str(buf, hx, y, x + width, key, theme.body());
                hx += 1;
            }
            hx = put_str(buf, hx, y, x + width, word.as_ref(), theme.muted());
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared running-footer renderer for launches, revalidation checks, and acts"
)]
fn render_running_footer(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    frame: usize,
    elapsed: Duration,
    canceling: bool,
    show_cancel_hint: bool,
    full_text: &str,
    short_text: Option<&str>,
    theme: &PaletteTheme,
) {
    const ELAPSED_AFTER: Duration = Duration::from_secs(2);
    const CANCEL_HINT_WIDTH: usize = 10;

    let total_w = usize::from(width);
    if total_w < 3 {
        return;
    }
    let spinner = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()];
    put_char(buf, x + 1, y, spinner, theme.accent());
    put_char(buf, x + 2, y, ' ', theme.body());

    let show_hint = show_cancel_hint && total_w >= 16;
    let right_edge = x + width - 1;
    if show_hint {
        let mut hx = right_edge.saturating_sub(CANCEL_HINT_WIDTH as u16);
        hx = put_str(buf, hx, y, x + width, "esc", theme.body());
        hx += 1;
        put_str(buf, hx, y, x + width, "cancel", theme.muted());
    }
    let msg_limit = if show_hint {
        right_edge.saturating_sub((CANCEL_HINT_WIDTH + 2) as u16)
    } else {
        right_edge
    };
    let avail = usize::from(msg_limit.saturating_sub(x + 3));
    if avail == 0 {
        return;
    }
    let suffix = if canceling {
        Some(" · canceling".to_owned())
    } else if elapsed >= ELAPSED_AFTER {
        Some(format!(" · {}", format_elapsed(elapsed)))
    } else {
        None
    };
    let suffix_w = suffix.as_deref().map_or(0, UnicodeWidthStr::width);
    let show_suffix = suffix_w > 0 && avail > suffix_w + 4;
    let text_budget = if show_suffix { avail - suffix_w } else { avail };
    let text = if UnicodeWidthStr::width(full_text) <= text_budget {
        full_text
    } else {
        short_text.unwrap_or(full_text)
    };
    let end_x = put_truncated(buf, x + 3, y, text_budget, text, theme.body());
    if show_suffix && let Some(suffix) = suffix.as_deref() {
        put_str(buf, end_x, y, msg_limit, suffix, theme.muted());
    }
}

#[cfg(test)]
pub(super) fn fit_footer<K: AsRef<str>, V: AsRef<str>>(
    cmd: &str,
    prompt: Option<(&str, &str)>,
    all_hints: Vec<(K, V)>,
    total_w: usize,
) -> (String, Vec<(K, V)>, usize) {
    fit_footer_protected(cmd, prompt, all_hints, total_w, 1)
}

fn fit_footer_protected<K: AsRef<str>, V: AsRef<str>>(
    cmd: &str,
    prompt: Option<(&str, &str)>,
    mut all_hints: Vec<(K, V)>,
    total_w: usize,
    min_protected: usize,
) -> (String, Vec<(K, V)>, usize) {
    let cmd_w = UnicodeWidthStr::width(cmd);
    let protected = min_protected.max(1).min(all_hints.len());
    for count in (protected..=all_hints.len()).rev() {
        let hints = &all_hints[..count];
        let hints_w = hints_display_width(hints);
        for right_pad in [1usize, 0] {
            if let Some(budget) = total_w.checked_sub(1 + 2 + hints_w + right_pad)
                && cmd_w <= budget
            {
                all_hints.truncate(count);
                return (cmd.to_owned(), all_hints, right_pad);
            }
        }
        for right_pad in [1usize, 0] {
            if let Some(budget) = total_w.checked_sub(1 + 2 + hints_w + right_pad)
                && let Some(cut) = cut_prompt_to_width(cmd, prompt, budget)
            {
                all_hints.truncate(count);
                return (cut, all_hints, right_pad);
            }
        }
    }

    for count in (1..=protected).rev() {
        let hints_w = hints_display_width(&all_hints[..count]);
        if let Some(budget) = total_w.checked_sub(1 + 2 + hints_w)
            && budget >= MIN_FOOTER_CMD_WIDTH
        {
            let fitted = fit_footer_command(cmd, prompt, budget);
            all_hints.truncate(count);
            return (fitted, all_hints, 0);
        }
    }

    let fitted = fit_footer_command(cmd, prompt, total_w.saturating_sub(1));
    (fitted, Vec::new(), 0)
}

fn enter_hint_for_run(
    run: RunKind,
    danger: bool,
    verb: impl FnOnce() -> String,
) -> (&'static str, Cow<'static, str>) {
    match run {
        RunKind::OpenNew | RunKind::OpenKeys => ("⏎", Cow::Borrowed("open")),
        _ if danger => ("⏎", Cow::Owned(verb())),
        RunKind::Act => ("⏎", Cow::Borrowed("run")),
        RunKind::Output | RunKind::Stream => ("⏎", Cow::Borrowed("show output")),
        RunKind::Terminal { .. } => ("⏎", Cow::Borrowed("run in terminal")),
    }
}

fn enter_hint_for_key_argv(argv: &[String]) -> (&'static str, Cow<'static, str>) {
    match super::keys::classify_key_argv(argv, false) {
        Some(class) => enter_hint_for_run(class.run, class.danger, || class.destructive_verb()),
        None => ("⏎", Cow::Borrowed("run")),
    }
}

fn footer_hints(
    state: &PaletteState,
    entries: &[Entry],
    new_draft: Option<&NewDraftView>,
    picker_view: Option<&PickerView>,
    command_parsed: Option<&ParsedCommandLine>,
    command_picker: Option<&CommandPickerView>,
    setting_picker: Option<&SettingPickerView>,
) -> (Vec<(&'static str, Cow<'static, str>)>, usize) {
    let hint = |key: &'static str, word: &'static str| (key, Cow::Borrowed(word));
    let one = |hints| (hints, 1usize);
    if state.room_prefix_hint().is_some() {
        return one(vec![hint("esc", "cancel")]);
    }
    if state.launch_ask().is_some() {
        return one(vec![hint("⏎", "answer"), hint("y", "yes"), hint("n", "no")]);
    }
    if let Some(refused) = state.launch_refused() {
        let verb = refused
            .selected_option()
            .map_or("back", RefusalOption::enter_verb);
        return one(vec![hint("⏎", verb), hint("esc", "back")]);
    }
    if let Some(outcome) = state.continue_outcome() {
        let focusable = outcome
            .selected_seat()
            .is_some_and(ContinueSeatOutcome::is_focusable);
        return one(if focusable {
            vec![
                hint("⏎", "go to pane"),
                hint("esc", "back"),
                hint("↑↓", "move"),
            ]
        } else {
            vec![hint("esc", "back"), hint("↑↓", "move")]
        });
    }
    if let Some(output) = state.output_view() {
        if output.find_active {
            return one(vec![hint("⏎", "next"), hint("esc", "clear")]);
        }
        if output.status.is_running() {
            if output.wrap {
                return one(vec![hint("esc", "cancel"), hint("/", "find")]);
            }
            return one(vec![
                hint("esc", "cancel"),
                hint("← →", "scroll"),
                hint("w", "wrap"),
            ]);
        }
        if output.status.is_static() {
            if output.wrap {
                return one(vec![
                    hint("esc", "back"),
                    hint("/", "find"),
                    hint("w", "no wrap"),
                ]);
            }
            return one(vec![
                hint("esc", "back"),
                hint("/", "find"),
                hint("w", "wrap"),
                hint("← →", "scroll"),
            ]);
        }
        if output.status.is_failed() && output.can_open_form() {
            if output.wrap {
                return (
                    vec![
                        hint("esc", "back"),
                        hint("⏎", "rerun"),
                        hint("⇥", "arguments"),
                    ],
                    2,
                );
            }
            return (
                vec![
                    hint("esc", "back"),
                    hint("⏎", "rerun"),
                    hint("⇥", "arguments"),
                    hint("w", "wrap"),
                    hint("← →", "scroll"),
                ],
                2,
            );
        }
        if output.wrap {
            return (
                vec![
                    hint("esc", "back"),
                    hint("⏎", "rerun"),
                    hint("/", "find"),
                    hint("w", "no wrap"),
                ],
                2,
            );
        }
        return (
            vec![
                hint("esc", "back"),
                hint("⏎", "rerun"),
                hint("/", "find"),
                hint("w", "wrap"),
                hint("← →", "scroll"),
            ],
            2,
        );
    }
    if let Some(actions) = state.card_actions() {
        return one(match actions.selected_footer_hint() {
            Some(verb) => vec![hint("⏎", verb), hint("esc", "back")],
            None => vec![hint("esc", "back")],
        });
    }
    if let Some(plan) = state.plan_view() {
        if plan.is_loading() {
            return one(vec![hint("esc", "back")]);
        }
        return (vec![hint("esc", "back"), hint("⏎", "launch")], 2);
    }
    if state.prompt_editor().is_some() {
        if let Some(block) = new_draft.and_then(|draft| draft.block.as_ref()) {
            return one(vec![
                ("", Cow::Owned(block.hint().to_owned())),
                hint("esc", "done"),
            ]);
        }
        let history_enabled = state
            .launch_setup()
            .is_none_or(|setup| setup.prompt_history_enabled);
        let editor_key =
            super::prompt_editor::editor_key_label(state.keys_data().takes_ctrl_g(state.mux()));
        let mut hints = vec![
            hint("⏎", "launch"),
            hint("^j", "newline"),
            hint(editor_key, "editor"),
        ];
        if history_enabled {
            hints.push(hint("^r", "history"));
        }
        return one(hints);
    }
    if let Some(history) = state.prompt_history() {
        if state.selected_prompt_history_entry().is_some() {
            return one(vec![
                hint("⏎", "pick"),
                hint("^x", "forget"),
                hint("esc", "back"),
            ]);
        }
        if !history.filter.is_empty() {
            return one(vec![hint("⌫", "erase"), hint("esc", "back")]);
        }
        return one(vec![hint("esc", "back")]);
    }
    if state.is_direct_esc_close() {
        return one(vec![hint("esc", "close")]);
    }
    if state.setting_picker().is_some() {
        let empty = setting_picker.is_some_and(|sp| sp.rows.is_empty());
        if state.input_mode == InputMode::Navigating {
            return one(if empty {
                vec![hint("esc", "cancel"), hint("⌫", "erase")]
            } else {
                vec![hint("esc", "cancel"), hint("⏎", "set"), hint("j k", "move")]
            });
        }
        return one(if empty {
            vec![hint("⌫", "erase"), hint("esc", "for j/k")]
        } else {
            vec![hint("⏎", "set"), hint("esc", "for j/k")]
        });
    }
    if let Some(cmd_field) = state.command_field() {
        if cmd_field.is_text_editor() {
            return one(vec![hint("⏎", "done"), hint("⇥", "next")]);
        }
        if matches!(cmd_field.kind, CommandPickerKind::Flags) {
            if state.input_mode == InputMode::Navigating {
                return one(vec![
                    hint("esc", "cancel"),
                    hint("␣", "toggle"),
                    hint("⏎", "done"),
                    hint("⇥", "next"),
                    hint("j k", "move"),
                ]);
            }
            return one(vec![
                hint("␣", "toggle"),
                hint("⏎", "done"),
                hint("⇥", "next"),
                hint("esc", "for j/k"),
            ]);
        }
        let empty = command_picker.is_some_and(|p| p.rows.is_empty());
        let loading = matches!(
            cmd_field.completer_state,
            super::command_form::CompleterLoadState::Loading { .. }
        );
        if state.input_mode == InputMode::Navigating {
            if loading {
                return one(vec![hint("esc", "cancel")]);
            }
            if empty {
                return one(vec![hint("esc", "cancel"), hint("⌫", "erase")]);
            }
            return one(vec![
                hint("esc", "cancel"),
                hint("⏎", "pick"),
                hint("⇥", "next"),
                hint("j k", "move"),
            ]);
        }
        if loading {
            return one(vec![hint("esc", "for j/k")]);
        }
        if empty {
            return one(vec![hint("⌫", "erase"), hint("esc", "for j/k")]);
        }
        return one(vec![
            hint("⏎", "pick"),
            hint("⇥", "next"),
            hint("⇧⇥", "back"),
            hint("esc", "for j/k"),
        ]);
    }
    if let Some(active) = state.field.as_ref() {
        match active.kind {
            FormField::Name => {
                if let Some(block) = new_draft.and_then(|draft| draft.block.as_ref()) {
                    return one(vec![
                        ("", Cow::Owned(block.hint().to_owned())),
                        hint("esc", "done"),
                    ]);
                }
                return one(vec![
                    hint("⏎", "done"),
                    hint("⇥", "next"),
                    hint("esc", "done"),
                ]);
            }
            _ => {
                let invalid_where =
                    picker_view.is_some_and(|p| p.invalid_where_name && p.selectable_count() == 0);
                let empty = picker_view.is_some_and(|p| p.selectable_count() == 0);
                if state.input_mode == InputMode::Navigating {
                    if invalid_where {
                        return one(vec![
                            hint("esc", "cancel"),
                            ("", Cow::Borrowed("fix the name")),
                        ]);
                    }
                    if empty {
                        return one(vec![hint("esc", "cancel"), hint("⌫", "erase")]);
                    }
                    return one(vec![
                        hint("esc", "cancel"),
                        hint("⏎", "pick"),
                        hint("⇥", "next"),
                        hint("j k", "move"),
                    ]);
                }
                if invalid_where {
                    return one(vec![
                        ("", Cow::Borrowed("fix the name")),
                        hint("esc", "for j/k"),
                    ]);
                }
                if empty {
                    return one(vec![hint("⌫", "erase"), hint("esc", "for j/k")]);
                }
                return one(vec![
                    hint("⏎", "pick"),
                    hint("⇥", "next"),
                    hint("⇧⇥", "back"),
                    hint("esc", "for j/k"),
                ]);
            }
        }
    }
    if entries.is_empty() {
        return one(if state.input_mode == InputMode::Navigating {
            vec![hint("esc", "close"), hint("⌫", "erase"), hint("/", "type")]
        } else {
            vec![hint("⌫", "erase"), hint("esc", "for j/k")]
        });
    }
    if state.mode() == Mode::New {
        if let Some(block) = new_draft.and_then(|draft| draft.block.as_ref()) {
            let block_hint = ("", Cow::Owned(block.hint().to_owned()));
            return one(if state.input_mode == InputMode::Navigating {
                vec![
                    hint("esc", "close"),
                    block_hint,
                    hint("/", "type"),
                    hint("j k", "move"),
                ]
            } else {
                vec![block_hint, hint("esc", "for j/k")]
            });
        }
        if let Some(failure) = state.launch_failure() {
            let allow_retry = !failure.is_work_in_progress_refusal();
            return one(if state.input_mode == InputMode::Navigating {
                let mut hints = vec![hint("esc", "close")];
                if allow_retry {
                    hints.push(hint("⏎", "retry"));
                    hints.push(hint("⇥", "options"));
                }
                hints.push(hint("/", "type"));
                hints.push(hint("j k", "move"));
                hints
            } else if allow_retry {
                vec![
                    hint("⏎", "retry"),
                    hint("⇥", "options"),
                    hint("esc", "for j/k"),
                ]
            } else {
                vec![hint("esc", "for j/k")]
            });
        }
        if state
            .new_warning_ack_for(new_draft.and_then(|draft| draft.preview_key.as_ref()))
            .is_some()
        {
            return one(if state.input_mode == InputMode::Navigating {
                vec![
                    hint("esc", "close"),
                    hint("⏎", "launch anyway"),
                    hint("/", "type"),
                    hint("j k", "move"),
                ]
            } else {
                vec![hint("⏎", "launch anyway"), hint("esc", "for j/k")]
            });
        }
        let has_plan = new_draft.is_some_and(|draft| {
            matches!(
                draft.preview_state,
                PreviewViewState::Fresh | PreviewViewState::Error
            )
        });
        if state.input_mode == InputMode::Navigating {
            let mut hints = vec![
                hint("esc", "close"),
                hint("⏎", "launch"),
                hint("⇥", "options"),
            ];
            if has_plan {
                hints.push(hint("^o", "plan"));
            }
            hints.push(hint("/", "type"));
            hints.push(hint("j k", "move"));
            return one(hints);
        }
        let pin_word = if state.is_selected_pinned_with_draft(new_draft) {
            "unpin"
        } else {
            "pin"
        };
        let is_team = entries
            .get(state.selected)
            .is_some_and(|entry| matches!(entry.new_row, Some(NewRowRef::Team(_))));
        let is_recent = entries.get(state.selected).is_some_and(|entry| {
            matches!(
                entry.new_row,
                Some(NewRowRef::Pin(_) | NewRowRef::Recent(_))
            )
        });
        let mut hints = vec![
            hint("⏎", "launch"),
            hint("⇥", "options"),
            hint("⇧⇥", "prompt"),
        ];
        if has_plan {
            hints.push(hint("^o", "plan"));
        }
        if !is_team {
            hints.push(hint("^s", pin_word));
        }
        hints.push(hint("esc", "for j/k"));
        if is_recent {
            hints.push(hint("^x", "forget"));
        }
        return one(hints);
    }
    if state.mode() == Mode::Commands {
        let entry = entries.get(state.selected);
        let row = entry.and_then(|entry| entry.command_row.as_deref());
        let is_recent = row.is_some_and(super::commands::CommandRowData::is_recent);
        let has_args = entry.is_some_and(|entry| entry.continue_launch.is_none())
            && row.is_some_and(super::commands::CommandRowData::has_visible_args);
        if let Some(parsed) = command_parsed {
            match &parsed.status {
                CommandParseStatus::Pending { hint: pending } => {
                    let pending_hint = ("", Cow::Owned(pending.clone()));
                    return one(if state.input_mode == InputMode::Navigating {
                        vec![hint("esc", "close"), pending_hint, hint("/", "type")]
                    } else {
                        vec![pending_hint, hint("esc", "for j/k")]
                    });
                }
                CommandParseStatus::Error { .. } => {
                    let err_hint = ("", Cow::Borrowed("fix the arguments"));
                    return one(if state.input_mode == InputMode::Navigating {
                        vec![hint("esc", "close"), err_hint, hint("/", "type")]
                    } else {
                        vec![err_hint, hint("esc", "for j/k")]
                    });
                }
                CommandParseStatus::Ready | CommandParseStatus::MissingRequired { .. } => {}
            }
        }
        let enter: (&'static str, Cow<'static, str>) =
            if let Some(pending) = entry.and_then(|entry| entry.continue_launch.as_deref()) {
                if pending
                    .continue_plan()
                    .is_some_and(super::launch::ContinuePlan::is_reopen)
                {
                    hint("⏎", "reopen")
                } else {
                    hint("⏎", "continue")
                }
            } else if let Some(missing) = command_parsed
                .and_then(ParsedCommandLine::missing_required_label)
                .or_else(|| row.and_then(|r| r.missing_required.clone()))
            {
                ("⏎", Cow::Owned(format!("fill {missing}")))
            } else if let Some(row) = row {
                if matches!(row.kind, CommandRowKind::Setting(_)) {
                    hint("⏎", "choose")
                } else if matches!(row.kind, CommandRowKind::Reload) {
                    hint("⏎", "run")
                } else {
                    let run = command_parsed.map_or(row.run, |parsed| parsed.effective_run);
                    enter_hint_for_run(run, row.danger, || {
                        destructive_verb(row.entry, &row.path_display)
                    })
                }
            } else {
                hint("⏎", "run")
            };
        if state.input_mode == InputMode::Navigating {
            let mut hints = vec![hint("esc", "close"), enter];
            if has_args {
                hints.push(hint("⇥", "arguments"));
            }
            hints.push(hint("/", "type"));
            hints.push(hint("j k", "move"));
            if is_recent {
                hints.push(hint("^x", "forget"));
            }
            return one(hints);
        }
        let mut hints = vec![enter];
        if has_args {
            hints.push(hint("⇥", "arguments"));
        }
        hints.push(hint("esc", "for j/k"));
        if is_recent {
            hints.push(hint("^x", "forget"));
        }
        return one(hints);
    }
    if state.mode() == Mode::Keys {
        let enter = entries
            .get(state.selected)
            .and_then(|entry| entry.key_row.as_deref())
            .and_then(|row| match &row.kind {
                KeyRowKind::ReloadRow => Some(hint("⏎", "run")),
                KeyRowKind::RimzCommand { argv } | KeyRowKind::CustomRun { argv } => {
                    Some(enter_hint_for_key_argv(argv))
                }
                KeyRowKind::NativeRoomStyle => Some(hint("⏎", "choose")),
                KeyRowKind::PaletteTab { .. } => Some(hint("⏎", "open")),
                KeyRowKind::KeysHelp
                | KeyRowKind::MuxAction
                | KeyRowKind::ModeSwitch(_)
                | KeyRowKind::SidebarAction
                | KeyRowKind::CustomExcluded(_)
                | KeyRowKind::Family { .. } => None,
            });
        return one(if state.input_mode == InputMode::Navigating {
            let mut hints = vec![hint("esc", "close")];
            if let Some(enter) = enter {
                hints.push(enter);
            }
            hints.push(hint("/", "type"));
            hints.push(hint("j k", "move"));
            hints
        } else {
            let mut hints = Vec::new();
            if let Some(enter) = enter {
                hints.push(enter);
            }
            hints.push(hint("esc", "for j/k"));
            hints
        });
    }
    let closed_row = (state.mode() == Mode::Cards)
        .then(|| {
            entries
                .get(state.selected)
                .and_then(|entry| state.closed_entry_row(entry))
        })
        .flatten();
    let is_rowless_group = state.mode() == Mode::Cards
        && entries
            .get(state.selected)
            .is_some_and(|entry| entry.rowless_group.is_some());
    let enter = match state.mode() {
        Mode::Cards if closed_row.is_some() => match closed_row.and_then(|row| row.mute()) {
            Some(mute) => ("", Cow::Borrowed(mute.footer_hint())),
            None => hint("⏎", "reopen"),
        },
        Mode::Cards if is_rowless_group => hint("⏎", "open"),
        Mode::Cards => hint("⏎", "go to pane"),
        Mode::Commands => hint("⏎", "run"),
        Mode::New => hint("⏎", "launch"),
        Mode::Keys => hint("⏎", "run"),
    };
    one(if state.input_mode == InputMode::Navigating {
        let mut hints = vec![hint("esc", "close"), enter];
        if state.mode() == Mode::Cards {
            hints.push(hint("⇥", "actions"));
        }
        hints.push(hint("/", "type"));
        hints.push(hint("j k", "move"));
        hints
    } else if state.mode() == Mode::Cards {
        vec![enter, hint("⇥", "actions"), hint("esc", "for j/k")]
    } else {
        vec![enter, hint("esc", "for j/k")]
    })
}

fn hints_display_width<K: AsRef<str>, V: AsRef<str>>(hints: &[(K, V)]) -> usize {
    let items: usize = hints
        .iter()
        .map(|(key, word)| {
            let key = key.as_ref();
            let word = word.as_ref();
            if key.is_empty() {
                UnicodeWidthStr::width(word)
            } else {
                UnicodeWidthStr::width(key) + 1 + UnicodeWidthStr::width(word)
            }
        })
        .sum();
    items + hints.len().saturating_sub(1) * 2
}

pub(super) fn cut_to_width(chars: impl Iterator<Item = char>, max_width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in chars {
        let w = ch.width().unwrap_or(0);
        if used + w > max_width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

fn cut_prompt_to_width(
    cmd: &str,
    prompt: Option<(&str, &str)>,
    max_width: usize,
) -> Option<String> {
    if UnicodeWidthStr::width(cmd) <= max_width {
        return None;
    }
    let (prefix, value) = prompt?;
    let prefix_w = UnicodeWidthStr::width(prefix);
    let avail = max_width.checked_sub(prefix_w)?;
    let mut best: Option<String> = None;
    let mut kept = String::new();
    let mut kept_w = 0usize;
    let mut candidate = String::new();
    for ch in std::iter::once(None).chain(value.chars().map(Some)) {
        if let Some(ch) = ch {
            let w = ch.width().unwrap_or(0);
            if kept_w + w + 1 > avail {
                break;
            }
            kept.push(ch);
            kept_w += w;
        }
        candidate.clear();
        candidate.push_str(&kept);
        candidate.push('…');
        let quoted = quote_word(&candidate);
        if UnicodeWidthStr::width(quoted.as_str()) <= avail {
            best = Some(format!("{prefix}{quoted}"));
        } else {
            break;
        }
    }
    best
}

fn collapse_prompt(cmd: &str, prompt: Option<(&str, &str)>) -> String {
    if let Some((prefix, _)) = prompt {
        let collapsed = format!("{prefix}{}", quote_word("…"));
        if UnicodeWidthStr::width(collapsed.as_str()) < UnicodeWidthStr::width(cmd) {
            return collapsed;
        }
    }
    cmd.to_owned()
}

fn cut_target_after_verb(cmd: &str, max_width: usize) -> Option<String> {
    if max_width < 2 {
        return None;
    }
    let after_rimz = cmd.strip_prefix("$ rimz ")?;
    let mut words = after_rimz.split_whitespace();
    let subcmd = words.next()?;
    let verb = words.next()?;
    let target = words.next()?;
    let rest_after_target = words.next();
    let is_target_token =
        target.starts_with('@') || target.starts_with("tmux:") || target.starts_with("zellij:");
    if !is_target_token && rest_after_target.is_some() {
        return None;
    }
    let verb_end_prefix = format!("$ rimz {subcmd} {verb}");
    let verb_w = UnicodeWidthStr::width(verb_end_prefix.as_str());
    let left_budget = (max_width - 1) / 2;
    if left_budget >= verb_w || verb_w >= max_width {
        return None;
    }
    let mut kept = cut_to_width(cmd.chars(), max_width - 1);
    while kept.ends_with(' ') {
        kept.pop();
    }
    kept.push('…');
    Some(kept)
}

fn fit_footer_command(cmd: &str, prompt: Option<(&str, &str)>, max_width: usize) -> String {
    if UnicodeWidthStr::width(cmd) <= max_width {
        return cmd.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if let Some(cut) = cut_prompt_to_width(cmd, prompt, max_width) {
        return cut;
    }
    let collapsed = collapse_prompt(cmd, prompt);
    if let Some(cut) = cut_target_after_verb(&collapsed, max_width) {
        return cut;
    }
    truncate_middle(&collapsed, max_width)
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
    let mut out = cut_to_width(text.chars(), left_budget);
    out.push('…');
    let right = cut_to_width(text.chars().rev(), right_budget);
    out.extend(right.chars().rev());
    out
}

pub(super) struct StyledSeg<'a> {
    pub(super) text: &'a str,
    pub(super) style: Style,
    pub(super) match_style: Option<Style>,
    pub(super) indices: &'a [usize],
}

impl<'a> StyledSeg<'a> {
    pub(super) fn plain(text: &'a str, style: Style) -> Self {
        Self {
            text,
            style,
            match_style: None,
            indices: &[],
        }
    }

    pub(super) fn highlighted(
        text: &'a str,
        style: Style,
        match_style: Style,
        indices: &'a [usize],
    ) -> Self {
        Self {
            text,
            style,
            match_style: Some(match_style),
            indices,
        }
    }
}

pub(super) fn put_char(buf: &mut Buffer, x: u16, y: u16, ch: char, style: Style) {
    put_symbol(
        buf,
        x,
        y,
        ch.encode_utf8(&mut [0; 4]),
        ch.width().unwrap_or(0),
        style,
    );
}

fn put_symbol(buf: &mut Buffer, x: u16, y: u16, symbol: &str, w: usize, style: Style) {
    if x < buf.area.x || x >= buf.area.right() || y < buf.area.y || y >= buf.area.bottom() {
        return;
    }
    if w == 0 || x + w as u16 > buf.area.right() {
        return;
    }
    buf[(x, y)].set_symbol(symbol).set_style(style);
    for dx in 1..w {
        buf[(x + dx as u16, y)].set_symbol("").set_style(style);
    }
}

pub(super) fn put_str(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_x: u16,
    text: &str,
    style: Style,
) -> u16 {
    let limit = max_x.min(buf.area.right());
    if x < buf.area.x || x >= limit || y < buf.area.y || y >= buf.area.bottom() {
        return x;
    }
    buf.set_stringn(x, y, text, usize::from(limit - x), style).0
}

pub(super) fn put_truncated(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_width: usize,
    text: &str,
    style: Style,
) -> u16 {
    put_styled_segments(
        buf,
        x,
        y,
        max_width,
        &[StyledSeg::plain(text, style)],
        style,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "draws one highlighted run at a cell coordinate"
)]
pub(super) fn put_highlighted(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_width: usize,
    text: &str,
    base_style: Style,
    match_style: Style,
    indices: &[usize],
) -> u16 {
    put_styled_segments(
        buf,
        x,
        y,
        max_width,
        &[StyledSeg::highlighted(
            text,
            base_style,
            match_style,
            indices,
        )],
        base_style,
    )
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
    let mut prev_x: Option<u16> = None;
    'outer: for seg in segments {
        let mut hi = 0usize;
        for (chars, cluster) in grapheme_clusters(seg.text) {
            let w = UnicodeWidthStr::width(cluster);
            if w == 0 {
                if let Some(px) = prev_x {
                    let mut combined = buf[(px, y)].symbol().to_owned();
                    combined.push_str(cluster);
                    buf[(px, y)].set_symbol(&combined);
                }
                continue;
            }
            if used + w > budget {
                break 'outer;
            }
            while hi < seg.indices.len() && seg.indices[hi] < chars.start {
                hi += 1;
            }
            let style = if hi < seg.indices.len() && seg.indices[hi] < chars.end {
                seg.match_style.unwrap_or(seg.style)
            } else {
                seg.style
            };
            let drawn = x >= buf.area.x && x + w as u16 <= buf.area.right();
            put_symbol(buf, x, y, cluster, w, style);
            prev_x = drawn.then_some(x);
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
    text.split('\n')
        .flat_map(|paragraph| {
            wrap_styled_paragraph(paragraph, &[], max_width, |t, _| vec![(t, false)])
        })
        .map(|line| line.into_iter().map(|(text, _)| text).collect())
        .collect()
}

pub(super) fn wrap_backtick_lines(
    paragraph: &str,
    literals: &[String],
    max_width: usize,
) -> Vec<Vec<(String, bool)>> {
    let literals = literal_ranges(paragraph, literals);
    wrap_styled_paragraph(paragraph, &literals, max_width, backtick_segments)
}

fn literal_ranges(paragraph: &str, literals: &[String]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = literals
        .iter()
        .filter(|literal| !literal.is_empty())
        .flat_map(|literal| {
            paragraph
                .match_indices(literal.as_str())
                .map(|(at, found)| at..at + found.len())
        })
        .collect();
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn backtick_segments<'a>(token: &'a str, literals: &[Range<usize>]) -> Vec<(&'a str, bool)> {
    let mut out = Vec::new();
    let mut idx = 0;
    for literal in literals {
        out.extend(markup_segments(&token[idx..literal.start]));
        out.push((&token[literal.clone()], false));
        idx = literal.end;
    }
    out.extend(markup_segments(&token[idx..]));
    out
}

fn markup_segments(token: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < token.len() {
        let Some(offset) = token[idx..].find('`') else {
            out.push((&token[idx..], false));
            break;
        };
        if offset > 0 {
            out.push((&token[idx..idx + offset], false));
        }
        let tick = idx + offset;
        let after = tick + 1;
        if let Some(rel) = token[after..].find('`')
            && rel > 0
        {
            out.push((&token[after..after + rel], true));
            idx = after + rel + 1;
        } else {
            out.push((&token[tick..after], false));
            idx = after;
        }
    }
    out
}

fn wrap_styled_paragraph<'a, F>(
    paragraph: &'a str,
    literals: &[Range<usize>],
    max_width: usize,
    mut token_segments: F,
) -> Vec<Vec<(String, bool)>>
where
    F: FnMut(&'a str, &[Range<usize>]) -> Vec<(&'a str, bool)>,
{
    if max_width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = Vec::new();
    let mut current_w = 0usize;
    for span in wrap_token_spans(paragraph, literals) {
        let local: Vec<Range<usize>> = literals
            .iter()
            .filter(|literal| literal.start < span.end && span.start < literal.end)
            .map(|literal| {
                literal.start.max(span.start) - span.start..literal.end.min(span.end) - span.start
            })
            .collect();
        let token = token_segments(&paragraph[span], &local);
        let token_w: usize = token
            .iter()
            .map(|(text, _)| UnicodeWidthStr::width(*text))
            .sum();
        let has_ws = token
            .iter()
            .any(|(text, _)| text.chars().any(char::is_whitespace));
        if token_w <= max_width || !has_ws {
            push_styled_wrap_unit(&mut lines, &mut current, &mut current_w, &token, max_width);
        } else {
            let mut sub = Vec::new();
            for (text, bold) in token {
                let mut rest = text;
                while !rest.is_empty() {
                    let trimmed = rest.trim_start_matches(char::is_whitespace);
                    if trimmed.len() < rest.len() && !sub.is_empty() {
                        push_styled_wrap_unit(
                            &mut lines,
                            &mut current,
                            &mut current_w,
                            &sub,
                            max_width,
                        );
                        sub.clear();
                    }
                    let word_end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
                    if word_end > 0 {
                        sub.push((&trimmed[..word_end], bold));
                    }
                    rest = &trimmed[word_end..];
                }
            }
            if !sub.is_empty() {
                push_styled_wrap_unit(&mut lines, &mut current, &mut current_w, &sub, max_width);
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(super) fn split_wrap_tokens(paragraph: &str) -> Vec<&str> {
    wrap_token_spans(paragraph, &[])
        .into_iter()
        .map(|span| &paragraph[span])
        .collect()
}

fn wrap_token_spans(paragraph: &str, literals: &[Range<usize>]) -> Vec<Range<usize>> {
    let markup_tick = |at: usize| !literals.iter().any(|literal| literal.contains(&at));
    let mut tokens = Vec::new();
    let mut idx = 0;
    while idx < paragraph.len() {
        while let Some(ch) = paragraph[idx..].chars().next()
            && ch.is_whitespace()
        {
            idx += ch.len_utf8();
        }
        if idx >= paragraph.len() {
            break;
        }
        let start = idx;
        let mut in_backticks = false;
        while let Some(ch) = paragraph[idx..].chars().next() {
            if ch == '`' && markup_tick(idx) {
                let after = idx + ch.len_utf8();
                if in_backticks {
                    in_backticks = false;
                } else if paragraph[after..]
                    .match_indices('`')
                    .any(|(at, _)| markup_tick(after + at))
                {
                    in_backticks = true;
                }
            } else if ch.is_whitespace() && !in_backticks {
                break;
            }
            idx += ch.len_utf8();
        }
        tokens.push(start..idx);
    }
    tokens
}

fn push_styled_seg(line: &mut Vec<(String, bool)>, text: &str, bold: bool) {
    if text.is_empty() {
        return;
    }
    if let Some((last_text, last_bold)) = line.last_mut()
        && *last_bold == bold
    {
        last_text.push_str(text);
    } else {
        line.push((text.to_owned(), bold));
    }
}

fn push_styled_wrap_unit(
    lines: &mut Vec<Vec<(String, bool)>>,
    current: &mut Vec<(String, bool)>,
    current_w: &mut usize,
    unit: &[(&str, bool)],
    max_width: usize,
) {
    let unit_w: usize = unit
        .iter()
        .map(|(text, _)| UnicodeWidthStr::width(*text))
        .sum();
    if !current.is_empty() {
        if *current_w + 1 + unit_w <= max_width {
            push_styled_seg(current, " ", false);
            for &(text, bold) in unit {
                push_styled_seg(current, text, bold);
            }
            *current_w += 1 + unit_w;
            return;
        }
        lines.push(std::mem::take(current));
        *current_w = 0;
    }
    if unit_w <= max_width {
        for &(text, bold) in unit {
            push_styled_seg(current, text, bold);
        }
        *current_w = unit_w;
    } else {
        push_broken_styled_unit(lines, current, current_w, unit, max_width);
    }
}

fn push_broken_styled_unit(
    lines: &mut Vec<Vec<(String, bool)>>,
    current: &mut Vec<(String, bool)>,
    current_w: &mut usize,
    unit: &[(&str, bool)],
    max_width: usize,
) {
    let mut buf = [0u8; 4];
    for &(text, bold) in unit {
        for ch in text.chars() {
            let w = ch.width().unwrap_or(0);
            if *current_w + w > max_width && !current.is_empty() {
                lines.push(std::mem::take(current));
                *current_w = 0;
            }
            push_styled_seg(current, ch.encode_utf8(&mut buf), bold);
            *current_w += w;
        }
    }
}

pub(super) fn wrap_lines_capped(text: &str, max_width: usize, max_lines: usize) -> Vec<String> {
    let mut lines = wrap_lines(text, max_width);
    if lines.len() <= max_lines {
        return lines;
    }
    lines.truncate(max_lines);
    if let Some(last) = lines.last_mut() {
        let cut = cut_to_width(last.chars(), max_width.saturating_sub(1));
        *last = format!("{}…", cut.trim_end());
    }
    lines
}
