//! Latest-wins per-subagent context sidecar.
//!
//! Per-child enrichment from the RimZ Claude mod (`rimz mod feed`: a child's
//! type, model, effort, description, cost, and start time) is written here —
//! one atomic file per `(kind, agent_id)` child under the runtime
//! `subagent_context/` dir — and folded into the snapshot read-side by
//! [`crate::store::snapshot::SidebarSnapshot::with_subagent_context`]. Like its
//! [`crate::store::agent_context`] sibling it never touches the durable event
//! log: this is display-only latency, not truth ("Durability first",
//! `docs/internals/store.md`).
//!
//! Ownership: the WRITER is always a RimZ CLI producer. The
//! sidebar renderer reads this data only through the snapshot JSON, never this
//! module, so "sidebar is read-only on the store" holds.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::context::{SubagentContext, SubagentObservation, SubagentUsageCursor};
use crate::agents::{AgentDefinition, pricing};
use crate::disk::atomic;
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::sidecar;

/// A child's context sidecar: the enrichment plus the `(kind, agent_id)` it is
/// filed under, so a read can confirm the key — and shrug off a digest collision
/// — instead of trusting the filename.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentContextRecord {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub context: SubagentContext,
    /// Resume state for incremental per-request pricing of this child's
    /// provider transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_cursor: Option<SubagentUsageCursor>,
}

impl sidecar::SidecarRecord for SubagentContextRecord {
    const FILE_PREFIX: &'static str = "sub";

    fn kind(&self) -> &str {
        self.kind.as_str()
    }

    fn agent_id(&self) -> &str {
        self.agent_id.as_str()
    }
}

/// Read-modify-write one child sidecar under its per-record advisory lock.
/// The caller receives the latest valid record and returns both the display
/// context and resumable transcript-pricing cursor to publish.
pub fn update(
    runtime: &RuntimePaths,
    kind: &str,
    agent_id: &str,
    apply: impl FnOnce(Option<&SubagentContextRecord>) -> (SubagentContext, Option<SubagentUsageCursor>),
) -> Result<(), atomic::AtomicErr> {
    sidecar::update(
        runtime,
        &runtime.subagent_context_dir,
        kind,
        agent_id,
        || SubagentContextRecord {
            kind: AgentKind::new_unchecked(kind),
            agent_id: agent_id.into(),
            context: SubagentContext {
                usage: None,
                agent_type: None,
                model: None,
                effort: None,
                description: None,
                cost_usd: None,
                started_at: None,
                observed_at: Timestamp::now(),
            },
            usage_cursor: None,
        },
        |record, existed| {
            let (context, usage_cursor) = apply(existed.then_some(&*record));
            record.context = context;
            record.usage_cursor = usage_cursor;
            true
        },
    )
    .map(|_| ())
}

pub fn write_observations(
    runtime: &RuntimePaths,
    agent: &AgentDefinition,
    payload: &serde_json::Value,
    observations: &[SubagentObservation],
) -> Result<(), atomic::AtomicErr> {
    let (prices, book_fingerprint) =
        pricing::cached_book_with_fingerprint(&runtime.shared_pricing_table_path());
    for observation in observations {
        update(runtime, agent.spec().kind, &observation.agent_id, |prior| {
            let prior_cursor = prior.and_then(|record| record.usage_cursor.as_ref());
            let cursor = agent
                .subagent_cost_cursor(
                    payload,
                    &observation.agent_id,
                    prior_cursor,
                    &prices,
                    book_fingerprint.as_deref(),
                )
                .or_else(|| prior_cursor.cloned());
            let mut context = observation.context.with_cursor(cursor.as_ref());
            if let Some(usage) = context.usage.as_mut() {
                crate::agents::context::reading::normalize_usage_with_shim(
                    agent.spec().kind,
                    crate::agents::context::reading::ReadingChannel::Mod,
                    usage,
                    context.observed_at,
                );
            }
            (context, cursor)
        })?;
    }
    Ok(())
}

thread_local! {
    /// Per-thread parse cache keyed by the full file stamp, including inode.
    /// Normal reads cost one stat per file; deferred caller checks retain
    /// the parse without metadata IO.
    static SUBAGENT_PARSE_CACHE: sidecar::ParseCache<SubagentContextRecord> =
        sidecar::ParseCache::default();
}

/// Read every child's context sidecar. Tolerant: an unreadable or malformed
/// file is skipped, never fatal — enrichment, not correctness. Liveness gating
/// happens at the rollup join.
/// Steady-state cost on a long-lived thread is one stat per file; only a
/// changed file re-reads and re-parses (see `SUBAGENT_PARSE_CACHE`).
pub fn read_all(runtime: &RuntimePaths) -> Vec<SubagentContextRecord> {
    SUBAGENT_PARSE_CACHE.with(|cache| sidecar::read_all(&runtime.subagent_context_dir, cache))
}

