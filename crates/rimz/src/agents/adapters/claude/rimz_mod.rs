//! RimZ's Claude Code mod: the embedded plugin folder hook install writes under
//! the RimZ home, and the settings entry that loads it in every session.
//!
//! The folder's content is stable across RimZ releases and carries its own
//! `MOD_VERSION`: every rewrite of an installed file prints a reload line in
//! each open session of the account, so install writes only a file whose bytes
//! differ. Claude also lays its own `.claude-plugin/types/` beside the files at
//! load; only the files listed here are RimZ's, so only they count as drift.
//!
//! The mod reports through `rimz mod feed --source claude` with one envelope
//! on stdin, `$.agent.list()` inside it as Claude returned it; [`observe`]
//! maps that list onto the child sidecar fields here, so the mod stays a thin
//! forwarder. An unknown field or event is a newer mod's and is ignored.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use super::statusline;
use crate::agents::context::reading::{CallSplit, ContextReading, Occupancy, OccupancyMeasure};
use crate::agents::context::{
    AgentContext, AgentCost, AgentRateLimits, AgentTokenUsage, ModReport, RateLimitWindow,
    SubagentContext, SubagentObservation,
};
use crate::agents::managed_env_list::ManagedEnvPath;
use crate::agents::{
    AgentErr, HookInstallFilePreview, HookInstallFileReport, Result, TurnSettle, TurnSettleOutcome,
    optional_payload_string,
};

const FILES: &[(&str, &str)] = &[
    (
        ".claude-plugin/plugin.json",
        include_str!("rimz_mod/plugin.json"),
    ),
    ("hooks/hooks.json", include_str!("rimz_mod/hooks.json")),
    ("hooks/rimz.ts", include_str!("rimz_mod/rimz.ts")),
];

/// The settings entry that lists `dir` in `env.CLAUDE_CODE_PLUGIN_DIRS`, or,
/// when not `wanted`, that install removes from it.
pub(super) fn env_path(dir: &Path, wanted: bool) -> Result<ManagedEnvPath<'_>> {
    let path = dir.to_str().ok_or_else(|| AgentErr::Install {
        agent: "claude",
        reason: format!(
            "the RimZ mod folder {} is not a UTF-8 path; Claude cannot list it",
            dir.display()
        ),
    })?;
    Ok(ManagedEnvPath {
        key: "CLAUDE_CODE_PLUGIN_DIRS",
        path,
        wanted,
    })
}

/// Each mod file under `dir` whose content differs from the embedded one, with
/// what is there now (`None` when missing).
pub(super) fn previews(dir: &Path) -> Result<Vec<HookInstallFilePreview>> {
    let mut previews = Vec::new();
    for (relative, content) in FILES {
        let path = dir.join(relative);
        let original = crate::agents::read_optional_file("claude", &path)?;
        if original.as_deref() == Some(*content) {
            continue;
        }
        previews.push(HookInstallFilePreview {
            existed: original.is_some(),
            original,
            candidate: (*content).to_owned(),
            path,
        });
    }
    Ok(previews)
}

/// Write each mod file whose content differs, reporting the files written.
pub(super) fn write(dir: &Path) -> Result<Vec<HookInstallFileReport>> {
    let mut written = Vec::new();
    for preview in previews(dir)? {
        crate::agents::provider_file::write_bytes(&preview.path, preview.candidate.as_bytes())?;
        written.push(HookInstallFileReport {
            path: preview.path,
            existed: preview.existed,
        });
    }
    Ok(written)
}

/// Mod files missing, unreadable, or different from the embedded ones. Reads
/// only.
pub(super) fn outdated(dir: &Path) -> Vec<PathBuf> {
    FILES
        .iter()
        .map(|(relative, expected)| (dir.join(relative), *expected))
        .filter(|(path, expected)| {
            std::fs::read(path).map_or(true, |content| content != expected.as_bytes())
        })
        .map(|(path, _)| path)
        .collect()
}

/// The events the mod reports at.
const EVENTS: &[&str] = &[
    "session.start",
    "agent.spawn",
    "tool.call",
    "turn.complete",
    "turn.step",
];

/// The envelope the mod writes. Every field but `v`, `event` and
/// `session_id` may be absent.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Envelope {
    v: Option<String>,
    event: Option<String>,
    session_id: Option<String>,
    transcript_path: Option<String>,
    claude_version: Option<String>,
    agent_id: Option<String>,
    agents: Option<Vec<Value>>,
    /// `$.session.usage()` as Claude answered it, read field by field.
    usage: Option<Value>,
    /// `turn.complete`'s reason (`answer`, `aborted`, ...), kept as Claude
    /// sent it so a reason of another shape drops alone.
    reason: Option<Value>,
    /// A main-loop `turn.step`'s `result.usage`: the request's token split and
    /// the model that answered it, by the id the API reports.
    step: Option<Value>,
}

