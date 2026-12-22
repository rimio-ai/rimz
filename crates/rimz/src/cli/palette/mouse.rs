use std::ops::Range;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;
use rimz::config::quick::QuickValue;

use super::Mode;
use super::actions::TargetActionKind;
use super::command_form::{CommandFormFieldId, CommandPickerOptionId};
use super::launch::ContinueSeatId;
use super::model::{AskChoice, InputMode, PaletteDraft, RefusalOption};
use super::output::OutputViewState;
use super::picker::{FormField, PickerChoice};
use super::prompt_editor::PromptHistoryId;

pub(super) const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(500);
pub(super) const CLICK_GUARD: Duration = Duration::from_millis(400);

#[derive(Clone, Debug)]
pub(super) struct ClickGuard {
    pub(super) until: Instant,
    pub(super) hits: FrameHits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LastClick {
    pub(super) at: Instant,
    pub(super) row_id: RowHitId,
}

#[derive(Clone)]
pub(super) struct TabSnapshot {
    pub(super) query: String,
    pub(super) cursor: usize,
    pub(super) selected_id: Option<String>,
    pub(super) scroll: usize,
    pub(super) input_scroll: usize,
    pub(super) input_mode: InputMode,
    pub(super) repeat_args: Option<Vec<String>>,
    pub(super) prefer_team_on_new: bool,
    pub(super) seeded_room_checkout: bool,
    pub(super) live_draft: Option<PaletteDraft>,
    pub(super) finished_output: Option<Box<OutputViewState>>,
}

#[derive(Clone, Default)]
pub(super) struct TabMemory {
    cards: Option<TabSnapshot>,
    new: Option<TabSnapshot>,
    commands: Option<TabSnapshot>,
    keys: Option<TabSnapshot>,
}

impl TabMemory {
    fn slot(&self, mode: Mode) -> &Option<TabSnapshot> {
        match mode {
            Mode::Cards => &self.cards,
            Mode::New => &self.new,
            Mode::Commands => &self.commands,
            Mode::Keys => &self.keys,
        }
    }

    fn slot_mut(&mut self, mode: Mode) -> &mut Option<TabSnapshot> {
        match mode {
            Mode::Cards => &mut self.cards,
            Mode::New => &mut self.new,
            Mode::Commands => &mut self.commands,
            Mode::Keys => &mut self.keys,
        }
    }

    pub(super) fn get(&self, mode: Mode) -> Option<&TabSnapshot> {
        self.slot(mode).as_ref()
    }

    pub(super) fn save(&mut self, mode: Mode, snapshot: TabSnapshot) {
        *self.slot_mut(mode) = Some(snapshot);
    }

