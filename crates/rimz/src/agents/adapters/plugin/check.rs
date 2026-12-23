use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::PluginAdapter;
use super::load::load_from_root;
use super::manifest::ProbeKind;
use super::protocol::{CanonicalEvent, Envelope};
use crate::agents::capabilities::{
    ContextCapability as _, CoreCapability as _, HookCapability as _,
};
use crate::agents::emblems::{EMBLEM_ROWS, emblem_from};
use crate::agents::lifecycle::PriorTurnIds;
use crate::agents::{AgentStatus, LifecycleSignal, LifecycleState, TurnPhase, step};

pub enum ProbeCheckStatus {
    Passed(String),
    Skipped(String),
    Failed(String),
}

pub struct ProbeCheckReport {
    pub name: &'static str,
    pub command: String,
    pub present: bool,
    pub executable: bool,
    pub status: ProbeCheckStatus,
}

pub struct ReplayRow {
    pub line: usize,
    pub event: String,
    pub signal: String,
    pub state: String,
    pub warning: Option<String>,
    pub error: Option<String>,
}

pub struct ReplayFinalState {
    pub agent_id: String,
    pub status: AgentStatus,
    pub phase: TurnPhase,
    pub compacting: bool,
}

pub struct ReplayCheckReport {
    pub path: PathBuf,
    pub rows: Vec<ReplayRow>,
    pub final_states: Vec<ReplayFinalState>,
    pub rejected: usize,
}

pub struct PluginCheckReport {
    pub kind: String,
    pub manifest_path: PathBuf,
    pub warning: Option<String>,
    pub probes: Vec<ProbeCheckReport>,
    pub replay: Option<ReplayCheckReport>,
}

impl PluginCheckReport {
    pub fn passed(&self) -> bool {
        self.probes
            .iter()
            .all(|probe| !matches!(probe.status, ProbeCheckStatus::Failed(_)))
            && self
                .replay
                .as_ref()
                .is_none_or(|replay| replay.rejected == 0)
    }
}

pub fn check_from_root(
    root: &Path,
    kind: &str,
    spend_file: Option<&Path>,
    replay_file: Option<&Path>,
) -> Result<PluginCheckReport, String> {
    if super::super::registry::is_builtin_name(kind) {
        return Err(format!(
            "agent kind `{kind}` is built-in — nothing to check"
        ));
    }

    let loaded = load_from_root(root);
    if let Some(error) = loaded
        .errors
        .iter()
        .find(|error| error.kind_hint.as_deref() == Some(kind))
    {
        return Err(format!("manifest invalid: {error}"));
    }
    let adapter = loaded
        .plugin_adapters
        .iter()
        .copied()
        .find(|adapter| adapter.spec().kind == kind)
        .ok_or_else(|| {
            format!(
                "agent plugin `{kind}` was not found at {}",
                root.join(kind).join("agent.toml").display()
            )
        })?;
    let diagnostic = loaded
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.valid && diagnostic.kind == kind)
        .ok_or_else(|| format!("agent plugin `{kind}` has no manifest diagnostic"))?;

    let emblem = adapter.manifest.brand.emblem.as_deref().unwrap_or_default();
    let emblem_rows = emblem_from(emblem).len();
    let warning = (emblem_rows > EMBLEM_ROWS).then(|| {
        format!("`brand.emblem` has {emblem_rows} rows; RimZ draws only the first {EMBLEM_ROWS}")
    });
    let probes = check_probes(adapter, diagnostic, spend_file);
    let replay = replay_file.map(|path| replay(adapter, path)).transpose()?;

    Ok(PluginCheckReport {
        kind: kind.to_owned(),
        manifest_path: diagnostic.path.clone(),
        warning,
        probes,
        replay,
    })
}

fn check_probes(
    adapter: &PluginAdapter,
    diagnostic: &super::load::PluginDiagnostic,
    spend_file: Option<&Path>,
) -> Vec<ProbeCheckReport> {
    adapter
        .manifest
        .probes
        .declared()
        .zip(&diagnostic.probes)
        .map(|((kind, argv), probe)| {
            let status = if !probe.present {
                ProbeCheckStatus::Failed("executable is missing".into())
            } else if !probe.executable {
                ProbeCheckStatus::Failed("file is not executable".into())
            } else {
                match (kind, spend_file) {
                    (ProbeKind::Spend, None) => {
                        ProbeCheckStatus::Skipped("pass --spend-file <path> to dry-run".into())
                    }
                    (ProbeKind::Spend, Some(path)) if !path.is_file() => ProbeCheckStatus::Failed(
                        format!("spend file does not exist: {}", path.display()),
                    ),
                    (ProbeKind::Spend, Some(path)) => adapter.probe(argv).check_spend(path),
                    (ProbeKind::Account, _) => adapter.probe(argv).check_account(),
                    (ProbeKind::Version, _) => adapter.probe(argv).check_version(),
                }
            };
            ProbeCheckReport {
                name: probe.name,
                command: probe.command.clone(),
                present: probe.present,
                executable: probe.executable,
                status,
            }
        })
        .collect()
}

