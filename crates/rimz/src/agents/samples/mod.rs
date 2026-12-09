//! Versioned upstream adapter sample corpus and test-only loader.
//!
//! Single home for the sample schema, provenance meanings, citation contract, and sanitization
//! rules. Samples live at `crates/rimz/tests/samples/<adapter>/<version>/<scenario>.json`, outside
//! the shipped crate package, and are read at runtime from `CARGO_MANIFEST_DIR`.
//! Replayed into `crates/rimz/src/agents/support_report/report.json` by
//! `cargo xtask support-report`.
//!
//! # Schema
//!
//! Each file is a JSON object (`deny_unknown_fields`):
//!
//! - `adapter`: canonical built-in kind from [`BUILTINS`] (no aliases or machine plugins), matching
//!   `<adapter>` in the path.
//! - `version`: exact tested upstream release as a `semver::Version` (no `v` prefix), matching
//!   `<version>` in the path.
//! - `scenario`: scenario slug matching `<scenario>.json`.
//! - `provenance`: `captured`, `source-derived`, or `synthetic`.
//! - `citation`: non-empty `docs/externals/agent-adapter/<kind>-reference.md` section plus the
//!   upstream tag, commit, URL, binary observation, or capture date grounding the payload (and what
//!   stays unverified at `version` for `synthetic` samples).
//! - `clock_epoch`: fixed UTC origin (RFC 3339). Inputs fire at `clock_epoch + offset_ms`.
//! - `workspace`: synthetic absolute workspace path used inside payloads (`cwd`, `workspacePaths`).
//! - `steps`: ordered `input` (`offset_ms: u32`, `channel`) and `checkpoint` entries from a fresh
//!   agent, with at least one of each and non-decreasing `offset_ms`.
//!
//! Channels: `hook` (`event`, `payload`), `statusline` (`payload`), `transcript` (`path`, `rows`),
//! and `session_file` (`path`, `rows`). File steps append JSONL `rows` relative to the staged
//! temporary provider home, creating the file when absent. Hook or statusline provider-file fields
//! (`transcript_path`, `transcriptPath`, `agent_transcript_path`) referencing a staged file start
//! with [`PROVIDER_HOME_TOKEN`] (`{{provider_home}}`), expanded via [`resolve_provider_home`], and
//! must match a `transcript` or `session_file` step in the same sample; literal absolute paths
//! without that prefix are rejected.
//!
//! Checkpoints express expected displayed card outcomes via optional `status` ([`AgentStatus`])
//! and nonzero `context_fill_pct` (`u8`, the full-window integer gauge
//! [`AgentCard::context_gauge_percent`](crate::store::snapshot::AgentCard::context_gauge_percent),
//! whatever the [`ContextMeterScale`](crate::config::ContextMeterScale) display setting), with at
//! least one set.
//!
//! # Provenance
//!
//! - `captured`: sanitized verbatim payload from a dated capture at `version`.
//! - `source-derived`: constructed from an exact tagged upstream schema or source, a docs page
//!   pinned to `version`, or a binary observation of `version`, shaped as that release writes it
//!   (fields its writer always sets, such as a paginated Codex rollout's `ordinal`), not only as
//!   its types accept.
//! - `synthetic`: lacks upstream evidence at `version` for the full shape (including shapes
//!   grounded only at another version or on an unversioned living docs page).
//!
//! # Sanitization
//!
//! Minimize payloads to what upstream emits and the scenario tests. Strip credentials, emails,
//! real prompts, host home paths, and real session ids, replacing them with deterministic
//! synthetic values while preserving cross-step joins, ordering, and clock offsets.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::fs;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::registry::BUILTINS;
use crate::agents::state::AgentStatus;

/// Placeholder replaced with the staged temporary provider home directory during replay.
pub(crate) const PROVIDER_HOME_TOKEN: &str = "{{provider_home}}";

/// How a sample's native payloads were grounded at [`Sample::version`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Provenance {
    Captured,
    SourceDerived,
    Synthetic,
}

/// One replayable, version-grounded adapter scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sample {
    pub adapter: String,
    pub version: String,
    pub scenario: String,
    pub provenance: Provenance,
    pub citation: String,
    pub clock_epoch: Timestamp,
    pub workspace: String,
    pub steps: Vec<Step>,
}

/// One loaded sample paired with its file path on disk.
#[derive(Debug)]
pub(crate) struct LoadedSample {
    pub path: PathBuf,
    pub sample: Sample,
}

