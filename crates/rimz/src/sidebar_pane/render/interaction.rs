//! Typed hit geometry emitted with each painted frame.

use std::ops::Range;

use ratatui::text::Line;

use super::SectionLabel;
use crate::sidebar_pane::view::BodyFilter;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) enum HitTarget {
    Row(usize),
    SubAgentPane(crate::ids::PaneId),
    /// A paneless reopenable launched child or closed reopenable launched agent; activating
    /// it runs `rimz agents resume <id>`.
    ReopenSubAgent(String),
    /// The `▸ +N done` / `+M more` line of an open delegation section: shows ten
    /// more of its finished entries. `pages` is the record activating it stores, read from
    /// the paint that drew it.
    PageDelegation {
        row: String,
        pages: super::DelegationPages,
    },
    ProviderTab(crate::ids::LoginKey),
    BodyFilter(BodyFilter),
    ToggleGroup(String),
    ExpandGroup {
        key: String,
        row: String,
    },
    ToggleInactive,
    MoreInactive,
    /// A delegation header click; `open` is the state the click sets.
    ToggleDelegation {
        row: String,
        open: bool,
    },
    UnreadBanner,
    FocusMarker,
    Hyperlink(String),
}

/// Half-open display-cell region.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::sidebar_pane) struct HitRegion {
    pub(in crate::sidebar_pane) rows: Range<usize>,
    pub(in crate::sidebar_pane) columns: Range<u16>,
    pub(in crate::sidebar_pane) target: HitTarget,
}

impl HitRegion {
    pub(in crate::sidebar_pane) fn line(
        line: usize,
        columns: Range<u16>,
        target: HitTarget,
    ) -> Self {
        Self {
            rows: line..line.saturating_add(1),
            columns,
            target,
        }
    }

    #[cfg(test)]
    pub(in crate::sidebar_pane) fn whole_line(line: usize, target: HitTarget) -> Self {
        Self::line(line, 0..u16::MAX, target)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::sidebar_pane) struct FrameInteractions {
    row_by_line: Vec<Option<usize>>,
    regions: Vec<HitRegion>,
}

impl FrameInteractions {
    #[cfg(test)]
    pub(in crate::sidebar_pane) fn from_parts(
        row_by_line: Vec<Option<usize>>,
        regions: Vec<HitRegion>,
    ) -> Self {
        Self {
            row_by_line,
            regions,
        }
    }

    pub(in crate::sidebar_pane) fn target_at(&self, column: u16, row: u16) -> Option<HitTarget> {
        let row = usize::from(row);
        self.regions
            .iter()
            .filter(|region| region.rows.contains(&row) && region.columns.contains(&column))
            .map(|region| region.target.clone())
            .chain(
                self.row_by_line
                    .get(row)
                    .copied()
                    .flatten()
                    .map(HitTarget::Row),
            )
            .min_by_key(target_precedence)
    }

    pub(in crate::sidebar_pane) fn hyperlinks(
        &self,
    ) -> impl Iterator<Item = (&Range<usize>, &Range<u16>, &str)> {
        self.regions
            .iter()
            .filter_map(|region| match &region.target {
                HitTarget::Hyperlink(url) => Some((&region.rows, &region.columns, url.as_str())),
                _ => None,
            })
    }

    pub(in crate::sidebar_pane) fn visible_row_span(&self) -> Option<(usize, usize)> {
        let mut rows = self.row_by_line.iter().flatten().copied();
        let first = rows.next()?;
        Some((first, rows.fold(first, |_, row| row)))
    }

    pub(super) fn row_map(&self) -> &[Option<usize>] {
        &self.row_by_line
    }

    pub(super) fn target_rows(&self, target: impl Fn(&HitTarget) -> bool) -> Option<Range<usize>> {
        let mut rows = self
            .regions
            .iter()
            .filter(|region| target(&region.target))
            .map(|region| &region.rows);
        let first = rows.next()?.clone();
        Some(rows.fold(first, |span, rows| {
            span.start.min(rows.start)..span.end.max(rows.end)
        }))
    }