/// Deferred keys retain the last parse without a stat; cadence belongs to the caller.
pub(crate) fn read_for_keys<'a>(
    runtime: &RuntimePaths,
    keys: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Vec<SubagentContextRecord> {
    SUBAGENT_PARSE_CACHE
        .with(|cache| sidecar::read_for_keys_with_holds(&runtime.subagent_context_dir, keys, cache))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;
    use jiff::Timestamp;

    fn runtime() -> (tempfile::TempDir, RuntimePaths) {
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(std::path::Path::new("/tmp/subctx-test"));
        let runtime = RuntimePaths::under(id, dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        (dir, runtime)
    }

    fn ctx(observed_at: Timestamp) -> SubagentContext {
        SubagentContext {
            usage: Some(crate::agents::AgentUsageSummary {
                fresh_input_tokens: Some(12_400),
                ..Default::default()
            }),
            agent_type: None,
            model: Some("child-model".to_owned()),
            effort: Some("high".to_owned()),
            description: Some("locate the render seam".to_owned()),
            cost_usd: None,
            started_at: Some(observed_at),
            observed_at,
        }
    }

    #[test]
    fn write_then_read_round_trips() {
        let (_dir, runtime) = runtime();
        let now = Timestamp::now();
        let context = ctx(now);
        update(&runtime, "claude", "child-1", |prior| {
            (
                context.clone(),
                prior.and_then(|record| record.usage_cursor.clone()),
            )
        })
        .unwrap();
        let all = read_all(&runtime);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, "claude");
        assert_eq!(all[0].agent_id, "child-1");
        assert_eq!(
            all[0]
                .context
                .usage
                .as_ref()
                .and_then(crate::agents::AgentUsageSummary::reading)
                .and_then(crate::agents::context::reading::ContextReading::call)
                .map(crate::agents::context::reading::CallSplit::input_tokens),
            Some(12_400)
        );
        assert_eq!(all[0].context.model.as_deref(), Some("child-model"));
        assert_eq!(all[0].context.effort.as_deref(), Some("high"));
        assert_eq!(
            all[0].context.description.as_deref(),
            Some("locate the render seam")
        );
    }

    #[test]
    fn old_record_is_read_liveness_gating_is_the_rollups_job() {
        let (_dir, runtime) = runtime();
        let old = Timestamp::from_second(0).unwrap();
        let context = ctx(old);
        update(&runtime, "claude", "child-old", |prior| {
            (
                context.clone(),
                prior.and_then(|record| record.usage_cursor.clone()),
            )
        })
        .unwrap();

        let all = read_all(&runtime);

        assert_eq!(all.len(), 1);
        assert_eq!(all[0].agent_id, "child-old");
        assert_eq!(all[0].context.observed_at, old);
    }

    #[test]
    fn usage_cursor_round_trips() {
        let (_dir, runtime) = runtime();
        let now = Timestamp::now();
        let cursor = SubagentUsageCursor {
            anchor: None,
            last_call: None,
            transcript_path: "/tmp/parent/subagents/agent-child-1.jsonl".to_owned(),
            offset: 412,
            model: Some("child-model".to_owned()),
            cost_usd: 0.42,
            unpriced: false,
            book_fingerprint: Some("1700000000:412".to_owned()),
            last_request: None,
        };

        update(&runtime, "claude", "child-1", |_| {
            (ctx(now), Some(cursor.clone()))
        })
        .unwrap();

        assert_eq!(read_all(&runtime)[0].usage_cursor, Some(cursor));
    }

    #[test]
    fn usage_cursor_without_book_fingerprint_still_parses() {
        let cursor: SubagentUsageCursor = serde_json::from_str(
            r#"{
                "transcript_path":"child.jsonl",
                "offset":7,
                "cost_usd":0.12,
                "unpriced":true
            }"#,
        )
        .unwrap();

        assert_eq!(cursor.book_fingerprint, None);
        assert!(
            serde_json::to_value(&cursor)
                .unwrap()
                .get("anchor")
                .is_none()
        );
        let mut wire = serde_json::to_value(&cursor).unwrap();
        wire["anchor"] = serde_json::json!(123);
        let anchored: SubagentUsageCursor = serde_json::from_value(wire).unwrap();
        assert_eq!(serde_json::to_value(anchored).unwrap()["anchor"], 123);
    }

    #[test]
    fn pre_feature_record_parses_without_a_cursor_or_cost() {
        let record: SubagentContextRecord = serde_json::from_str(
            r#"{
                "kind":"claude",
                "agent_id":"child-1",
                "context":{
                    "description":"old record",
                    "observed_at":"2026-01-01T00:00:00Z"
                }
            }"#,
        )
        .unwrap();

        assert_eq!(record.context.cost_usd, None);
        assert_eq!(record.context.model, None);
        assert_eq!(record.context.effort, None);
        assert_eq!(record.usage_cursor, None);
    }

    #[test]
    fn legacy_record_with_reporter_parses() {
        for reporter in ["status_line", "mod"] {
            let record: SubagentContextRecord = serde_json::from_str(&format!(
                r#"{{
                    "kind":"claude",
                    "agent_id":"child-1",
                    "context":{{
                        "description":"old record",
                        "observed_at":"2026-01-01T00:00:00Z"
                    }},
                    "reporter":"{reporter}"
                }}"#
            ))
            .unwrap();

            assert_eq!(record.kind, "claude");
            assert_eq!(record.agent_id, "child-1");
            assert_eq!(record.context.description.as_deref(), Some("old record"));
            assert_eq!(record.usage_cursor, None);
        }
    }

    #[test]
    fn update_reads_prior_and_persists_the_returned_cursor() {
        let (_dir, runtime) = runtime();
        let now = Timestamp::now();
        let context = ctx(now);
        update(&runtime, "claude", "child-1", |prior| {
            (
                context.clone(),
                prior.and_then(|record| record.usage_cursor.clone()),
            )
        })
        .unwrap();
        let cursor = SubagentUsageCursor {
            anchor: None,
            last_call: None,
            transcript_path: "child.jsonl".to_owned(),
            offset: 7,
            model: Some("child-model".to_owned()),
            cost_usd: 0.12,
            unpriced: false,
            book_fingerprint: None,
            last_request: None,
        };

        update(&runtime, "claude", "child-1", |prior| {
            let prior = prior.expect("prior record");
            assert_eq!(
                prior.context.description.as_deref(),
                Some("locate the render seam")
            );
            let mut context = prior.context.clone();
            context.cost_usd = cursor.display_cost();
            (context, Some(cursor.clone()))
        })
        .unwrap();

        let record = read_all(&runtime).into_iter().next().unwrap();
        assert_eq!(record.context.cost_usd, Some(0.12));
        assert_eq!(record.usage_cursor, Some(cursor));
    }

    #[test]
    fn write_observations_advances_cursor_updates_model_and_last_call_and_retains_prior() {
        use std::io::Write as _;

        let (_dir, runtime) = runtime();
        let prices_json = r#"{
            "test-subagent-model": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015
            }
        }"#;
        pricing::testkit::seed_cache_at(&runtime.shared_pricing_table_path(), prices_json);

        let transcript_dir = tempfile::tempdir().unwrap();
        let parent = transcript_dir.path().join("session.jsonl");
        let child = transcript_dir
            .path()
            .join("session")
            .join("subagents")
            .join("agent-child-obs.jsonl");
        std::fs::create_dir_all(child.parent().unwrap()).unwrap();
        std::fs::write(&parent, "").unwrap();
        let first_row = serde_json::json!({
            "type": "assistant",
            "agentId": "child-obs",
            "requestId": "req-1",
            "message": {
                "id": "msg-1",
                "model": "test-subagent-model",
                "usage": { "input_tokens": 1000, "output_tokens": 200 }
            }
        });
        std::fs::write(&child, format!("{first_row}\n")).unwrap();

        let agent = crate::agents::definition_by_kind("claude").unwrap();
        let now = Timestamp::from_second(1_760_000_000).unwrap();
        let obs = SubagentObservation {
            agent_id: "child-obs".to_owned(),
            context: SubagentContext {
                usage: None,
                agent_type: Some("Explore".to_owned()),
                model: None,
                effort: Some("medium".to_owned()),
                description: Some("inspect cursor".to_owned()),
                cost_usd: None,
                started_at: Some(now),
                observed_at: now,
            },
        };
        let payload = serde_json::json!({
            "transcript_path": parent.to_string_lossy()
        });
        write_observations(&runtime, agent, &payload, std::slice::from_ref(&obs)).unwrap();

        let first = read_all(&runtime).into_iter().next().unwrap();
        assert!((first.context.cost_usd.unwrap() - 0.006).abs() < 1e-12);
        assert_eq!(first.context.model.as_deref(), Some("test-subagent-model"));
        assert_eq!(
            first
                .context
                .usage
                .as_ref()
                .and_then(|u| u.fresh_input_tokens),
            Some(1000)
        );
        assert_eq!(
            first.context.usage.as_ref().and_then(|u| u.reading_shape),
            Some(crate::agents::context::reading::ReadingShapeMarker::Call)
        );
        assert!(first.usage_cursor.is_some());

        let second_row = serde_json::json!({
            "type": "assistant",
            "agentId": "child-obs",
            "requestId": "req-2",
            "message": {
                "id": "msg-2",
                "model": "test-subagent-model",
                "usage": { "input_tokens": 500, "output_tokens": 100 }
            }
        });
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&child)
            .unwrap();
        writeln!(file, "{second_row}").unwrap();

        write_observations(&runtime, agent, &payload, std::slice::from_ref(&obs)).unwrap();
        let second = read_all(&runtime).into_iter().next().unwrap();
        assert!((second.context.cost_usd.unwrap() - 0.009).abs() < 1e-12);
        assert_eq!(
            second
                .context
                .usage
                .as_ref()
                .and_then(|u| u.fresh_input_tokens),
            Some(500)
        );

        let missing_payload = serde_json::json!({});
        write_observations(
            &runtime,
            agent,
            &missing_payload,
            std::slice::from_ref(&obs),
        )
        .unwrap();
        let retained = read_all(&runtime).into_iter().next().unwrap();
        assert!((retained.context.cost_usd.unwrap() - 0.009).abs() < 1e-12);
        assert_eq!(retained.usage_cursor, second.usage_cursor);
    }
}
