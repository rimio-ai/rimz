use serde::Deserialize;

use crate::agents::definition::ToolClassification;
use crate::agents::{AgentHookClass, AgentRateLimits, AskKind, LifecycleSignal, ToolEffect};
use crate::transcript::AskQuestion;

use super::manifest::PROTOCOL_VERSION;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum EnvelopeParseError {
    InvalidJson(String),
    UnsupportedProtocol {
        found: u32,
    },
    EventNameMismatch {
        expected: String,
        found: String,
    },
    ConflictingSubagentOutcome {
        errored: bool,
        outcome: crate::agents::SubagentOutcome,
    },
}

impl std::fmt::Display for EnvelopeParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson(error) => write!(formatter, "invalid canonical envelope: {error}"),
            Self::UnsupportedProtocol { found } => write!(
                formatter,
                "unsupported protocol {found}; expected {PROTOCOL_VERSION}"
            ),
            Self::EventNameMismatch { expected, found } => write!(
                formatter,
                "hook_event_name `{found}` does not match replay event `{expected}`"
            ),
            Self::ConflictingSubagentOutcome { errored, outcome } => {
                let outcome = match outcome {
                    crate::agents::SubagentOutcome::Succeeded => "succeeded",
                    crate::agents::SubagentOutcome::Failed => "failed",
                    crate::agents::SubagentOutcome::Cancelled => "cancelled",
                };
                write!(
                    formatter,
                    "subagent_end errored `{errored}` disagrees with outcome `{outcome}`"
                )
            }
        }
    }
}

pub(super) const CANONICAL_EVENTS: &[&str] = &[
    "session_start",
    "turn_start",
    "turn_end",
    "tool_use",
    "awaiting_input",
    "compaction_start",
    "compaction_end",
    "subagent_start",
    "subagent_end",
    "session_end",
    "context",
];

#[derive(Debug, Deserialize)]
pub(super) struct Envelope {
    pub protocol: u32,
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context_pct: Option<u64>,
    pub context_window: Option<u64>,
    pub total_tokens: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub total_cost_usd: Option<f64>,
    pub rate_limits: Option<AgentRateLimits>,
    pub transcript_path: Option<String>,
    #[serde(flatten)]
    pub event: CanonicalEvent,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "hook_event_name", rename_all = "snake_case")]
pub(super) enum CanonicalEvent {
    SessionStart,
    TurnStart {
        prompt: Option<String>,
    },
    TurnEnd {
        #[serde(default)]
        errored: bool,
        error_message: Option<String>,
        last_assistant_message: Option<String>,
    },
    ToolUse {
        tool_name: Option<String>,
        #[serde(default)]
        is_error: bool,
    },
    AwaitingInput {
        ask: AskKind,
        question: Option<String>,
    },
    CompactionStart,
    CompactionEnd {
        trigger: Option<CompactionTrigger>,
    },
    SubagentStart,
    SubagentEnd {
        #[serde(default)]
        errored: Option<bool>,
        #[serde(default)]
        outcome: Option<crate::agents::SubagentOutcome>,
    },
    SessionEnd,
    Context,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CompactionTrigger {
    Auto,
    Manual,
}

impl Envelope {
    pub(super) fn parse(event_name: &str, payload: &serde_json::Value) -> Option<Self> {
        Self::parse_diagnostic(event_name, payload).ok()
    }