/// An ordered entry in [`Sample::steps`].
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    Input(InputStep),
    Checkpoint(Checkpoint),
}

/// A native input delivered at `clock_epoch + offset_ms`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputStep {
    pub offset_ms: u32,
    pub channel: ChannelInput,
}

/// Transport channel and native payload for one [`InputStep`].
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChannelInput {
    Hook { event: String, payload: Value },
    Statusline { payload: Value },
    Transcript { path: String, rows: Vec<Value> },
    SessionFile { path: String, rows: Vec<Value> },
}

/// Expected projected card outcome after applying all preceding inputs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkpoint {
    #[serde(default)]
    pub status: Option<AgentStatus>,
    #[serde(default)]
    pub context_fill_pct: Option<u8>,
}

/// Failure loading or validating a scenario sample.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SampleErr {
    #[error("invalid sample: {0}")]
    Invalid(String),
    #[error("{path}: {reason}")]
    File { path: PathBuf, reason: String },
}

impl Sample {
    /// Timestamp of an input step relative to [`Self::clock_epoch`].
    pub(crate) fn step_timestamp(&self, offset_ms: u32) -> Timestamp {
        self.clock_epoch + SignedDuration::from_millis(i64::from(offset_ms))
    }

    /// Payload of the statusline input step at `offset_ms`, or `None` when no statusline push
    /// fires there.
    #[cfg(test)]
    pub(crate) fn statusline_at(&self, offset_ms: u32) -> Option<&Value> {
        self.steps.iter().find_map(|step| match step {
            Step::Input(InputStep {
                offset_ms: at,
                channel: ChannelInput::Statusline { payload },
            }) if *at == offset_ms => Some(payload),
            _ => None,
        })
    }
}

/// Root directory holding the checked-in sample corpus.
pub(crate) fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples")
}

/// Parse and validate one sample JSON document.
pub(crate) fn parse_sample(raw: &str) -> Result<Sample, SampleErr> {
    let sample: Sample =
        serde_json::from_str(raw).map_err(|err| SampleErr::Invalid(err.to_string()))?;
    validate_sample(&sample)?;
    Ok(sample)
}

/// Read, parse, and validate one sample JSON file, reporting `path` on failure.
pub(crate) fn load_sample(path: &Path) -> Result<Sample, SampleErr> {
    let raw = fs::read_to_string(path).map_err(|err| file_err(path, err))?;
    parse_sample(&raw).map_err(|err| file_err(path, err))
}

/// Load every sample in the checked-in corpus, failing with the file path on an invalid entry.
pub(crate) fn corpus() -> Result<Vec<LoadedSample>, SampleErr> {
    corpus_from(&corpus_dir())
}

/// Load every sample under `root` laid out as `<adapter>/<version>/<scenario>.json`.
pub(crate) fn corpus_from(root: &Path) -> Result<Vec<LoadedSample>, SampleErr> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    files.sort();

    let mut loaded = Vec::with_capacity(files.len());
    for path in files {
        let (dir_adapter, dir_version, file_scenario) = expected_key(root, &path)?;
        let sample = load_sample(&path)?;
        if (
            sample.adapter.as_str(),
            sample.version.as_str(),
            sample.scenario.as_str(),
        ) != (
            dir_adapter.as_str(),
            dir_version.as_str(),
            file_scenario.as_str(),
        ) {
            return Err(file_err(
                &path,
                format!(
                    "metadata ({}/{}/{}) does not match path ({dir_adapter}/{dir_version}/{file_scenario})",
                    sample.adapter, sample.version, sample.scenario
                ),
            ));
        }
        loaded.push(LoadedSample { path, sample });
    }
    Ok(loaded)
}

