//! Support report assembly, JSON rendering, and accepted-baseline verification.
//!
//! Joins the element catalog ([`super::support_catalog`]), pure action support reports
//! ([`super::action_report::action_report`]), and replayed sample corpus outcomes into the
//! checked-in JSON report and hand-owned accepted baseline. Reporting only.

mod account_tests;
mod collector;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::action_report::{ActionSupport, ActionVariant, UnsupportedReason, action_report};
use super::definition::AgentSpec;
use super::registry::BUILTINS;
use super::samples::{LoadedSample, Provenance, Step};
use super::support_catalog::{
    self, Area, CatalogElement, CheckWitness, OBSERVATION_ELEMENTS, ObservationElement,
};
use super::support_levels::{
    AdapterSupport, MissingElement, MissingOutcome, ProgressByArea, SupportLevel,
};
use collector::{ReplayedSample, UnmetCheckpoint, replay_sample, replay_sample_with_prices_json};

const REPORT_SCHEMA_VERSION: u32 = 3;

/// Full support report serialized to `crates/rimz/src/agents/support_report/report.json`.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct SupportReport {
    schema_version: u32,
    usable: Vec<&'static str>,
    elements: Vec<CatalogElement>,
    adapters: Vec<AdapterReport>,
}

/// One built-in adapter's level summary, action support, and versioned replay outcomes.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct AdapterReport {
    #[serde(flatten)]
    summary: AdapterSupport,
    actions: Vec<ActionReportEntry>,
    versions: Vec<VersionReport>,
}

/// One action variant entry derived directly from [`action_report`].
#[derive(Debug, PartialEq, Eq, Serialize)]
struct ActionReportEntry {
    id: &'static str,
    support: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// Replayed scenarios and observation element verdicts for one `(adapter, version)`.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct VersionReport {
    version: String,
    scenarios: Vec<ScenarioReport>,
    elements: OrderedElementOutcomes,
}

/// Replay result for one sample scenario at one version.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct ScenarioReport {
    scenario: String,
    provenance: Provenance,
    unmet: Vec<UnmetCheckpoint>,
}

/// Observation element outcome in schema version 3 (`observed`, `unsupported`, `not_applicable`,
/// or `untested`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum ElementOutcome {
    Observed {
        scenario: &'static str,
        provenance: Provenance,
    },
    Unsupported {
        reason: &'static str,
    },
    NotApplicable,
    Untested,
}

/// Observation element outcomes serialized as a JSON object in catalog order.
#[derive(Debug, PartialEq, Eq)]
struct OrderedElementOutcomes(Vec<(&'static str, ElementOutcome)>);

impl Serialize for OrderedElementOutcomes {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (id, outcome) in &self.0 {
            map.serialize_entry(id, outcome)?;
        }
        map.end()
    }
}

/// Parsed accepted baseline file (`crates/rimz/tests/support-report/accepted.txt`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct AcceptedBaseline {
    header_comments: Vec<String>,
    keys: BTreeSet<String>,
}

/// Path to the checked-in support report JSON embedded by `support_levels`.
fn report_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agents/support_report/report.json")
}

/// Path to the hand-owned accepted baseline.
fn baseline_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support-report/accepted.txt")
}

struct ReplayedVersion<'a> {
    version: &'a str,
    entries: Vec<(&'a LoadedSample, ReplayedSample)>,
}

/// Replay `loaded` samples and assemble the complete [`SupportReport`].
fn build_report(loaded: &[LoadedSample]) -> Result<SupportReport, String> {
    build_report_with_elements(loaded, OBSERVATION_ELEMENTS)
}

#[cfg(test)]
fn build_report_with_prices(
    loaded: &[LoadedSample],
    prices_json: &str,
) -> Result<SupportReport, String> {
    build_report_inner(loaded, OBSERVATION_ELEMENTS, Some(prices_json))
}

