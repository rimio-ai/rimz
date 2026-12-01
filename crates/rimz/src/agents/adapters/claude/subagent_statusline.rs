//! Structured parser for Claude Code's `subagentStatusLine` JSON.
//!
//! Claude `exec`s its configured `subagentStatusLine` command to render each
//! child row in the agent panel and pipes it `columns` plus a `tasks` array (see
//! `docs/externals/agent-adapter/claude-reference.md`). This module reads that
//! blob field by field and projects one [`SubagentObservation`] per
//! attributable task. Every field is optional, unknown keys ride along, and one
//! malformed value drops only its own datum — enrichment is never correctness.

use jiff::Timestamp;
use serde_json::Value;

use crate::agents::context::{SubagentContext, SubagentObservation};

/// Project a `subagentStatusLine` JSON object into per-child observations.
/// Non-object payloads, non-array `tasks`, non-object rows, and id-less rows
/// drop without disturbing healthy siblings.
pub(super) fn observe_payload(payload: &Value, observed_at: Timestamp) -> Vec<SubagentObservation> {
    payload
        .as_object()
        .and_then(|fields| fields.get("tasks"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|task| {
            observe_entry(
                task,
                "agentType",
                |entry| {
                    entry
                        .get("effort")
                        .and_then(Value::as_str)
                        .filter(|effort| !effort.is_empty())
                        .map(str::to_owned)
                },
                observed_at,
            )
        })
        .collect()
}

/// Project one subagent row from either `subagentStatusLine` (`agentType`) or
/// the RimZ mod's `$.agent.list()` (`type`), reading each field independently so
/// one unexpected shape drops only its own datum.
pub(super) fn observe_entry(
    entry: &Value,
    agent_type_key: &str,
    effort: impl FnOnce(&Value) -> Option<String>,
    observed_at: Timestamp,
) -> Option<SubagentObservation> {
    let text = |field: &str| {
        entry
            .get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Some(SubagentObservation {
        agent_id: text("id")?,
        context: SubagentContext {
            usage: None,
            agent_type: text(agent_type_key),
            model: text("model"),
            effort: effort(entry),
            description: text("description"),
            cost_usd: None,
            started_at: entry.get("startTime").and_then(value_as_timestamp),
            observed_at,
        },
    })
}

/// `startTime` as a `Timestamp`, tolerating the unit drift the upstream doc
/// leaves open: an RFC 3339 string, or an epoch number/stringified-number in
/// seconds or milliseconds (disambiguated by magnitude).
pub(super) fn value_as_timestamp(value: &Value) -> Option<Timestamp> {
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

/// An epoch integer to a `Timestamp`, treating a value at or past the threshold
/// as milliseconds and a smaller one as seconds. The cut (1e11) sits well above
/// any plausible seconds epoch (~1.7e9) and well below the same instant in
/// milliseconds (~1.7e12), so the two never alias.
fn epoch_to_timestamp(value: i64) -> Option<Timestamp> {
    const EPOCH_MS_THRESHOLD: u64 = 100_000_000_000;
    if value.unsigned_abs() >= EPOCH_MS_THRESHOLD {
        Timestamp::from_millisecond(value).ok()
    } else {
        Timestamp::from_second(value).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn observe(value: serde_json::Value) -> Vec<SubagentObservation> {
        observe_payload(&value, Timestamp::from_second(1_700_000_100).unwrap())
    }

    #[test]
    fn full_payload_projects_every_task() {
        let obs = observe(json!({
            "columns": 80,
            "tasks": [
                {
                    "id": "child-1",
                    "agentType": "Explore",
                    "model": "claude-opus-4-6",
                    "effort": "high",
                    "status": "running",
                    "description": "locate the render seam",
                    "startTime": 1_700_000_000
                },
                {
                    "id": "child-2",
                    "agentType": "review",
                    "description": "audit the trust hash",
                    "startTime": 1_700_000_055
                }
            ]
        }));
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0].agent_id, "child-1");
        assert_eq!(obs[0].context.agent_type.as_deref(), Some("Explore"));
        assert_eq!(obs[0].context.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(obs[0].context.effort.as_deref(), Some("high"));
        assert_eq!(
            obs[0].context.description.as_deref(),
            Some("locate the render seam")
        );
        assert_eq!(obs[0].context.usage, None);
        assert_eq!(
            obs[0].context.started_at,
            Some(Timestamp::from_second(1_700_000_000).unwrap())
        );
        assert_eq!(obs[1].agent_id, "child-2");
        assert_eq!(obs[1].context.agent_type.as_deref(), Some("review"));
    }

    #[test]
    fn malformed_sparse_and_empty_tasks_are_tolerated() {
        assert!(observe(json!({ "tasks": [{ "description": "orphan" }] })).is_empty());
        assert!(observe(json!({})).is_empty());
        assert!(observe(json!({ "tasks": [] })).is_empty());

        let obs = observe(json!({ "tasks": [{ "id": "child-1" }] }));
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].context.agent_type, None);
        assert_eq!(obs[0].context.model, None);
        assert_eq!(obs[0].context.effort, None);
        assert_eq!(obs[0].context.description, None);
        assert_eq!(obs[0].context.usage, None);
        assert_eq!(obs[0].context.started_at, None);

        // An empty `agentType` string is not a useful label — treat it as absent so
        // fork agents without a type don't render as an empty name.
        let obs = observe(json!({ "tasks": [{ "id": "c", "agentType": "" }] }));
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].context.agent_type, None);

        let obs = observe(json!({
            "tasks": [
                "bad",
                { "id": 7, "agentType": "Explore" },
                { "id": "c", "description": "still here", "model": 123, "effort": "high", "startTime": i64::MIN, "tokenSamples": [1, 2] },
                { "id": "c2", "model": "claude-haiku-4-5" }
            ]
        }));
        assert_eq!(obs.len(), 2);
        assert_eq!(
            (
                obs[0].context.description.as_deref(),
                obs[0].context.model.as_deref(),
                obs[0].context.effort.as_deref(),
                obs[0].context.started_at,
                obs[0].context.usage.as_ref(),
            ),
            (Some("still here"), None, Some("high"), None, None)
        );
        assert_eq!(
            (obs[1].agent_id.as_str(), obs[1].context.model.as_deref()),
            ("c2", Some("claude-haiku-4-5"))
        );
        assert_eq!(value_as_timestamp(&json!("not-a-date")), None);
        assert_eq!(value_as_timestamp(&json!(i64::MIN)), None);
    }

    #[test]
    fn task_kind_is_not_an_agent_type() {
        let obs = observe(json!({ "tasks": [{ "id": "c", "type": "local_agent" }] }));
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].context.agent_type, None);
    }

    #[test]
    fn start_time_accepts_seconds_millis_and_rfc3339_strings() {
        for start_time in [
            json!(1_700_000_000_000_i64),
            json!("2023-11-14T22:13:20Z"),
            json!("1700000000"),
        ] {
            let obs = observe(json!({ "tasks": [{ "id": "c", "startTime": start_time }] }));
            assert_eq!(
                obs[0].context.started_at,
                Some(Timestamp::from_second(1_700_000_000).unwrap())
            );
        }
    }
}