fn replay(adapter: &PluginAdapter, path: &Path) -> Result<ReplayCheckReport, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read replay {}: {error}", path.display()))?;
    let mut states = BTreeMap::<String, LifecycleState>::new();
    let mut rows = Vec::new();
    let mut rejected = 0;
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        let payload: Value = match serde_json::from_str(line) {
            Ok(payload) => payload,
            Err(error) => {
                rejected += 1;
                rows.push(rejected_row(
                    line_number,
                    "-",
                    format!("invalid JSON: {error}"),
                ));
                continue;
            }
        };
        let Some(event_name) = payload.get("hook_event_name").and_then(Value::as_str) else {
            rejected += 1;
            rows.push(rejected_row(
                line_number,
                "-",
                "missing string hook_event_name".into(),
            ));
            continue;
        };
        let envelope = match Envelope::parse_diagnostic(event_name, &payload) {
            Ok(envelope) => envelope,
            Err(error) => {
                rejected += 1;
                rows.push(rejected_row(line_number, event_name, error.to_string()));
                continue;
            }
        };
        let warning = (!adapter.manifest.emits(event_name))
            .then(|| format!("event `{event_name}` is absent from manifest emits"));
        let decoded = adapter
            .decode_hook(event_name, &payload, &BTreeMap::new())
            .map_err(|error| error.to_string())?;

        if matches!(envelope.event, CanonicalEvent::Context) {
            let Some(observation) = adapter.observe_context(adapter.spec.kind, &payload) else {
                rejected += 1;
                rows.push(rejected_row(
                    line_number,
                    event_name,
                    "context observation rejected".into(),
                ));
                continue;
            };
            let state = states
                .get(observation.agent_id.as_str())
                .map(state_label)
                .unwrap_or_else(|| "unchanged".into());
            rows.push(ReplayRow {
                line: line_number,
                event: event_name.to_owned(),
                signal: "context".into(),
                state,
                warning,
                error: None,
            });
            continue;
        }

        if matches!(envelope.event, CanonicalEvent::Unknown) {
            rows.push(ReplayRow {
                line: line_number,
                event: event_name.to_owned(),
                signal: "unknown".into(),
                state: "unchanged".into(),
                warning,
                error: None,
            });
            continue;
        }

        let Some(observation) = decoded.lifecycle() else {
            rejected += 1;
            rows.push(rejected_row(
                line_number,
                event_name,
                "lifecycle observation rejected".into(),
            ));
            continue;
        };
        let signal = observation.signal.tag().to_owned();
        let Some(agent_id) = observation.agent_id.as_ref().map(ToString::to_string) else {
            rejected += 1;
            rows.push(rejected_row(
                line_number,
                event_name,
                "lifecycle observation has no agent identity".into(),
            ));
            continue;
        };
        let state = if matches!(observation.signal, LifecycleSignal::Ended) {
            states.remove(&agent_id);
            "ended".into()
        } else {
            let transition = step(
                states.get(&agent_id),
                None,
                PriorTurnIds::default(),
                &observation.signal,
            );
            states.insert(agent_id, transition.next);
            state_label(&transition.next)
        };
        rows.push(ReplayRow {
            line: line_number,
            event: event_name.to_owned(),
            signal,
            state,
            warning,
            error: None,
        });
    }

    let final_states = states
        .into_iter()
        .map(|(agent_id, state)| ReplayFinalState {
            agent_id,
            status: state.status,
            phase: state.phase,
            compacting: state.compacting,
        })
        .collect();
    Ok(ReplayCheckReport {
        path: path.to_path_buf(),
        rows,
        final_states,
        rejected,
    })
}

fn rejected_row(line: usize, event: &str, error: String) -> ReplayRow {
    ReplayRow {
        line,
        event: event.to_owned(),
        signal: "rejected".into(),
        state: "unchanged".into(),
        warning: None,
        error: Some(error),
    }
}

fn state_label(state: &LifecycleState) -> String {
    let status = state.status.as_str();
    if state.compacting {
        return format!("{status}/compacting");
    }
    match state.phase {
        TurnPhase::Idle => status.into(),
        TurnPhase::Reasoning => format!("{status}/reasoning"),
        TurnPhase::Acting => format!("{status}/acting"),
        TurnPhase::Parked => format!("{status}/parked"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_from_root_refuses_builtin_kinds_aliases_and_variants() {
        let root = tempfile::tempdir().unwrap();
        for name in ["claude", "agy", "mcode", "opencode-mini"] {
            let err = check_from_root(root.path(), name, None, None)
                .err()
                .expect("built-in name must refuse check");
            assert_eq!(
                err,
                format!("agent kind `{name}` is built-in — nothing to check")
            );
        }
    }
}