    pub(super) fn take(&mut self, mode: Mode) -> Option<TabSnapshot> {
        self.slot_mut(mode).take()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TabHit {
    pub(super) y: u16,
    pub(super) columns: Range<u16>,
    pub(super) mode: Mode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BreadcrumbTarget {
    OutputClearFind,
    OutputClose,
    OutputCloseToAgents,
    CloseCardActions,
    CloseContinueOutcome,
    ClosePlan,
    ClosePromptEditor,
    ClosePromptHistoryToEditor,
    ClosePromptHistoryToList,
    CloseSettingPicker,
    CloseCommandField,
    CloseNewField,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BreadcrumbHit {
    pub(super) y: u16,
    pub(super) columns: Range<u16>,
    pub(super) target: BreadcrumbTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RowHitId {
    Entry(String),
    NewPicker(FormField, PickerChoice),
    CommandPicker(CommandFormFieldId, CommandPickerOptionId),
    SettingPicker(&'static str, QuickValue),
    CardAction(TargetActionKind),
    LaunchAsk(AskChoice),
    LaunchRefused(RefusalOption),
    ContinueOutcome(ContinueSeatId),
    PromptHistory(PromptHistoryId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListRowHit {
    pub(super) y: u16,
    pub(super) columns: Range<u16>,
    pub(super) id: RowHitId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FormRowTarget {
    NewField(FormField),
    CommandField(CommandFormFieldId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormRowHit {
    pub(super) rows: Range<u16>,
    pub(super) columns: Range<u16>,
    pub(super) target: FormRowTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StripHit {
    pub(super) rect: Rect,
    pub(super) opens_tab: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WheelZoneKind {
    List,
    OutputView,
    PlanView,
    PromptEditor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WheelZone {
    pub(super) rect: Rect,
    pub(super) kind: WheelZoneKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InputFieldHit {
    pub(super) rect: Rect,
    pub(super) text_x: u16,
    pub(super) cursor_x: Option<u16>,
    pub(super) scroll: usize,
    pub(super) nav_trimmed_leading_space: bool,
}

impl InputFieldHit {
    pub(super) fn plain(rect: Rect) -> Self {
        Self {
            rect,
            text_x: rect.x,
            cursor_x: None,
            scroll: 0,
            nav_trimmed_leading_space: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HitTarget {
    Tab(Mode),
    Breadcrumb(BreadcrumbTarget),
    InputField { hit: InputFieldHit, x: u16 },
    Row(RowHitId),
    FormRow(FormRowTarget),
    Strip,
    PromptEditor { col: u16, row: u16 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct FrameHits {
    pub(super) size: (u16, u16),
    pub(super) tabs: Vec<TabHit>,
    pub(super) breadcrumbs: Vec<BreadcrumbHit>,
    pub(super) input_field: Option<InputFieldHit>,
    pub(super) list_rows: Vec<ListRowHit>,
    pub(super) form_rows: Vec<FormRowHit>,
    pub(super) strip: Option<StripHit>,
    pub(super) wheel_zones: Vec<WheelZone>,
    pub(super) prompt_text_rect: Option<Rect>,
}

impl FrameHits {
    pub(super) fn for_area(area: Rect) -> Self {
        Self {
            size: (area.width, area.height),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.tabs.is_empty()
            && self.breadcrumbs.is_empty()
            && self.input_field.is_none()
            && self.list_rows.is_empty()
            && self.form_rows.is_empty()
            && self.strip.is_none()
            && self.wheel_zones.is_empty()
            && self.prompt_text_rect.is_none()
    }

    pub(super) fn hit_at(&self, x: u16, y: u16) -> Option<HitTarget> {
        for tab in &self.tabs {
            if tab.y == y && tab.columns.contains(&x) {
                return Some(HitTarget::Tab(tab.mode));
            }
        }
        for crumb in &self.breadcrumbs {
            if crumb.y == y && crumb.columns.contains(&x) {
                return Some(HitTarget::Breadcrumb(crumb.target));
            }
        }
        if let Some(hit) = self.input_field
            && rect_contains(hit.rect, x, y)
        {
            return Some(HitTarget::InputField { hit, x });
        }
        for row in &self.list_rows {
            if row.y == y && row.columns.contains(&x) {
                return Some(HitTarget::Row(row.id.clone()));
            }
        }
        for row in &self.form_rows {
            if row.rows.contains(&y) && row.columns.contains(&x) {
                return Some(HitTarget::FormRow(row.target.clone()));
            }
        }
        if let Some(strip) = self.strip
            && strip.opens_tab
            && rect_contains(strip.rect, x, y)
        {
            return Some(HitTarget::Strip);
        }
        if let Some(rect) = self.prompt_text_rect
            && rect_contains(rect, x, y)
        {
            return Some(HitTarget::PromptEditor {
                col: x - rect.x,
                row: y - rect.y,
            });
        }
        None
    }

    pub(super) fn wheel_zone_at(&self, x: u16, y: u16) -> Option<WheelZoneKind> {
        self.wheel_zones
            .iter()
            .find(|zone| rect_contains(zone.rect, x, y))
            .map(|zone| zone.kind)
    }

    pub(super) fn content_moved_before(&self, next: &Self) -> bool {
        self.list_rows != next.list_rows || self.form_rows != next.form_rows
    }
}

pub(super) fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
}
