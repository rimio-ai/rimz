//! Adapter support element catalog for replay verification and reporting.
//!
//! Single home for the catalog's area taxonomy, applicability rules, checked and unchecked
//! observation elements, action elements derived from [`ActionVariant::ALL`], and the ordered
//! `USABLE` element list. Reporting only: no production runtime decision reads this catalog.

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::action_report::{ActionFamily, ActionVariant};
use super::samples::Checkpoint;
use super::state::AgentStatus;

/// Functional area grouping catalog elements, in serialized report order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Area {
    State,
    LiveFigures,
    History,
    Account,
    Asks,
    Subagents,
    Control,
    Launch,
}

impl Area {
    /// All eight areas in canonical serialized order.
    pub(super) const ALL: [Self; 8] = [
        Self::State,
        Self::LiveFigures,
        Self::History,
        Self::Account,
        Self::Asks,
        Self::Subagents,
        Self::Control,
        Self::Launch,
    ];

    /// Stable serialized area identifier.
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::LiveFigures => "live_figures",
            Self::History => "history",
            Self::Account => "account",
            Self::Asks => "asks",
            Self::Subagents => "subagents",
            Self::Control => "control",
            Self::Launch => "launch",
        }
    }

    /// Area owning one [`ActionFamily`].
    pub(super) const fn for_action_family(family: ActionFamily) -> Self {
        match family {
            ActionFamily::Deliver | ActionFamily::Compact | ActionFamily::InjectContext => {
                Self::Control
            }
            ActionFamily::Answer => Self::Asks,
            ActionFamily::NativeChild | ActionFamily::BackgroundTask => Self::Subagents,
            ActionFamily::LaunchSettings | ActionFamily::IntegrationSetup => Self::Launch,
            ActionFamily::CreditRedemption => Self::Account,
        }
    }
}

/// Which built-in adapters a catalog element applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Applicability {
    /// Applies to every built-in adapter.
    Always,
    /// Applies to every built-in adapter except the documented canonical kinds listed here.
    Except(&'static [&'static str]),
    /// Applies unless the adapter's action report reports `no_request_path`.
    UnlessNoRequestPath,
}

/// Checkpoint assertion that witnesses an observation element during corpus replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckWitness {
    /// A checkpoint in the scenario asserts this projected card [`AgentStatus`].
    Status(AgentStatus),
    /// A checkpoint in the scenario asserts `context_fill_pct`.
    ContextFillPct,
}

impl CheckWitness {
    /// Whether `checkpoint` asserts this witness.
    pub(super) fn matches(self, checkpoint: &Checkpoint) -> bool {
        match self {
            Self::Status(expected) => checkpoint.status == Some(expected),
            Self::ContextFillPct => checkpoint.context_fill_pct.is_some(),
        }
    }
}

impl Serialize for CheckWitness {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Status(status) => map.serialize_entry("status", status)?,
            Self::ContextFillPct => map.serialize_entry("context_fill_pct", &true)?,
        }
        map.end()
    }
}

/// Replay check binding an observation element to one scenario and checkpoint witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct ElementCheck {
    pub(super) scenario: &'static str,
    pub(super) witness: CheckWitness,
}

/// One adapter-supplied observational catalog element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ObservationElement {
    pub(super) id: &'static str,
    pub(super) row: &'static str,
    pub(super) area: Area,
    pub(super) applicability: Applicability,
    pub(super) predicate: &'static str,
    pub(super) check: Option<ElementCheck>,
}

impl ObservationElement {
    /// Construct an unchecked observation element applicable to all built-in adapters.
    pub(super) const fn new(
        id: &'static str,
        row: &'static str,
        area: Area,
        predicate: &'static str,
    ) -> Self {
        Self {
            id,
            row,
            area,
            applicability: Applicability::Always,
            predicate,
            check: None,
        }
    }

    /// Restrict applicability to built-in adapters outside `kinds` (documented n/a cells only).
    pub(super) const fn except(mut self, kinds: &'static [&'static str]) -> Self {
        self.applicability = Applicability::Except(kinds);
        self
    }

    /// Bind this element to a replay scenario and checkpoint witness.
    pub(super) const fn with_check(
        mut self,
        scenario: &'static str,
        witness: CheckWitness,
    ) -> Self {
        self.check = Some(ElementCheck { scenario, witness });
        self
    }
}