/// Replace leading [`PROVIDER_HOME_TOKEN`] markers in JSON string values with `provider_home`.
pub(crate) fn resolve_provider_home(value: &Value, provider_home: &Path) -> Value {
    let root = provider_home.to_string_lossy();
    let root = root.trim_end_matches('/');
    match value {
        Value::String(text) => {
            if text == PROVIDER_HOME_TOKEN {
                Value::String(root.to_owned())
            } else if let Some(rest) = text.strip_prefix(PROVIDER_HOME_TOKEN)
                && rest.starts_with('/')
            {
                Value::String(format!("{root}{rest}"))
            } else {
                value.clone()
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve_provider_home(item, provider_home))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), resolve_provider_home(v, provider_home)))
                .collect(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

/// Payload fields that adapter decoders read as provider-owned file paths.
const PROVIDER_FILE_PATH_FIELDS: [&str; 3] =
    ["transcript_path", "transcriptPath", "agent_transcript_path"];

fn validate_sample(sample: &Sample) -> Result<(), SampleErr> {
    for (field, value) in [
        ("adapter", sample.adapter.as_str()),
        ("version", sample.version.as_str()),
        ("scenario", sample.scenario.as_str()),
        ("citation", sample.citation.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(SampleErr::Invalid(format!("`{field}` must not be empty")));
        }
    }
    if semver::Version::parse(&sample.version).is_err() {
        return Err(SampleErr::Invalid(format!(
            "`version` must be a semver release such as `1.5.14`, got `{}`",
            sample.version
        )));
    }
    if !Path::new(&sample.workspace).is_absolute() {
        return Err(SampleErr::Invalid(format!(
            "`workspace` must be an absolute path, got `{}`",
            sample.workspace
        )));
    }
    if !BUILTINS.iter().any(|def| def.spec().kind == sample.adapter) {
        return Err(SampleErr::Invalid(format!(
            "unknown built-in adapter kind `{}`",
            sample.adapter
        )));
    }

    let mut materialized = BTreeSet::new();
    let mut referenced = Vec::new();
    let mut prev_offset: Option<u32> = None;
    let mut has_input = false;
    let mut has_checkpoint = false;

    for (index, step) in sample.steps.iter().enumerate() {
        match step {
            Step::Input(input) => {
                has_input = true;
                if let Some(prev) = prev_offset
                    && input.offset_ms < prev
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: offset_ms ({}) must be >= previous ({prev})",
                        input.offset_ms
                    )));
                }
                prev_offset = Some(input.offset_ms);
                match &input.channel {
                    ChannelInput::Hook { payload, .. } | ChannelInput::Statusline { payload } => {
                        for field in PROVIDER_FILE_PATH_FIELDS {
                            let Some(raw) = payload.get(field).and_then(Value::as_str) else {
                                continue;
                            };
                            if let Some(rest) = raw.strip_prefix(PROVIDER_HOME_TOKEN) {
                                let rel = rest.strip_prefix('/').ok_or_else(|| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: `{field}` placeholder must be followed by `/`"
                                    ))
                                })?;
                                referenced.push((index, field, rel));
                            } else if Path::new(raw.trim()).is_absolute() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: `{field}` must use `{PROVIDER_HOME_TOKEN}/` instead of an absolute path"
                                )));
                            }
                        }
                    }
                    ChannelInput::Transcript { path, .. }
                    | ChannelInput::SessionFile { path, .. } => {
                        materialized.insert(path.as_str());
                    }
                }
            }
            Step::Checkpoint(checkpoint) => {
                has_checkpoint = true;
                if checkpoint.status.is_none() && checkpoint.context_fill_pct.is_none() {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint must assert status or context_fill_pct"
                    )));
                }
                if checkpoint.context_fill_pct == Some(0) {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `context_fill_pct` must be nonzero (0% is reachable without a usage report)"
                    )));
                }
            }
        }
    }

    if !has_input {
        return Err(SampleErr::Invalid(
            "`steps` must contain at least one input".to_owned(),
        ));
    }
    if !has_checkpoint {
        return Err(SampleErr::Invalid(
            "`steps` must contain at least one checkpoint".to_owned(),
        ));
    }
    for (index, field, rel) in referenced {
        if !materialized.contains(rel) {
            return Err(SampleErr::Invalid(format!(
                "step {index}: `{field}` references `{rel}`, which no file step materializes"
            )));
        }
    }
    Ok(())
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), SampleErr> {
    let entries = fs::read_dir(dir).map_err(|err| file_err(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| file_err(dir, err))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| file_err(&path, err))?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn expected_key(root: &Path, path: &Path) -> Result<(String, String, String), SampleErr> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    if let [adapter, version, filename] = parts.as_slice()
        && let Some(scenario) = filename.strip_suffix(".json")
    {
        return Ok((
            adapter.as_ref().to_owned(),
            version.as_ref().to_owned(),
            scenario.to_owned(),
        ));
    }
    Err(file_err(
        path,
        "expected layout `<adapter>/<version>/<scenario>.json`",
    ))
}

fn file_err(path: &Path, reason: impl Display) -> SampleErr {
    SampleErr::File {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

mod tests;