/// One mod report, or `None` for an envelope not to act on. An agent entry
/// without a usable id drops alone, and so does a usage field of a shape RimZ
/// does not expect.
pub(super) fn observe(payload: &Value) -> Option<ModReport> {
    observe_with(
        payload,
        Timestamp::now(),
        super::read_transcript_tail,
        || std::thread::sleep(ABORT_REREAD_PAUSE),
    )
}

fn observe_with(
    payload: &Value,
    observed_at: Timestamp,
    mut read_tail: impl FnMut(&Path) -> Option<String>,
    mut pause: impl FnMut(),
) -> Option<ModReport> {
    let envelope = Envelope::deserialize(payload).ok()?;
    let event = envelope.event?;
    if !EVENTS.contains(&event.as_str()) {
        return None;
    }
    let non_empty = |value: Option<String>| value.filter(|value| !value.is_empty());
    let subagents = envelope
        .agents
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| observe_agent(entry, observed_at))
        .collect();
    let mut context = envelope.usage.as_ref().map_or_else(
        || AgentContext::new("claude", observed_at),
        |usage| observe_usage(usage, observed_at),
    );
    let provider_version = non_empty(envelope.claude_version);
    context.agent_version.clone_from(&provider_version);
    if let Some(step) = envelope.step.filter(|_| envelope.agent_id.is_none()) {
        observe_step(&step, &mut context);
    }
    let mut report = ModReport {
        session_id: non_empty(envelope.session_id)?,
        mod_version: non_empty(envelope.v)?,
        provider_version,
        subagents,
        readings: context
            .tokens
            .as_ref()
            .is_some_and(|tokens| tokens.context_window_size.is_some()),
        turn_report: false,
        context,
    };
    let Some(path) = non_empty(envelope.transcript_path) else {
        return Some(report);
    };
    let aborted = envelope.reason.as_ref().and_then(Value::as_str) == Some("aborted")
        && envelope.agent_id.is_none();
    let rereads = if aborted { ABORT_REREADS } else { 0 };
    let is_turn_event = matches!(event.as_str(), "tool.call" | "turn.complete");
    for attempt in 0..=rereads {
        if attempt > 0 {
            pause();
        }
        let Some(tail) = read_tail(Path::new(&path)) else {
            return Some(report);
        };
        report.turn_report |= is_turn_event;
        let usage = super::usage_from_tail(&tail, super::TranscriptUsageScope::Root, false);
        if let Some(fast) = usage.fast {
            report.context.fast = Some(fast);
        }
        if event != "turn.step" {
            fall_back_to_the_tail(&mut report.context, usage);
        }
        match statusline::detect_resting_turn(&tail) {
            Some(statusline::RestingTurnOutcome::Interrupted(at)) => {
                report.context.settle = Some(TurnSettle::new(at, TurnSettleOutcome::Interrupted));
                return Some(report);
            }
            Some(statusline::RestingTurnOutcome::Died(error)) => {
                report.context.turn_error = Some(error);
                return Some(report);
            }
            None => {}
        }
    }
    Some(report)
}