/// One RimZ-to-agent action catalog element derived from [`ActionVariant`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActionElement {
    pub(super) variant: ActionVariant,
    pub(super) area: Area,
    pub(super) applicability: Applicability,
}

impl ActionElement {
    pub(super) const fn from_variant(variant: ActionVariant) -> Self {
        Self {
            variant,
            area: Area::for_action_family(variant.family()),
            applicability: Applicability::UnlessNoRequestPath,
        }
    }

    pub(super) const fn id(self) -> &'static str {
        self.variant.id()
    }
}

/// One entry in the unified catalog (either an observation or an action element).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CatalogElement {
    Observation(ObservationElement),
    Action(ActionElement),
}

impl CatalogElement {
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Observation(element) => element.id,
            Self::Action(element) => element.id(),
        }
    }
}

#[derive(Serialize)]
struct SerializedObservationElement {
    id: &'static str,
    row: &'static str,
    area: Area,
    applicability: Applicability,
    kind: &'static str,
    predicate: &'static str,
    check: Option<ElementCheck>,
}

#[derive(Serialize)]
struct SerializedActionElement {
    id: &'static str,
    area: Area,
    applicability: Applicability,
    kind: &'static str,
}

impl Serialize for CatalogElement {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match *self {
            Self::Observation(element) => SerializedObservationElement {
                id: element.id,
                row: element.row,
                area: element.area,
                applicability: element.applicability,
                kind: "observation",
                predicate: element.predicate,
                check: element.check,
            }
            .serialize(serializer),
            Self::Action(element) => SerializedActionElement {
                id: element.id(),
                area: element.area,
                applicability: element.applicability,
                kind: "action",
            }
            .serialize(serializer),
        }
    }
}

/// Ordered list of the eight Usable-tier element ids.
pub(super) const USABLE: [&str; 8] = [
    "state.turn_starts",
    "state.turn_ends",
    "asks.permission_waiting",
    "asks.question_waiting",
    "live_figures.context_fill",
    "deliver.interrupt",
    "deliver.send_now",
    "deliver.queue",
];

/// Adapter-supplied observation elements, grouped in [`Area::ALL`] order.
pub(super) const OBSERVATION_ELEMENTS: &[ObservationElement] = &[
    ObservationElement::new(
        "state.turn_starts",
        "S7",
        Area::State,
        "Projected card status (AgentCard::status) becomes running when a prompt starts a turn.",
    )
    .with_check("turn_starts", CheckWitness::Status(AgentStatus::Running)),
    ObservationElement::new(
        "state.turn_ends",
        "S10",
        Area::State,
        "Projected card status (AgentCard::status) becomes success when a normal reply ends the turn.",
    )
    .with_check("turn_ends", CheckWitness::Status(AgentStatus::Success)),
    ObservationElement::new(
        "live_figures.context_fill",
        "F1",
        Area::LiveFigures,
        "Projected card context fill (AgentCard::context_gauge_percent) reports the context window percentage.",
    )
    .with_check("context_fill", CheckWitness::ContextFillPct),
    ObservationElement::new(
        "asks.permission_waiting",
        "A1",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting when a tool permission ask blocks the turn.",
    )
    .with_check(
        "permission_waiting",
        CheckWitness::Status(AgentStatus::Waiting),
    ),
    ObservationElement::new(
        "asks.question_waiting",
        "A17",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting when a user question blocks the turn.",
    )
    .with_check(
        "question_waiting",
        CheckWitness::Status(AgentStatus::Waiting),
    ),
];

/// Every action element, derived from [`ActionVariant::ALL`] in canonical order.
pub(super) fn action_elements() -> Vec<ActionElement> {
    ActionVariant::ALL
        .into_iter()
        .map(ActionElement::from_variant)
        .collect()
}

/// Every catalog element in canonical report order (observations, then actions).
pub(super) fn elements() -> Vec<CatalogElement> {
    OBSERVATION_ELEMENTS
        .iter()
        .copied()
        .map(CatalogElement::Observation)
        .chain(action_elements().into_iter().map(CatalogElement::Action))
        .collect()
}

