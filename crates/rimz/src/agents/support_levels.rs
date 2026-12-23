use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

const SUPPORT_REPORT_JSON: &str = include_str!("support_report/report.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportLevel {
    NotYetUsable,
    Usable,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingOutcome {
    Untested,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingElement {
    pub id: String,
    pub outcome: MissingOutcome,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AreaProgress {
    pub supplied: usize,
    pub applicable: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgressByArea {
    pub state: AreaProgress,
    pub live_figures: AreaProgress,
    pub history: AreaProgress,
    pub account: AreaProgress,
    pub asks: AreaProgress,
    pub subagents: AreaProgress,
    pub control: AreaProgress,
    pub launch: AreaProgress,
}

#[cfg(test)]
impl ProgressByArea {
    pub(super) fn slot_mut(&mut self, area: super::support_catalog::Area) -> &mut AreaProgress {
        use super::support_catalog::Area;
        match area {
            Area::State => &mut self.state,
            Area::LiveFigures => &mut self.live_figures,
            Area::History => &mut self.history,
            Area::Account => &mut self.account,
            Area::Asks => &mut self.asks,
            Area::Subagents => &mut self.subagents,
            Area::Control => &mut self.control,
            Area::Launch => &mut self.launch,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterSupport {
    pub kind: String,
    pub tested_version: Option<String>,
    pub level: SupportLevel,
    pub missing: Vec<MissingElement>,
    pub progress: ProgressByArea,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GridCellState {
    Ok,
    Partial,
    Absent,
    Untested,
    NotApplicable,
}

impl GridCellState {
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Ok => "●",
            Self::Partial => "◐",
            Self::Absent => "✗",
            Self::Untested => "?",
            Self::NotApplicable => "–",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridCell {
    pub state: GridCellState,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridRow {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub cells: Vec<GridCell>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportGrids {
    pub features: Vec<GridRow>,
    pub capabilities: Vec<GridRow>,
    pub wiring: Vec<GridRow>,
    pub lifecycle: Vec<GridRow>,
}

#[derive(Debug, Deserialize)]
struct EmbeddedSupportReport {
    adapters: Vec<AdapterSupport>,
    grids: SupportGrids,
}

fn embedded_report() -> &'static EmbeddedSupportReport {
    static REPORT: OnceLock<EmbeddedSupportReport> = OnceLock::new();
    REPORT.get_or_init(|| {
        // This module's test parses the checked-in report.json into these types.
        serde_json::from_str::<EmbeddedSupportReport>(SUPPORT_REPORT_JSON)
            .unwrap_or_else(|err| panic!("parse embedded support_report/report.json: {err}"))
    })
}

pub fn support_levels() -> &'static [AdapterSupport] {
    &embedded_report().adapters
}

pub fn support_grids() -> &'static SupportGrids {
    &embedded_report().grids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::registry::BUILTINS;

    #[test]
    fn embedded_report_parses_and_lists_every_builtin() {
        let entries = support_levels();
        let expected_kinds: Vec<&str> = BUILTINS.iter().map(|def| def.spec().kind).collect();
        let actual_kinds: Vec<&str> = entries.iter().map(|entry| entry.kind.as_str()).collect();
        assert_eq!(
            actual_kinds, expected_kinds,
            "embedded support report must cover every built-in in registry order"
        );
        let grids = support_grids();
        for row in &grids.features {
            assert!(
                row.group.is_some(),
                "feature row `{}` needs group",
                row.label
            );
            assert_eq!(
                row.cells.len(),
                BUILTINS.len(),
                "feature row `{}`",
                row.label
            );
        }
        for (name, rows) in [
            ("capabilities", &grids.capabilities),
            ("wiring", &grids.wiring),
            ("lifecycle", &grids.lifecycle),
        ] {
            for row in rows {
                assert!(
                    row.group.is_none(),
                    "{name} row `{}` must not carry group",
                    row.label
                );
                assert_eq!(
                    row.cells.len(),
                    BUILTINS.len(),
                    "{name} row `{}`",
                    row.label
                );
            }
        }
    }
}
