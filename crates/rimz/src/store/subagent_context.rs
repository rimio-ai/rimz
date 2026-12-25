use serde::{Deserialize, Serialize};

use crate::agents::context::{SubagentContext, SubagentObservation, SubagentUsageCursor};
use crate::agents::{AgentDefinition, pricing};
use crate::disk::atomic;
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::sidecar;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentContextRecord {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub context: SubagentContext,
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
        |prior: Option<SubagentContextRecord>| {
            let (context, usage_cursor) = apply(prior.as_ref());
            Some(SubagentContextRecord {
                kind: AgentKind::new_unchecked(kind),
                agent_id: agent_id.into(),
                context,
                usage_cursor,
            })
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
    if observations.is_empty() {
        return Ok(());
    }
    let cached_prices = std::cell::OnceCell::new();
    let prices = || {
        let (book, fingerprint) = cached_prices.get_or_init(|| {
            pricing::cached_book_with_fingerprint(&runtime.shared_pricing_table_path())
        });
        (std::sync::Arc::clone(book), fingerprint.clone())
    };
    for observation in observations {
        update(runtime, agent.spec().kind, &observation.agent_id, |prior| {
            let prior_cursor = prior.and_then(|record| record.usage_cursor.as_ref());
            let cursor = agent
                .subagent_cost_cursor(payload, &observation.agent_id, prior_cursor, &prices)
                .or_else(|| prior_cursor.cloned());
            let context = observation.context.with_cursor(cursor.as_ref());
            (context, cursor)
        })?;
    }
    Ok(())
}

thread_local! {
    static SUBAGENT_PARSE_CACHE: sidecar::ParseCache<SubagentContextRecord> =
        sidecar::ParseCache::default();
}

#[cfg(any(test, feature = "testkit"))]
pub fn read_all(runtime: &RuntimePaths) -> Vec<SubagentContextRecord> {
    SUBAGENT_PARSE_CACHE.with(|cache| sidecar::read_all(&runtime.subagent_context_dir, cache))
}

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
    use crate::agents::context::reading::{CallSplit, ContextReading, ReadingShapeMarker};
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
            usage: Some(crate::agents::AgentUsageSummary::from_call_split(
                Some(12_400),
                None,
                None,
                None,
            )),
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
                .and_then(ContextReading::call)
                .map(CallSplit::input_tokens),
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
                .and_then(|u| u.reading_call())
                .and_then(|c| c.raw_fresh_input()),
            Some(1000)
        );
        assert_eq!(
            first.context.usage.as_ref().and_then(|u| u.reading_shape()),
            Some(ReadingShapeMarker::Call)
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
                .and_then(|u| u.reading_call())
                .and_then(|c| c.raw_fresh_input()),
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

    #[test]
    fn write_observations_loads_pricing_book_only_when_cursor_needs_it() {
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
        let subagents = transcript_dir.path().join("session").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(&parent, "").unwrap();
        for child_id in ["child-a", "child-b"] {
            let row = serde_json::json!({
                "type": "assistant",
                "agentId": child_id,
                "requestId": format!("req-{child_id}"),
                "message": {
                    "id": format!("msg-{child_id}"),
                    "model": "test-subagent-model",
                    "usage": { "input_tokens": 1000, "output_tokens": 200 }
                }
            });
            std::fs::write(
                subagents.join(format!("agent-{child_id}.jsonl")),
                format!("{row}\n"),
            )
            .unwrap();
        }

        let claude = crate::agents::definition_by_kind("claude").unwrap();
        let codex = crate::agents::definition_by_kind("codex").unwrap();
        let now = Timestamp::from_second(1_760_000_000).unwrap();
        let make_obs = |agent_id: &str| SubagentObservation {
            agent_id: agent_id.to_owned(),
            context: SubagentContext {
                usage: None,
                agent_type: Some("Explore".to_owned()),
                model: None,
                effort: None,
                description: None,
                cost_usd: None,
                started_at: Some(now),
                observed_at: now,
            },
        };
        let payload = serde_json::json!({
            "transcript_path": parent.to_string_lossy()
        });
        let obs_a = make_obs("child-a");
        let obs_b = make_obs("child-b");

        pricing::testkit::reset_cached_book();
        let before = pricing::testkit::book_loads();

        write_observations(&runtime, claude, &payload, &[]).unwrap();
        assert_eq!(
            pricing::testkit::book_loads(),
            before,
            "empty observations must not load the pricing book"
        );

        write_observations(&runtime, codex, &payload, std::slice::from_ref(&obs_a)).unwrap();
        assert_eq!(
            pricing::testkit::book_loads(),
            before,
            "providers without subagent_cost_cursor must not load the pricing book"
        );

        write_observations(
            &runtime,
            claude,
            &serde_json::json!({}),
            std::slice::from_ref(&obs_a),
        )
        .unwrap();
        assert_eq!(
            pricing::testkit::book_loads(),
            before,
            "claude payload without transcript_path must not load the pricing book"
        );

        write_observations(&runtime, claude, &payload, &[obs_a, obs_b]).unwrap();
        assert_eq!(
            pricing::testkit::book_loads(),
            before + 1,
            "pricing book should load once across multiple claude observations with transcript_path"
        );

        let all = read_all(&runtime);
        let claude_rows: Vec<_> = all.iter().filter(|r| r.kind == "claude").collect();
        assert_eq!(claude_rows.len(), 2);
        for row in claude_rows {
            assert!((row.context.cost_usd.unwrap() - 0.006).abs() < 1e-12);
        }
    }
}