    /// The record the pager of card `row` stores when activated, while these interactions hold
    /// its line.
    pub(in crate::sidebar_pane) fn delegation_pager(
        &self,
        row: &str,
    ) -> Option<super::DelegationPages> {
        self.regions.iter().find_map(|region| match &region.target {
            HitTarget::PageDelegation {
                row: painted,
                pages,
            } if painted == row => Some(*pages),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(in crate::sidebar_pane) fn row_at_line(&self, line: usize) -> Option<usize> {
        self.row_by_line.get(line).copied().flatten()
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(in crate::sidebar_pane) fn line_for_row(&self, ordinal: usize) -> Option<usize> {
        self.row_by_line
            .iter()
            .position(|row| *row == Some(ordinal))
    }

    #[cfg(test)]
    pub(in crate::sidebar_pane) fn line_count(&self) -> usize {
        self.row_by_line.len()
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(in crate::sidebar_pane) fn line_for_target(
        &self,
        target: &HitTarget,
    ) -> Option<(u16, u16)> {
        self.regions.iter().find_map(|region| {
            (&region.target == target).then(|| {
                (
                    region.columns.start,
                    u16::try_from(region.rows.start).unwrap_or(u16::MAX),
                )
            })
        })
    }

    #[cfg(test)]
    pub(in crate::sidebar_pane) fn regions(&self) -> &[HitRegion] {
        &self.regions
    }

    fn translate(&mut self, rows: usize, columns: u16) {
        for region in &mut self.regions {
            region.rows =
                region.rows.start.saturating_add(rows)..region.rows.end.saturating_add(rows);
            region.columns = region.columns.start.saturating_add(columns)
                ..region.columns.end.saturating_add(columns);
        }
    }

    fn windowed(mut self, start: usize, len: usize) -> Self {
        let end = start.saturating_add(len).min(self.row_by_line.len());
        self.row_by_line.truncate(end);
        self.row_by_line.drain(..start.min(end));
        let regions = self
            .regions
            .into_iter()
            .filter_map(|region| {
                let clipped_start = region.rows.start.max(start);
                let clipped_end = region.rows.end.min(end);
                (clipped_start < clipped_end).then(|| HitRegion {
                    rows: clipped_start - start..clipped_end - start,
                    columns: region.columns,
                    target: region.target,
                })
            })
            .collect();
        Self {
            row_by_line: self.row_by_line,
            regions,
        }
    }

    fn append(&mut self, other: Self) {
        let row_offset = self.row_by_line.len();
        let mut other = other;
        other.translate(row_offset, 0);
        self.row_by_line.extend(other.row_by_line);
        self.regions.extend(other.regions);
    }
}

fn target_precedence(target: &HitTarget) -> u8 {
    match target {
        HitTarget::ProviderTab(_) => 0,
        HitTarget::BodyFilter(_) => 1,
        HitTarget::UnreadBanner | HitTarget::FocusMarker => 2,
        HitTarget::SubAgentPane(_)
        | HitTarget::ReopenSubAgent(_)
        | HitTarget::PageDelegation { .. }
        | HitTarget::ToggleGroup(_)
        | HitTarget::ExpandGroup { .. }
        | HitTarget::ToggleInactive
        | HitTarget::MoreInactive
        | HitTarget::ToggleDelegation { .. } => 3,
        HitTarget::Row(_) => 4,
        HitTarget::Hyperlink(_) => 5,
    }
}

/// Lines and their geometry, transformed together during three-zone compose.
#[derive(Default)]
pub(super) struct RenderedBlock {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) sections: Vec<SectionLabel>,
    pub(super) interactions: FrameInteractions,
    pub(super) card_starts: Vec<(usize, usize)>,
}

impl RenderedBlock {
    pub(super) fn from_parts(
        lines: Vec<Line<'static>>,
        row_by_line: Vec<Option<usize>>,
        regions: Vec<HitRegion>,
    ) -> Self {
        debug_assert_eq!(lines.len(), row_by_line.len());
        let mut block = Self {
            lines: Vec::with_capacity(lines.len()),
            sections: Vec::with_capacity(lines.len()),
            interactions: FrameInteractions::default(),
            card_starts: Vec::new(),
        };
        for (line, row) in lines.into_iter().zip(row_by_line) {
            match row {
                Some(ordinal) => block.push_row(line, ordinal),
                None => block.push_inert(line),
            }
        }
        block.interactions.regions = regions;
        block.assert_shape();
        block
    }

    fn push(&mut self, line: Line<'static>, ordinal: Option<usize>) {
        self.lines.push(line);
        self.sections.push(SectionLabel::default());
        self.interactions.row_by_line.push(ordinal);
        self.assert_shape();
    }

    fn push_row(&mut self, line: Line<'static>, ordinal: usize) {
        self.push(line, Some(ordinal));
    }

    pub(super) fn replace_line_with_target(
        &mut self,
        row: usize,
        line: Line<'static>,
        target: HitTarget,
    ) {
        self.lines[row] = line;
        self.interactions.row_by_line[row] = None;
        let mut tails = Vec::new();
        for region in &mut self.interactions.regions {
            if !region.rows.contains(&row) {
                continue;
            }
            if region.rows.end > row + 1 {
                tails.push(HitRegion {
                    rows: row + 1..region.rows.end,
                    ..region.clone()
                });
            }
            region.rows.end = row;
        }
        self.interactions
            .regions
            .retain(|region| !region.rows.is_empty());
        self.interactions.regions.extend(tails);
        self.interactions
            .regions
            .push(HitRegion::line(row, 0..u16::MAX, target));
    }

    pub(super) fn push_inert(&mut self, line: Line<'static>) {
        self.push(line, None);
    }

    pub(super) fn push_with_regions(
        &mut self,
        line: Line<'static>,
        ordinal: Option<usize>,
        regions: impl IntoIterator<Item = (Range<u16>, HitTarget)>,
    ) {
        let row = self.lines.len();
        self.push(line, ordinal);
        self.interactions.regions.extend(
            regions
                .into_iter()
                .map(|(columns, target)| HitRegion::line(row, columns, target)),
        );
        self.assert_shape();
    }

    pub(super) fn push_target(&mut self, line: Line<'static>, target: HitTarget) {
        self.push_with_regions(line, None, [(0..u16::MAX, target)]);
    }

    pub(super) fn extend_inert(&mut self, lines: impl IntoIterator<Item = Line<'static>>) {
        for line in lines {
            self.push_inert(line);
        }
    }

    pub(super) fn map_lines(&mut self, mut map: impl FnMut(Line<'static>) -> Line<'static>) {
        for line in &mut self.lines {
            *line = map(std::mem::take(line));
        }
        self.assert_shape();
    }

    pub(super) fn tag(&mut self, section: &str) {
        for label in &mut self.sections {
            if label.as_str().is_empty() {
                label.0 = section.to_owned();
            }
        }
    }

    pub(super) fn translate_columns(&mut self, columns: u16) {
        self.interactions.translate(0, columns);
    }

    pub(super) fn append(&mut self, other: Self) {
        let offset = self.lines.len();
        self.card_starts.extend(
            other
                .card_starts
                .into_iter()
                .map(|(ordinal, line)| (ordinal, line + offset)),
        );
        self.interactions.append(other.interactions);
        self.lines.extend(other.lines);
        self.sections.extend(other.sections);
        self.assert_shape();
    }

    pub(super) fn window(mut self, start: usize, len: usize) -> Self {
        let end = start.saturating_add(len).min(self.lines.len());
        self.lines.truncate(end);
        self.lines.drain(..start.min(end));
        self.sections.truncate(end);
        self.sections.drain(..start.min(end));
        let block = Self {
            lines: self.lines,
            sections: self.sections,
            interactions: self.interactions.windowed(start, len),
            card_starts: self
                .card_starts
                .into_iter()
                .filter(|&(_, line)| (start..end).contains(&line))
                .map(|(ordinal, line)| (ordinal, line - start))
                .collect(),
        };
        block.assert_shape();
        block
    }

    fn assert_shape(&self) {
        debug_assert_eq!(self.lines.len(), self.interactions.row_by_line.len());
        debug_assert_eq!(self.lines.len(), self.sections.len());
        debug_assert!(
            self.interactions
                .regions
                .iter()
                .all(|region| region.rows.end <= self.lines.len())
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentStatus;

    #[test]
    fn child_pane_target_outranks_its_card_row() {
        let child = crate::ids::PaneId::from_parts(crate::MuxName::Zellij, "terminal_child");
        let interactions = FrameInteractions::from_parts(
            vec![Some(0)],
            vec![
                HitRegion::whole_line(0, HitTarget::Row(0)),
                HitRegion::whole_line(0, HitTarget::SubAgentPane(child.clone())),
            ],
        );
        assert_eq!(
            interactions.target_at(53, 0),
            Some(HitTarget::SubAgentPane(child))
        );
    }

    #[test]
    fn target_precedence_is_explicit_before_row_fallback() {
        let regions = vec![
            HitRegion::whole_line(0, HitTarget::ToggleGroup("group".to_owned())),
            HitRegion::line(
                0,
                0..4,
                HitTarget::Hyperlink("https://example.test/pull/91".to_owned()),
            ),
            HitRegion::whole_line(0, HitTarget::UnreadBanner),
            HitRegion::line(
                0,
                0..4,
                HitTarget::BodyFilter(BodyFilter::Status(AgentStatus::Failed)),
            ),
            HitRegion::line(
                0,
                0..4,
                HitTarget::ProviderTab("codex@default".parse().unwrap()),
            ),
        ];
        let interactions = FrameInteractions::from_parts(vec![Some(9)], regions);

        assert_eq!(
            interactions.target_at(0, 0),
            Some(HitTarget::ProviderTab("codex@default".parse().unwrap()))
        );
        assert_eq!(
            FrameInteractions::from_parts(
                vec![Some(9)],
                vec![
                    HitRegion::whole_line(0, HitTarget::ToggleGroup("group".to_owned())),
                    HitRegion::whole_line(0, HitTarget::UnreadBanner),
                ],
            )
            .target_at(20, 0),
            Some(HitTarget::UnreadBanner)
        );
        assert_eq!(
            FrameInteractions::from_parts(vec![Some(9)], Vec::new()).target_at(20, 0),
            Some(HitTarget::Row(9))
        );
        assert_eq!(
            FrameInteractions::from_parts(
                vec![Some(9)],
                vec![HitRegion::line(
                    0,
                    0..4,
                    HitTarget::Hyperlink("https://example.test/pull/91".to_owned()),
                )],
            )
            .target_at(0, 0),
            Some(HitTarget::Row(9)),
            "a hyperlink does not shadow the row click"
        );
    }

    #[test]
    fn append_and_window_transform_lines_and_targets_together() {
        let mut top = RenderedBlock::from_parts(
            vec![Line::from("top")],
            vec![None],
            vec![HitRegion::line(
                0,
                2..5,
                HitTarget::ProviderTab("top@default".parse().unwrap()),
            )],
        );
        let body = RenderedBlock::from_parts(
            vec![Line::from("row-3"), Line::from("row-4")],
            vec![Some(3), Some(4)],
            vec![HitRegion {
                rows: 0..2,
                columns: 0..u16::MAX,
                target: HitTarget::ToggleGroup("body".to_owned()),
            }],
        );
        top.append(body);

        assert_eq!(
            top.interactions.target_at(2, 0),
            Some(HitTarget::ProviderTab("top@default".parse().unwrap()))
        );
        assert_eq!(
            top.interactions.target_at(0, 1),
            Some(HitTarget::ToggleGroup("body".to_owned()))
        );
        assert_eq!(top.interactions.visible_row_span(), Some((3, 4)));

        let window = top.window(2, 1);
        assert_eq!(window.lines, vec![Line::from("row-4")]);
        assert_eq!(
            window.interactions.target_at(0, 0),
            Some(HitTarget::ToggleGroup("body".to_owned()))
        );
        assert_eq!(window.interactions.visible_row_span(), Some((4, 4)));
        assert_eq!(
            window.interactions.target_at(0, 1),
            None,
            "clipped target does not leak past window"
        );
    }
}
