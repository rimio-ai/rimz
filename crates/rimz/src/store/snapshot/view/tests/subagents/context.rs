use super::*;

use crate::agents::context::SubagentContext;
use crate::agents::context::reading::{ContextFill, ReadingShapeMarker};

#[test]
fn with_subagent_context_enriches_matching_children_and_preserves_lifecycle_type() {
    let parent = agent("claude", "sess-root", AgentStatus::Running, 100);
    let mut child = child_state("sess-root", "child-1", AgentStatus::Running, 5);
    child.model = None;
    child.usage = serde_json::from_value(serde_json::json!({"output_tokens": 9})).unwrap();
    let mut stopped = child_state("sess-root", "stopped-1", AgentStatus::Success, 5);
    stopped.usage.set_call_split(Some(50_000), None, None, None);
    let mut fork = child_state("sess-root", "fork-1", AgentStatus::Running, 5);
    fork.task = None;
    let mut typed = child_state("sess-root", "typed-1", AgentStatus::Running, 5);
    typed.task = Some("review".to_owned());
    typed.model = Some("lifecycle-model".to_owned());
    typed.usage.set_call_split(Some(42), None, None, None);
    let started = ago(100);

    let snapshot = room(vec![parent, child, fork, typed, stopped]);
    let folded = snapshot.with_subagent_context(vec![
        record(
            "child-1",
            SubagentContext {
                usage: Some({
                    let mut usage = crate::agents::AgentUsageSummary::from_call_split(
                        Some(12_400),
                        None,
                        None,
                        None,
                    )
                    .with_context_window(Some(200_000));
                    usage.context_capacity = Some(400_000);
                    usage
                }),
                agent_type: None,
                model: Some("child-model".to_owned()),
                effort: Some("high".to_owned()),
                description: Some("locate the render path".to_owned()),
                cost_usd: Some(0.42),
                started_at: Some(started),
                observed_at: epoch(),
            },
        ),
        record(
            "fork-1",
            SubagentContext {
                usage: None,
                agent_type: Some("Explore".to_owned()),
                model: None,
                effort: None,
                description: Some("search the store".to_owned()),
                cost_usd: None,
                started_at: None,
                observed_at: epoch(),
            },
        ),
        record(
            "typed-1",
            SubagentContext {
                usage: None,
                agent_type: Some("SomethingElse".to_owned()),
                model: Some("sidecar-model".to_owned()),
                effort: Some("low".to_owned()),
                description: None,
                cost_usd: None,
                started_at: None,
                observed_at: epoch(),
            },
        ),
        record(
            "stopped-1",
            SubagentContext {
                usage: Some(crate::agents::AgentUsageSummary::from_call_split(
                    Some(12_400),
                    None,
                    None,
                    None,
                )),
                agent_type: None,
                model: None,
                effort: None,
                description: None,
                cost_usd: None,
                started_at: None,
                observed_at: epoch(),
            },
        ),
        record(
            "ghost",
            SubagentContext {
                usage: None,
                agent_type: None,
                model: None,
                effort: None,
                description: Some("nowhere".to_owned()),
                cost_usd: None,
                started_at: None,
                observed_at: epoch(),
            },
        ),
    ]);

    let child = rollup_agent(&folded, "child-1");
    assert_eq!(
        child.subagent_description.as_deref(),
        Some("locate the render path")
    );
    assert_eq!(
        child.context_fill().and_then(ContextFill::tokens),
        Some(12_400)
    );
    assert_eq!(
        sub_agent_from_state(child, epoch(), false, 1_800).tokens,
        Some(crate::store::snapshot::SubAgentTokens::Window(12_400))
    );
    assert_eq!(
        child.usage.reading_call().and_then(|c| c.raw_output()),
        None
    );
    assert_eq!(child.usage.reading_shape(), Some(ReadingShapeMarker::Call));
    assert_eq!(child.usage.context_window, Some(200_000));
    assert_eq!(child.usage.context_capacity, Some(400_000));
    assert_eq!(child.subagent_cost_usd, Some(0.42));
    assert_eq!(child.subagent_started_at, Some(started));
    assert_eq!(child.model.as_deref(), Some("child-model"));
    assert_eq!(child.effort.as_deref(), Some("high"));

    // A lifecycle split recorded at stop outlives the older sidecar reading.
    let stopped = rollup_agent(&folded, "stopped-1");
    assert_eq!(
        sub_agent_from_state(stopped, epoch(), false, 1_800).tokens,
        Some(crate::store::snapshot::SubAgentTokens::Window(50_000))
    );

    let fork = rollup_agent(&folded, "fork-1");
    assert_eq!(fork.task.as_deref(), Some("Explore"));
    assert_eq!(fork.subagent_cost_usd, None);
    assert_eq!(
        fork.subagent_description.as_deref(),
        Some("search the store")
    );

    let typed = rollup_agent(&folded, "typed-1");
    assert_eq!(typed.context_fill().and_then(ContextFill::tokens), Some(42));
    assert_eq!(
        sub_agent_from_state(typed, epoch(), false, 1_800).tokens,
        Some(crate::store::snapshot::SubAgentTokens::Window(42))
    );
    assert_eq!(
        typed.task.as_deref(),
        Some("review"),
        "lifecycle-established task is not overwritten by enrichment",
    );
    assert_eq!(
        typed.model.as_deref(),
        Some("lifecycle-model"),
        "lifecycle-established model is not overwritten by enrichment",
    );
    assert!(folded.agents.iter().all(|a| a.agent_id != "ghost"));
}

#[test]
fn with_subagent_context_preserves_marked_reading_without_rewriting_through_shim() {
    use crate::agents::AgentUsageSummary;
    use crate::agents::context::reading::{CallSplit, ContextReading};

    let parent = agent("claude", "parent-1", AgentStatus::Running, 100);
    let child = child_state("parent-1", "marked-child", AgentStatus::Running, 10);
    let split = CallSplit::new(Some(300), Some(1_200), Some(20_000), Some(400)).unwrap();
    let reading = ContextReading::from_call(split, jiff::Timestamp::UNIX_EPOCH);
    let marked = AgentUsageSummary::from_reading(reading);

    let snapshot = room(vec![parent, child]);
    let folded = snapshot.with_subagent_context(vec![record(
        "marked-child",
        SubagentContext {
            usage: Some(marked),
            agent_type: Some("Explore".to_owned()),
            model: None,
            effort: None,
            description: None,
            cost_usd: None,
            started_at: None,
            observed_at: epoch(),
        },
    )]);

    let enriched = rollup_agent(&folded, "marked-child");
    assert_eq!(enriched.usage.reading(), Some(reading));
    assert_eq!(
        enriched.context_fill().and_then(ContextFill::tokens),
        Some(21_500)
    );
    assert_eq!(
        enriched.context_fill().and_then(ContextFill::call),
        Some(split)
    );
}

fn record(agent_id: &str, context: SubagentContext) -> SubagentContextRecord {
    SubagentContextRecord {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: agent_id.into(),
        context,
        usage_cursor: None,
    }
}