/// Ordered check scenario slugs belonging to the [`USABLE`] elements.
pub(super) fn usable_check_scenarios() -> Vec<&'static str> {
    USABLE
        .iter()
        .filter_map(|usable_id| {
            OBSERVATION_ELEMENTS
                .iter()
                .find(|element| element.id == *usable_id)
                .and_then(|element| element.check.map(|check| check.scenario))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;
    use crate::agents::registry::BUILTINS;
    use crate::agents::samples;

    fn is_valid_snake_slug(slug: &str) -> bool {
        if slug.is_empty() || slug.starts_with('_') || slug.ends_with('_') || slug.contains("__") {
            return false;
        }
        let words: Vec<&str> = slug.split('_').collect();
        words.len() <= 4
            && slug
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    }

    fn validate_except_list(kinds: &[&str]) -> Result<(), String> {
        if kinds.is_empty() {
            return Err("except list must not be empty".to_owned());
        }
        let builtins: BTreeSet<&str> = BUILTINS.iter().map(|def| def.spec().kind).collect();
        let mut seen = BTreeSet::new();
        for kind in kinds {
            if !builtins.contains(kind) {
                return Err(format!("unknown built-in kind `{kind}` in except list"));
            }
            if !seen.insert(*kind) {
                return Err(format!("duplicate kind `{kind}` in except list"));
            }
        }
        Ok(())
    }

    #[test]
    fn catalog_integrity_holds() {
        let all = elements();
        let mut seen_ids = BTreeSet::new();
        let mut seen_rows = BTreeSet::new();
        let mut seen_scenarios = BTreeSet::new();

        let area_ids: BTreeSet<&str> = Area::ALL.into_iter().map(Area::id).collect();
        let family_ids: BTreeSet<&str> = ActionFamily::ALL
            .into_iter()
            .map(ActionFamily::id)
            .collect();
        assert!(
            area_ids.is_disjoint(&family_ids),
            "area ids and action family ids must stay disjoint"
        );

        let corpus_scenarios: BTreeSet<String> = samples::corpus()
            .expect("checked-in sample corpus loads")
            .into_iter()
            .map(|entry| entry.sample.scenario)
            .collect();

        for element in &all {
            let id = element.id();
            assert!(seen_ids.insert(id), "duplicate catalog element id `{id}`");
            match *element {
                CatalogElement::Observation(obs) => {
                    let prefix = format!("{}.", obs.area.id());
                    let slug = id.strip_prefix(&prefix).unwrap_or_else(|| {
                        panic!("observation id `{id}` must start with `{prefix}`")
                    });
                    assert!(
                        is_valid_snake_slug(slug),
                        "observation id `{id}` slug `{slug}` must be snake_case (<= 4 words)"
                    );
                    assert!(
                        !obs.row.trim().is_empty(),
                        "observation `{id}` must carry a worksheet row id"
                    );
                    assert!(
                        seen_rows.insert(obs.row),
                        "duplicate worksheet row id `{}` on `{id}`",
                        obs.row
                    );
                    assert!(
                        !obs.predicate.trim().is_empty(),
                        "observation `{id}` must describe a predicate"
                    );
                    match obs.applicability {
                        Applicability::Always => {}
                        Applicability::Except(kinds) => {
                            validate_except_list(kinds)
                                .unwrap_or_else(|err| panic!("observation `{id}`: {err}"));
                        }
                        Applicability::UnlessNoRequestPath => {
                            panic!(
                                "observation `{id}` must not use `unless_no_request_path` applicability"
                            );
                        }
                    }
                    if let Some(check) = obs.check {
                        assert_eq!(
                            check.scenario, slug,
                            "check scenario on `{id}` must equal its post-area slug"
                        );
                        assert!(
                            seen_scenarios.insert(check.scenario),
                            "duplicate check scenario `{}`",
                            check.scenario
                        );
                        assert!(
                            corpus_scenarios.contains(check.scenario),
                            "check scenario `{}` on `{id}` must appear in the checked-in corpus",
                            check.scenario
                        );
                    }
                }
                CatalogElement::Action(action) => {
                    let prefix = format!("{}.", action.variant.family().id());
                    assert!(
                        id.starts_with(&prefix),
                        "action id `{id}` must start with `{prefix}`"
                    );
                    assert_eq!(action.applicability, Applicability::UnlessNoRequestPath);
                }
            }
        }

        let mut usable_seen = BTreeSet::new();
        let mut usable_checked_observations = 0;
        let mut usable_actions = 0;
        for usable_id in USABLE {
            assert!(
                usable_seen.insert(usable_id),
                "duplicate USABLE id `{usable_id}`"
            );
            let element = all
                .iter()
                .find(|element| element.id() == usable_id)
                .unwrap_or_else(|| panic!("USABLE id `{usable_id}` missing from catalog"));
            match element {
                CatalogElement::Observation(obs) => {
                    assert!(
                        obs.check.is_some(),
                        "USABLE observation `{usable_id}` must carry a check"
                    );
                    usable_checked_observations += 1;
                }
                CatalogElement::Action(_) => {
                    usable_actions += 1;
                }
            }
        }
        assert_eq!(USABLE.len(), 8);
        assert_eq!(usable_checked_observations, 5);
        assert_eq!(usable_actions, 3);
        assert_eq!(
            usable_check_scenarios(),
            vec![
                "turn_starts",
                "turn_ends",
                "permission_waiting",
                "question_waiting",
                "context_fill",
            ]
        );
    }

    #[test]
    fn catalog_serialization_matches_report_contract() {
        let areas: Vec<serde_json::Value> = Area::ALL
            .into_iter()
            .map(|area| serde_json::to_value(area).unwrap())
            .collect();
        assert_eq!(
            areas,
            vec![
                json!("state"),
                json!("live_figures"),
                json!("history"),
                json!("account"),
                json!("asks"),
                json!("subagents"),
                json!("control"),
                json!("launch"),
            ]
        );

        let checked_status = CatalogElement::Observation(OBSERVATION_ELEMENTS[0]);
        assert_eq!(
            serde_json::to_value(checked_status).unwrap(),
            json!({
                "id": "state.turn_starts",
                "row": "S7",
                "area": "state",
                "applicability": "always",
                "kind": "observation",
                "predicate": OBSERVATION_ELEMENTS[0].predicate,
                "check": {
                    "scenario": "turn_starts",
                    "witness": {"status": "running"}
                }
            })
        );

        let checked_fill = CatalogElement::Observation(OBSERVATION_ELEMENTS[2]);
        assert_eq!(
            serde_json::to_value(checked_fill).unwrap(),
            json!({
                "id": "live_figures.context_fill",
                "row": "F1",
                "area": "live_figures",
                "applicability": "always",
                "kind": "observation",
                "predicate": OBSERVATION_ELEMENTS[2].predicate,
                "check": {
                    "scenario": "context_fill",
                    "witness": {"context_fill_pct": true}
                }
            })
        );

        let unchecked_except = CatalogElement::Observation(
            ObservationElement::new(
                "asks.auto_review_settles",
                "A11",
                Area::Asks,
                "Auto-reviewed command clears pending approval.",
            )
            .except(&["claude", "antigravity"]),
        );
        assert_eq!(
            serde_json::to_value(unchecked_except).unwrap(),
            json!({
                "id": "asks.auto_review_settles",
                "row": "A11",
                "area": "asks",
                "applicability": {"except": ["claude", "antigravity"]},
                "kind": "observation",
                "predicate": "Auto-reviewed command clears pending approval.",
                "check": null
            })
        );
        validate_except_list(&["claude", "antigravity"]).expect("valid built-in kinds pass");
        assert!(validate_except_list(&[]).is_err());
        assert!(validate_except_list(&["agy"]).is_err());
        assert!(validate_except_list(&["claude", "claude"]).is_err());

        let action =
            CatalogElement::Action(ActionElement::from_variant(ActionVariant::DeliverSendNow));
        assert_eq!(
            serde_json::to_value(action).unwrap(),
            json!({
                "id": "deliver.send_now",
                "area": "control",
                "applicability": "unless_no_request_path",
                "kind": "action"
            })
        );
    }

    #[test]
    fn check_witness_matches_only_asserted_checkpoint_fields() {
        let running = Checkpoint {
            status: Some(AgentStatus::Running),
            context_fill_pct: None,
        };
        let fill = Checkpoint {
            status: Some(AgentStatus::Running),
            context_fill_pct: Some(10),
        };
        assert!(CheckWitness::Status(AgentStatus::Running).matches(&running));
        assert!(!CheckWitness::Status(AgentStatus::Success).matches(&running));
        assert!(!CheckWitness::ContextFillPct.matches(&running));
        assert!(CheckWitness::ContextFillPct.matches(&fill));
    }
}