fn build_report_with_elements(
    loaded: &[LoadedSample],
    observation_elements: &[ObservationElement],
) -> Result<SupportReport, String> {
    build_report_inner(loaded, observation_elements, None)
}

fn build_report_inner(
    loaded: &[LoadedSample],
    observation_elements: &[ObservationElement],
    prices_json: Option<&str>,
) -> Result<SupportReport, String> {
    let mut grouped: BTreeMap<&str, Vec<ReplayedVersion<'_>>> = BTreeMap::new();
    for entry in loaded {
        let replayed = replay_sample_with_prices_json(&entry.sample, prices_json)?;
        let versions = grouped.entry(entry.sample.adapter.as_str()).or_default();
        if let Some(version_group) = versions
            .iter_mut()
            .find(|group| group.version == entry.sample.version.as_str())
        {
            version_group.entries.push((entry, replayed));
        } else {
            versions.push(ReplayedVersion {
                version: entry.sample.version.as_str(),
                entries: vec![(entry, replayed)],
            });
        }
    }

    let mut adapters = Vec::with_capacity(BUILTINS.len());
    for definition in BUILTINS {
        let spec = definition.spec();
        let kind = spec.kind;
        let raw_actions = action_report(definition);
        let actions = raw_actions
            .iter()
            .map(|(variant, support)| match support {
                ActionSupport::Available => ActionReportEntry {
                    id: variant.id(),
                    support: "available",
                    reason: None,
                },
                ActionSupport::Unsupported(reason) => ActionReportEntry {
                    id: variant.id(),
                    support: "unsupported",
                    reason: Some(reason.id()),
                },
            })
            .collect();

        let versions = grouped
            .remove(kind)
            .unwrap_or_default()
            .into_iter()
            .map(|group| {
                let version = group.version;
                let replayed_entries = group.entries;
                let scenarios: Vec<ScenarioReport> = replayed_entries
                    .iter()
                    .map(|(_, replayed)| ScenarioReport {
                        scenario: replayed.scenario.clone(),
                        provenance: replayed.provenance,
                        unmet: replayed.unmet.clone(),
                    })
                    .collect();
                let elements = OrderedElementOutcomes(
                    observation_elements
                        .iter()
                        .map(|element| {
                            let observed = element.check.and_then(|check| {
                                if check.witnesses.is_empty() {
                                    return None;
                                }
                                let (loaded_entry, replayed) = replayed_entries
                                    .iter()
                                    .find(|(_, item)| item.scenario == check.scenario)?;
                                let all_witnessed = check.witnesses.iter().all(|&witness| {
                                    checkpoint_matches_witness(&loaded_entry.sample.steps, witness)
                                });
                                (replayed.unmet.is_empty() && all_witnessed).then_some(
                                    ElementOutcome::Observed {
                                        scenario: check.scenario,
                                        provenance: replayed.provenance,
                                    },
                                )
                            });
                            let outcome =
                                resolve_element_outcome(element, spec, Some(version), observed)?;
                            Ok((element.id, outcome))
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                );
                Ok(VersionReport {
                    version: version.to_owned(),
                    scenarios,
                    elements,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        let summary =
            summarize_adapter_support(spec, observation_elements, &raw_actions, &versions)?;

        adapters.push(AdapterReport {
            summary,
            actions,
            versions,
        });
    }

    Ok(SupportReport {
        schema_version: REPORT_SCHEMA_VERSION,
        usable: support_catalog::USABLE.to_vec(),
        elements: support_catalog::elements(),
        adapters,
    })
}

fn checkpoint_matches_witness(steps: &[Step], witness: CheckWitness) -> bool {
    let mut prior_input_offset_ms = None;
    let mut latest_input_offset_ms = None;
    for step in steps {
        match step {
            Step::Input(input) => {
                prior_input_offset_ms = latest_input_offset_ms;
                latest_input_offset_ms = Some(input.offset_ms);
            }
            Step::Checkpoint(checkpoint) => {
                if witness.matches(checkpoint, prior_input_offset_ms) {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElementState {
    Supplied,
    Unsupported,
    NotApplicable,
    Untested,
}

fn outcome_state(outcome: &ElementOutcome) -> ElementState {
    match outcome {
        ElementOutcome::Observed { .. } => ElementState::Supplied,
        ElementOutcome::Unsupported { .. } => ElementState::Unsupported,
        ElementOutcome::NotApplicable => ElementState::NotApplicable,
        ElementOutcome::Untested => ElementState::Untested,
    }
}

fn action_state(support: ActionSupport) -> ElementState {
    match support {
        ActionSupport::Available => ElementState::Supplied,
        ActionSupport::Unsupported(UnsupportedReason::AdapterUnsupported) => {
            ElementState::Unsupported
        }
        ActionSupport::Unsupported(UnsupportedReason::NoRequestPath) => ElementState::NotApplicable,
        ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback) => ElementState::Untested,
    }
}

fn summarize_adapter_support(
    spec: &AgentSpec,
    observation_elements: &[ObservationElement],
    actions: &[(ActionVariant, ActionSupport)],
    versions: &[VersionReport],
) -> Result<AdapterSupport, String> {
    // `samples::validate_sample` admits only semver versions, so the parse cannot fail.
    let newest = versions.iter().max_by_key(|entry| {
        semver::Version::parse(&entry.version).expect("sample versions are semver")
    });
    let tested_version = newest.map(|entry| entry.version.clone());

    let mut entries: Vec<(&'static str, Area, ElementState)> =
        Vec::with_capacity(observation_elements.len() + actions.len());
    if let Some(version_report) = newest {
        for (element, (id, outcome)) in observation_elements.iter().zip(&version_report.elements.0)
        {
            debug_assert_eq!(element.id, *id);
            entries.push((element.id, element.area, outcome_state(outcome)));
        }
    } else {
        for element in observation_elements {
            let outcome = resolve_element_outcome(element, spec, None, None)?;
            entries.push((element.id, element.area, outcome_state(&outcome)));
        }
    }
    for &(variant, support) in actions {
        entries.push((
            variant.id(),
            Area::for_action_family(variant.family()),
            action_state(support),
        ));
    }

    let mut progress = ProgressByArea::default();
    let mut states_by_id: BTreeMap<&'static str, ElementState> = BTreeMap::new();
    let mut any_untested = false;
    for (id, area, state) in entries {
        states_by_id.insert(id, state);
        let slot = progress.slot_mut(area);
        match state {
            ElementState::Supplied => {
                slot.supplied += 1;
                slot.applicable += 1;
            }
            ElementState::Unsupported => {
                slot.applicable += 1;
            }
            ElementState::Untested => {
                slot.applicable += 1;
                any_untested = true;
            }
            ElementState::NotApplicable => {}
        }
    }

    let mut missing = Vec::new();
    for usable_id in support_catalog::USABLE {
        match states_by_id
            .get(usable_id)
            .copied()
            .unwrap_or(ElementState::Untested)
        {
            ElementState::Supplied => {}
            ElementState::Untested => missing.push(MissingElement {
                id: usable_id.to_owned(),
                outcome: MissingOutcome::Untested,
            }),
            ElementState::Unsupported => missing.push(MissingElement {
                id: usable_id.to_owned(),
                outcome: MissingOutcome::Unsupported,
            }),
            ElementState::NotApplicable => {
                return Err(format!(
                    "usable element `{usable_id}` resolved not_applicable for `{}`",
                    spec.kind
                ));
            }
        }
    }

    let level = if !missing.is_empty() {
        SupportLevel::NotYetUsable
    } else if any_untested {
        SupportLevel::Usable
    } else {
        SupportLevel::Full
    };

    Ok(AdapterSupport {
        kind: spec.kind.to_owned(),
        tested_version,
        level,
        missing,
        progress,
    })
}

/// Resolve one observation element outcome with precedence
/// `not_applicable > unsupported > observed/untested`, failing if sample evidence contradicts a
/// catalog `Except` list or typed capability fact.
fn resolve_element_outcome(
    element: &ObservationElement,
    spec: &AgentSpec,
    version: Option<&str>,
    observed: Option<ElementOutcome>,
) -> Result<ElementOutcome, String> {
    let not_applicable = element.applicability.excepts(spec.kind);
    let unsupported_reason = element
        .unsupported_if
        .filter(|reason| reason.applies(spec, version));

    if let Some(observed) = observed {
        let version_label = version.unwrap_or("<none>");
        if not_applicable {
            return Err(format!(
                "support report contradiction for {} {} element `{}`: sample observed it, \
                 but catalog applicability excepts `{}`",
                spec.kind, version_label, element.id, spec.kind
            ));
        }
        if let Some(reason) = unsupported_reason {
            return Err(format!(
                "support report contradiction for {} {} element `{}`: sample observed it, \
                 but typed fact `{}` proves it unsupported",
                spec.kind,
                version_label,
                element.id,
                reason.id()
            ));
        }
        return Ok(observed);
    }

    if not_applicable {
        Ok(ElementOutcome::NotApplicable)
    } else if let Some(reason) = unsupported_reason {
        Ok(ElementOutcome::Unsupported {
            reason: reason.id(),
        })
    } else {
        Ok(ElementOutcome::Untested)
    }
}

/// Render `report` as deterministic pretty JSON with a single trailing newline.
fn render_report_json(report: &SupportReport) -> Result<String, String> {
    let mut json = serde_json::to_string_pretty(report)
        .map_err(|err| format!("serializing support report: {err}"))?;
    json.push('\n');
    Ok(json)
}

/// Collect the sorted set of accepted-baseline keys produced by `report`.
fn replayed_keys(report: &SupportReport) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for adapter in &report.adapters {
        for version in &adapter.versions {
            for scenario in &version.scenarios {
                keys.insert(format!(
                    "{} {} scenario {}",
                    adapter.summary.kind, version.version, scenario.scenario
                ));
            }
            for (element_id, outcome) in &version.elements.0 {
                if matches!(outcome, ElementOutcome::Observed { .. }) {
                    keys.insert(format!(
                        "{} {} element {element_id}",
                        adapter.summary.kind, version.version
                    ));
                }
            }
        }
    }
    keys
}

/// Parse an `accepted.txt` baseline document; `#` comments are allowed in the header only.
fn parse_baseline(raw: &str) -> Result<AcceptedBaseline, String> {
    let mut header_comments = Vec::new();
    let mut in_header = true;
    let mut keys = BTreeSet::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            if !in_header {
                return Err(format!(
                    "line {}: `#` comments are allowed in the header only",
                    idx + 1
                ));
            }
            header_comments.push(line.to_owned());
            continue;
        }
        in_header = false;
        validate_baseline_key(trimmed)
            .map_err(|reason| format!("line {}: {reason} (`{trimmed}`)", idx + 1))?;
        keys.insert(trimmed.to_owned());
    }
    Ok(AcceptedBaseline {
        header_comments,
        keys,
    })
}

fn validate_baseline_key(line: &str) -> Result<(), &'static str> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    match parts.as_slice() {
        [adapter, version, kind, name]
            if !adapter.is_empty()
                && !version.is_empty()
                && matches!(*kind, "scenario" | "element")
                && !name.is_empty() =>
        {
            Ok(())
        }
        _ => Err("expected `<adapter> <version> <scenario|element> <name>`"),
    }
}

/// Read and parse `accepted.txt` from disk, failing if missing or unreadable.
fn read_baseline(path: &Path) -> Result<AcceptedBaseline, String> {
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("cannot read accepted baseline `{}`: {err}", path.display()))?;
    parse_baseline(&raw)
        .map_err(|err| format!("invalid accepted baseline `{}`: {err}", path.display()))
}

/// Render an accepted baseline in canonical sorted order with a trailing newline.
fn render_baseline(baseline: &AcceptedBaseline) -> String {
    let mut out = String::new();
    for comment in &baseline.header_comments {
        out.push_str(comment);
        out.push('\n');
    }
    for key in &baseline.keys {
        out.push_str(key);
        out.push('\n');
    }
    out
}

/// Verify that `report_path` matches `rendered_json` and `baseline_path` contains every replayed
/// key.
fn verify_drift(
    rendered_json: &str,
    replayed: &BTreeSet<String>,
    report_path: &Path,
    baseline_path: &Path,
) -> Result<(), String> {
    let existing_json = fs::read_to_string(report_path).map_err(|err| {
        format!(
            "cannot read support report `{}`: {err}\nrestore it from git, then run `cargo xtask support-report`",
            report_path.display()
        )
    })?;
    let baseline = read_baseline(baseline_path)?;
    let mut problems = Vec::new();
    if existing_json != rendered_json {
        problems.push(format!(
            "`{}` differs from replay:\n{}",
            report_path.display(),
            first_diff_summary(&existing_json, rendered_json)
        ));
    }
    let missing_keys: Vec<&str> = replayed
        .difference(&baseline.keys)
        .map(String::as_str)
        .collect();
    if !missing_keys.is_empty() {
        problems.push(format!(
            "`{}` is missing {} replayed key(s):\n  {}",
            baseline_path.display(),
            missing_keys.len(),
            missing_keys.join("\n  ")
        ));
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{}\nrun `cargo xtask support-report` to regenerate the report and append new baseline keys",
        problems.join("\n\n")
    ))
}

/// Update `report_path` and append any newly replayed keys to `baseline_path` (sorted set union).
/// Refuses when `baseline_path` is missing or unreadable, and never removes an existing key.
fn update_checked_in(
    rendered_json: &str,
    replayed: &BTreeSet<String>,
    report_path: &Path,
    baseline_path: &Path,
) -> Result<(), String> {
    let mut baseline = read_baseline(baseline_path)
        .map_err(|err| format!("refusing to regenerate without a readable baseline: {err}"))?;
    if let Some(parent) = report_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("creating `{}`: {err}", parent.display()))?;
    }
    fs::write(report_path, rendered_json)
        .map_err(|err| format!("writing `{}`: {err}", report_path.display()))?;
    let added = replayed.iter().any(|key| !baseline.keys.contains(key));
    if added {
        baseline.keys.extend(replayed.iter().cloned());
        fs::write(baseline_path, render_baseline(&baseline))
            .map_err(|err| format!("writing `{}`: {err}", baseline_path.display()))?;
    }
    Ok(())
}

/// Verify that the replay did not lose any key recorded in `baseline`.
fn verify_no_losses(
    replayed: &BTreeSet<String>,
    baseline: &AcceptedBaseline,
    baseline_path: &Path,
) -> Result<(), String> {
    let lost: Vec<&str> = baseline
        .keys
        .difference(replayed)
        .map(String::as_str)
        .collect();
    if lost.is_empty() {
        return Ok(());
    }
    Err(format!(
        "support report lost {} accepted key(s):\n  {}\n\
         fix the regression, or delete the lost line(s) from `{}` by hand to accept the loss",
        lost.len(),
        lost.join("\n  "),
        baseline_path.display()
    ))
}

fn first_diff_summary(existing: &str, expected: &str) -> String {
    let mut existing_lines = existing.lines();
    let mut expected_lines = expected.lines();
    let mut line_no = 1usize;
    loop {
        match (existing_lines.next(), expected_lines.next()) {
            (Some(a), Some(b)) if a == b => line_no += 1,
            (None, None) => {
                return "line endings or trailing newline differ".to_owned();
            }
            (a, b) => {
                return format!(
                    "first difference at line {line_no}:\n  checked-in: {}\n  replayed:   {}",
                    a.unwrap_or("<eof>"),
                    b.unwrap_or("<eof>"),
                );
            }
        }
    }
}