    pub(super) fn parse_diagnostic(
        event_name: &str,
        payload: &serde_json::Value,
    ) -> Result<Self, EnvelopeParseError> {
        let payload_event = match payload.get("hook_event_name") {
            Some(serde_json::Value::String(name)) => Some(name.as_str()),
            Some(_) => {
                return Err(EnvelopeParseError::InvalidJson(
                    "invalid type: expected a string for `hook_event_name`".into(),
                ));
            }
            None => None,
        };
        let envelope: Self = Self::deserialize(payload)
            .map_err(|error| EnvelopeParseError::InvalidJson(error.to_string()))?;
        if envelope.protocol != PROTOCOL_VERSION {
            return Err(EnvelopeParseError::UnsupportedProtocol {
                found: envelope.protocol,
            });
        }
        let Some(payload_event) = payload_event else {
            return Err(EnvelopeParseError::InvalidJson(
                "missing field `hook_event_name`".into(),
            ));
        };
        if payload_event != event_name {
            return Err(EnvelopeParseError::EventNameMismatch {
                expected: event_name.to_owned(),
                found: payload_event.to_owned(),
            });
        }
        if let CanonicalEvent::SubagentEnd {
            errored: Some(errored),
            outcome: Some(outcome),
        } = envelope.event
            && errored != matches!(outcome, crate::agents::SubagentOutcome::Failed)
        {
            return Err(EnvelopeParseError::ConflictingSubagentOutcome { errored, outcome });
        }
        Ok(envelope)
    }
}

impl CanonicalEvent {
    pub(super) fn normalize(&self, tools: &ToolClassification) -> NormalizedCanonicalEvent {
        match self {
            Self::SessionStart => NormalizedCanonicalEvent::lifecycle(LifecycleSignal::Registered),
            Self::TurnStart { prompt } => NormalizedCanonicalEvent {
                signal: Some(LifecycleSignal::TurnStarted { turn_id: None }),
                prompt: prompt.clone(),
                progress: true,
                ..NormalizedCanonicalEvent::default()
            },
            Self::TurnEnd {
                errored,
                error_message,
                last_assistant_message,
            } => NormalizedCanonicalEvent {
                signal: Some(LifecycleSignal::TurnEnded {
                    errored: *errored,
                    parked_on_background: false,
                    turn_id: None,
                }),
                turn_error: errored.then(|| error_message.clone()).flatten(),
                final_message: last_assistant_message.clone(),
                progress: true,
                ..NormalizedCanonicalEvent::default()
            },
            Self::ToolUse {
                tool_name,
                is_error,
            } => {
                let effect = match (tool_name.as_deref(), *is_error) {
                    (Some(name), false) => tools.effect(name),
                    _ => ToolEffect::Observed,
                };
                NormalizedCanonicalEvent::lifecycle(LifecycleSignal::ToolUsed {
                    effect,
                    name: None,
                    native_key: None,
                    turn_id: None,
                })
            }
            Self::AwaitingInput { ask, question } => {
                let questions = question
                    .as_deref()
                    .map(str::trim)
                    .filter(|question| !question.is_empty())
                    .map(|question| {
                        vec![AskQuestion {
                            question: question.to_owned(),
                            options: Vec::new(),
                            multi_select: false,
                            has_option_previews: false,
                        }]
                    })
                    .unwrap_or_default();
                let detail = questions.first().map(|question| question.question.clone());
                NormalizedCanonicalEvent {
                    class: AgentHookClass::AwaitingUser,
                    ask_kind: Some(*ask),
                    signal: Some(LifecycleSignal::AwaitingInput {
                        extra_questions: 0,
                        kind: *ask,
                        ask_id: None,
                        detail,
                        native_key: None,
                        granted_mode: None,
                        permission_tool: None,
                        plan_excerpt: None,
                    }),
                    questions,
                    ..NormalizedCanonicalEvent::default()
                }
            }
            Self::CompactionStart => {
                NormalizedCanonicalEvent::lifecycle(LifecycleSignal::Compacting)
            }
            Self::CompactionEnd { trigger } => {
                NormalizedCanonicalEvent::lifecycle(LifecycleSignal::CompactionEnded {
                    auto: trigger.map(|trigger| matches!(trigger, CompactionTrigger::Auto)),
                    failed: false,
                    echo: false,
                })
            }
            Self::SubagentStart => NormalizedCanonicalEvent {
                signal: Some(LifecycleSignal::SubagentStarted),
                is_subagent: true,
                progress: true,
                ..NormalizedCanonicalEvent::default()
            },
            Self::SubagentEnd { errored, outcome } => {
                let errored = errored.unwrap_or_else(|| {
                    matches!(outcome, Some(crate::agents::SubagentOutcome::Failed))
                });
                NormalizedCanonicalEvent {
                    signal: Some(LifecycleSignal::SubagentStopped { errored }),
                    subagent_outcome: *outcome,
                    is_subagent: true,
                    progress: true,
                    ..NormalizedCanonicalEvent::default()
                }
            }
            Self::SessionEnd => NormalizedCanonicalEvent {
                signal: Some(LifecycleSignal::Ended),
                session_ended: true,
                ..NormalizedCanonicalEvent::default()
            },
            Self::Context => NormalizedCanonicalEvent {
                context: true,
                ..NormalizedCanonicalEvent::default()
            },
            Self::Unknown => NormalizedCanonicalEvent {
                class: AgentHookClass::Unknown,
                ..NormalizedCanonicalEvent::default()
            },
        }
    }
}

pub(super) struct NormalizedCanonicalEvent {
    pub class: AgentHookClass,
    pub ask_kind: Option<AskKind>,
    pub signal: Option<LifecycleSignal>,
    pub subagent_outcome: Option<crate::agents::SubagentOutcome>,
    pub questions: Vec<AskQuestion>,
    pub turn_error: Option<String>,
    pub final_message: Option<String>,
    pub prompt: Option<String>,
    pub progress: bool,
    pub session_ended: bool,
    pub is_subagent: bool,
    pub context: bool,
}

impl Default for NormalizedCanonicalEvent {
    fn default() -> Self {
        Self {
            class: AgentHookClass::Lifecycle,
            ask_kind: None,
            signal: None,
            subagent_outcome: None,
            questions: Vec::new(),
            turn_error: None,
            final_message: None,
            prompt: None,
            progress: false,
            session_ended: false,
            is_subagent: false,
            context: false,
        }
    }
}

impl NormalizedCanonicalEvent {
    fn lifecycle(signal: LifecycleSignal) -> Self {
        Self {
            signal: Some(signal),
            progress: true,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn diagnostic_parse_reports_serde_version_and_event_name_failures() {
        let malformed = Envelope::parse_diagnostic(
            "awaiting_input",
            &json!({
                "protocol": 1,
                "hook_event_name": "awaiting_input",
                "ask": "not-an-ask-kind"
            }),
        )
        .unwrap_err();
        assert!(matches!(malformed, EnvelopeParseError::InvalidJson(_)));
        assert!(malformed.to_string().contains("unknown variant"));

        assert_eq!(
            Envelope::parse_diagnostic(
                "session_start",
                &json!({ "protocol": 2, "hook_event_name": "session_start" })
            )
            .unwrap_err(),
            EnvelopeParseError::UnsupportedProtocol { found: 2 }
        );
        assert_eq!(
            Envelope::parse_diagnostic(
                "turn_start",
                &json!({ "protocol": 1, "hook_event_name": "turn_end" })
            )
            .unwrap_err(),
            EnvelopeParseError::EventNameMismatch {
                expected: "turn_start".into(),
                found: "turn_end".into(),
            }
        );
        for (event_name, index) in [("session_start", 0), ("session_end", 9)] {
            let err = Envelope::parse_diagnostic(
                event_name,
                &json!({ "protocol": 1, "hook_event_name": index }),
            )
            .unwrap_err();
            assert!(
                matches!(err, EnvelopeParseError::InvalidJson(_)),
                "numeric hook_event_name {index} for {event_name} must fail: {err:?}"
            );
        }
    }

    #[test]
    fn diagnostic_parse_accepts_unknown_events_for_forward_compatibility() {
        let envelope = Envelope::parse_diagnostic(
            "future_event",
            &json!({ "protocol": 1, "hook_event_name": "future_event" }),
        )
        .unwrap();
        assert!(matches!(envelope.event, CanonicalEvent::Unknown));
    }
}
