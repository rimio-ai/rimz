//! Context-fill, model, and reasoning-effort folding over `log.rs`.

use jiff::Timestamp;

use super::log::{RecordKind, SessionLog};
use crate::agents::context::reading::{CallSplit, ContextReading};
use crate::agents::model_display::display_model_for_kind;
use crate::agents::{
    AgentTokenUsage, AgentUsageSummary, FieldPatch, LocalContextPatch, LocalTokenPatch,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Occupancy {
    NoneYet,
    Measured {
        call: CallSplit,
        observed_at: Timestamp,
    },
    PostCompactionUnknown {
        observed_at: Timestamp,
    },
}

struct ContextSummary {
    model_id: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    occupancy: Occupancy,
}

fn summarize(log: &SessionLog) -> ContextSummary {
    let mut model_id: Option<String> = None;
    let mut effort: Option<String> = None;
    let mut context_window: Option<u64> = None;
    let mut occupancy = Occupancy::NoneYet;

    for record in log.records_from(0) {
        match &record.kind {
            RecordKind::RequestHeader {
                model,
                reasoning_effort,
                ..
            } => {
                if let Some(model) = model {
                    model_id = Some(model.clone());
                }
                effort = reasoning_effort.clone();
            }
            RecordKind::ModelSelection {
                model,
                reasoning_effort,
                ..
            } => {
                if let Some(model) = model {
                    model_id = Some(model.clone());
                }
                effort = reasoning_effort.clone();
            }
            RecordKind::RequestContext {
                model,
                context_window: window,
                ..
            } => {
                if let Some(model) = model {
                    model_id = Some(model.clone());
                }
                context_window = *window;
            }
            RecordKind::AssistantMessage { model, usage, .. } => {
                if let Some(model) = model {
                    model_id = Some(model.clone());
                }
                if let Some(call) = usage.and_then(|usage| {
                    CallSplit::new(
                        Some(usage.input_tokens),
                        usage.cache_write_tokens,
                        usage.cache_read_tokens,
                        Some(usage.output_tokens),
                    )
                    .filter(|call| !call.is_zero_input())
                }) {
                    occupancy = Occupancy::Measured {
                        call,
                        observed_at: record.time,
                    };
                }
            }
            RecordKind::CompactionSummary { .. } => {
                occupancy = Occupancy::PostCompactionUnknown {
                    observed_at: record.time,
                };
            }
            RecordKind::UserMessage { source_kind, .. }
                if source_kind.as_deref() == Some("compact-checkpoint") =>
            {
                occupancy = Occupancy::PostCompactionUnknown {
                    observed_at: record.time,
                };
            }
            RecordKind::TurnStart
            | RecordKind::TurnEnd { .. }
            | RecordKind::ApprovalAsked { .. }
            | RecordKind::ApprovalDecided { .. }
            | RecordKind::ToolCall { .. }
            | RecordKind::ToolResult { .. }
            | RecordKind::UserMessage { .. }
            | RecordKind::AssistantAttempt { .. }
            | RecordKind::SubagentCatalog { .. }
            | RecordKind::SubagentDescriptor { .. }
            | RecordKind::SessionEndSeed { .. } => {}
        }
    }

    ContextSummary {
        model_id,
        effort,
        context_window,
        occupancy,
    }
}

pub(super) fn folded_usage(log: &SessionLog) -> Option<AgentUsageSummary> {
    let summary = summarize(log);
    match summary.occupancy {
        Occupancy::Measured { call, .. } => Some(
            AgentUsageSummary::from_reading(ContextReading::from_call(call, Timestamp::UNIX_EPOCH))
                .with_context_window(summary.context_window),
        ),
        Occupancy::PostCompactionUnknown { .. } => {
            Some(AgentUsageSummary::cleared().with_context_window(summary.context_window))
        }
        Occupancy::NoneYet => None,
    }
}

pub(super) fn refresh_context(log: &SessionLog) -> LocalContextPatch {
    let summary = summarize(log);
    let (model_id, model_display_name) = match summary.model_id {
        Some(id) => {
            let display = model_display_name(&id);
            (FieldPatch::Set(id), FieldPatch::Set(display))
        }
        None => (FieldPatch::Keep, FieldPatch::Keep),
    };
    let effort = match summary.effort {
        Some(effort) => FieldPatch::Set(effort),
        None => FieldPatch::Clear,
    };
    let tokens = match summary.occupancy {
        Occupancy::Measured { call, observed_at } => {
            LocalTokenPatch::ReplaceCurrentPreservingSession(Some(
                AgentTokenUsage::from_reading(ContextReading::from_call(call, observed_at))
                    .with_context_window(summary.context_window),
            ))
        }
        Occupancy::PostCompactionUnknown { observed_at } => {
            LocalTokenPatch::ReplaceCurrentPreservingSession(Some(
                AgentTokenUsage::cleared(observed_at).with_context_window(summary.context_window),
            ))
        }
        Occupancy::NoneYet => LocalTokenPatch::PreserveEstablished(
            summary
                .context_window
                .map(|window| AgentTokenUsage::default().with_context_window(Some(window))),
        ),
    };

    LocalContextPatch {
        model_id,
        model_display_name,
        effort,
        tokens,
        ..LocalContextPatch::default()
    }
}

/// Format a DeepSeek model id using RimZ's shared display formatter, falling back
/// to the raw id when formatting produces an empty string.
pub(super) fn model_display_name(model_id: &str) -> String {
    let formatted = display_model_for_kind(model_id, Some("deepseek"));
    if formatted.is_empty() {
        model_id.to_owned()
    } else {
        formatted
    }
}

#[cfg(test)]
pub(super) fn context_model_fixture() -> crate::agents::ContextModelFixture {
    const BODY: &str = concat!(
        r#"{"type":"session","version":4,"id":"sess-effort","createdAt":1760000000000,"cwd":"/workspace/project","isSeeded":false,"delegationDepth":0}"#,
        "\n",
        r#"{"type":"request/header","seq":0,"time":1760000001000,"data":{"header":{"config":{"provider":"deepseek-official","model":"deepseek-flash","reasoningEffort":"high"}},"reason":"initial"}}"#,
        "\n",
        r#"{"type":"request/context","seq":1,"time":1760000001100,"data":{"provider":"deepseek-official","model":"deepseek-flash","contextWindow":1048576}}"#,
        "\n",
        r#"{"type":"assistant/message","seq":2,"time":1760000002000,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"id":"a1","role":"assistant","content":[{"type":"text","text":"ok"}],"source":{"kind":"model","provider":"deepseek-official","model":"deepseek-flash"}},"stream":[],"usage":{"inputTokens":1000,"outputTokens":100}}}"#,
        "\n",
    );
    crate::agents::ContextModelFixture {
        effort: "high",
        producer: crate::agents::ContextModelProducer::Local {
            agent_id: "sess-effort",
            files: vec![("session.v4.jsonl", BODY)],
            home_env: &["DSH_HOME"],
        },
    }
}