/// `$.session.usage()` (`{context: {tokens?, window, percent?}, rateLimits:
/// [{kind, percentUsed, resetsAt?}], cost: {usd}}`) as the session's sparse
/// reading: the same engine figures the statusline carries as
/// `total_input_tokens`, `context_window_size`, `used_percentage`, its rate
/// windows and `total_cost_usd`. `resetsAt` is ISO text where the statusline
/// sends epoch seconds.
fn observe_usage(usage: &Value, observed_at: Timestamp) -> AgentContext {
    let context = usage.get("context");
    let number = |field: &str| context?.get(field)?.as_u64();
    let window = number("window").filter(|window| *window > 0);
    let raw_tokens = number("tokens");
    let raw_pct = context.and_then(|c| c.get("percent")?.as_f64());
    let reading = raw_tokens
        .map(Occupancy::tokens)
        .or_else(|| raw_pct.and_then(Occupancy::percent))
        .map(|occ| {
            ContextReading::occupancy_only(occ, OccupancyMeasure::CallInput, observed_at)
                .with_optional_companion_percent(raw_pct.filter(|_| window.is_none()))
        });
    let tokens = match reading {
        Some(reading) => Some(AgentTokenUsage::from_reading(reading).with_context_window(window)),
        None if window.is_some() => {
            Some(AgentTokenUsage::cleared(observed_at).with_context_window(window))
        }
        None => None,
    };
    let windows: Vec<RateLimitWindow> = usage
        .get("rateLimits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|window| {
            let resets_at = window
                .get("resetsAt")
                .and_then(Value::as_str)
                .and_then(|raw| raw.parse().ok());
            statusline::rate_window(
                window.get("kind")?.as_str()?,
                window.get("percentUsed").and_then(Value::as_f64),
                resets_at,
            )
        })
        .collect();
    let cost = usage
        .get("cost")
        .and_then(|cost| cost.get("usd")?.as_f64())
        .filter(|usd| usd.is_finite() && *usd >= 0.0)
        .map(|usd| AgentCost {
            total_cost_usd: Some(usd),
            ..AgentCost::default()
        });
    AgentContext {
        tokens,
        rate_limits: (!windows.is_empty())
            .then(|| AgentRateLimits { windows }.stamped_at(observed_at)),
        cost,
        ..AgentContext::new("claude", observed_at)
    }
}

fn observe_step(step: &Value, context: &mut AgentContext) {
    context.model_id = optional_payload_string(step, &["model"]);
    let count = |field: &str| step.get(field)?.as_u64();
    let (Some(input), Some(output), Some(cache_creation), Some(cache_read)) = (
        count("input_tokens"),
        count("output_tokens"),
        count("cache_creation_input_tokens"),
        count("cache_read_input_tokens"),
    ) else {
        return;
    };
    let Some(call) = CallSplit::new(
        Some(input),
        Some(cache_creation),
        Some(cache_read),
        Some(output),
    ) else {
        return;
    };
    let tokens = context.tokens.get_or_insert_with(AgentTokenUsage::default);
    let reading = match tokens.reading() {
        Some(prior) => {
            ContextReading::provider_and_call(prior.occupancy(), call, context.observed_at)
                .with_optional_companion_percent(prior.companion_percent())
        }
        None => ContextReading::from_call(call, context.observed_at),
    };
    tokens.write_reading(reading);
}

/// How many more times an `aborted` turn end reads the transcript for the
/// interruption row, and how long it waits before each read: Claude reports
/// the turn's end 45 to 100 ms before that row reaches the file.
const ABORT_REREADS: u32 = 5;
const ABORT_REREAD_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// The model and the correlated split of the tail's newest request, for a
/// report whose own reading lacks them.
fn fall_back_to_the_tail(context: &mut AgentContext, usage: super::TranscriptUsage) {
    if context.model_id.is_none() {
        context.model_id = usage.model;
    }
    let Some(tokens) = context.tokens.as_mut() else {
        return;
    };
    let Some(existing) = tokens.reading() else {
        return;
    };
    let super::TranscriptReading::Call(Some(call)) = usage.reading else {
        return;
    };
    let Some(joined) = existing.join_matching_call(call) else {
        return;
    };
    tokens.write_reading(joined);
}

fn observe_agent(entry: &Value, observed_at: Timestamp) -> Option<SubagentObservation> {
    let text = |field: &str| optional_payload_string(entry, &[field]);
    let effort = |holder: Option<&Value>| match holder?.get("effort")? {
        Value::String(level) if !level.is_empty() => Some(level.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    };
    Some(SubagentObservation {
        agent_id: text("id")?,
        context: SubagentContext {
            usage: None,
            agent_type: text("type"),
            model: text("model"),
            effort: effort(Some(entry)).or_else(|| effort(entry.get("lastRequest"))),
            description: text("description"),
            cost_usd: None,
            started_at: entry.get("startTime").and_then(value_as_timestamp),
            observed_at,
        },
    })
}

fn value_as_timestamp(value: &Value) -> Option<Timestamp> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .and_then(epoch_to_timestamp),
        Value::String(s) => {
            let s = s.trim();
            s.parse::<Timestamp>()
                .ok()
                .or_else(|| s.parse::<i64>().ok().and_then(epoch_to_timestamp))
        }
        _ => None,
    }
}

fn epoch_to_timestamp(value: i64) -> Option<Timestamp> {
    const EPOCH_MS_THRESHOLD: u64 = 100_000_000_000;
    if value.unsigned_abs() >= EPOCH_MS_THRESHOLD {
        Timestamp::from_millisecond(value).ok()
    } else {
        Timestamp::from_second(value).ok()
    }
}

#[cfg(test)]
mod tests;
