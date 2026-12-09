//! Embedded built-in adapter support levels and area progress.
//!
//! Reporting only: only `rimz coverage` reads [`support_levels`]. No production
//! runtime decision may read the embedded support report; runtime code must read
//! typed capability facts on [`super::AgentDefinition`] directly.
//! `cargo xtask invariants` enforces this boundary across production Rust under
//! `crates/rimz/src`.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

// The crate does not build without this file, so `cargo xtask support-report` cannot recreate a
// deleted one: restore it from git first, then regenerate.
const SUPPORT_REPORT_JSON: &str = include_str!("support_report/report.json");

/// Overall support level earned by one built-in adapter at its tested version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportLevel {
    /// One or more Usable-tier elements are not yet supplied.
    NotYetUsable,
    /// Every Usable-tier element is supplied, with at least one applicable
    /// element still untested.
    Usable,
    /// Every Usable-tier element is supplied and zero applicable elements
    /// remain untested.
    Full,
}

/// Outcome of a Usable-tier element that is not supplied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingOutcome {
    Untested,
    Unsupported,
}

/// One missing Usable-tier element and why it is not supplied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingElement {
    pub id: String,
    pub outcome: MissingOutcome,
}

/// Supplied over applicable element count within one catalog area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AreaProgress {
    pub supplied: usize,
    pub applicable: usize,
}

/// Per-area supplied/applicable progress counts in canonical catalog order.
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

/// Embedded support level, missing Usable elements, and area progress for one
/// built-in adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterSupport {
    pub kind: String,
    pub tested_version: Option<String>,
    pub level: SupportLevel,
    pub missing: Vec<MissingElement>,
    pub progress: ProgressByArea,
}

#[derive(Debug, Deserialize)]
struct EmbeddedSupportReport {
    adapters: Vec<AdapterSupport>,
}

/// Return the embedded support summary for every built-in adapter in report order.
///
/// Reporting only: only `rimz coverage` calls this function.
pub fn support_levels() -> &'static [AdapterSupport] {
    static LEVELS: OnceLock<Vec<AdapterSupport>> = OnceLock::new();
    LEVELS.get_or_init(|| {
        // The checked-in report JSON is verified by `agents::support_report` and
        // `agents::support_levels` tests against these exact deserialization types.
        serde_json::from_str::<EmbeddedSupportReport>(SUPPORT_REPORT_JSON)
            .unwrap_or_else(|err| panic!("parse embedded support_report/report.json: {err}"))
            .adapters
    })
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
    }
}
