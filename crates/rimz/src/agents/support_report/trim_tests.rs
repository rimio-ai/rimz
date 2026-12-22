use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::collector::{ReplayTrace, trace_sample};
use crate::agents::samples::{TRIM_STAMP_LEN, corpus, corpus_dir, parse_sample};

const SAMPLE_TRIM_ENV: &str = "RIMZ_SAMPLE_TRIM";
const TRIM_STAMP_KEY: &str = "trim_stamp";
const MAX_EMBEDDED_JSON_DEPTH: usize = 8;
const MAX_CORPUS_WORKERS: usize = 12;

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<JsonVal>),
    Object(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    fn as_array_mut(&mut self) -> Option<&mut Vec<JsonVal>> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&[(String, JsonVal)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    fn as_object_mut(&mut self) -> Option<&mut Vec<(String, JsonVal)>> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    fn field(&self, key: &str) -> Option<&JsonVal> {
        self.as_object()?
            .iter()
            .find_map(|(k, v)| (k == key).then_some(v))
    }

    fn field_index(&self, key: &str) -> Option<usize> {
        self.as_object()?.iter().position(|(k, _)| k == key)
    }

    fn at(&self, path: &[PathSeg]) -> Option<&JsonVal> {
        let mut cur = self;
        for seg in path {
            cur = match (cur, *seg) {
                (Self::Array(items), PathSeg::Index(idx)) => items.get(idx)?,
                (Self::Object(entries), PathSeg::Entry(idx)) => &entries.get(idx)?.1,
                _ => return None,
            };
        }
        Some(cur)
    }

    fn at_mut(&mut self, path: &[PathSeg]) -> Option<&mut JsonVal> {
        let mut cur = self;
        for seg in path {
            cur = match (cur, *seg) {
                (Self::Array(items), PathSeg::Index(idx)) => items.get_mut(idx)?,
                (Self::Object(entries), PathSeg::Entry(idx)) => &mut entries.get_mut(idx)?.1,
                _ => return None,
            };
        }
        Some(cur)
    }
}

impl Serialize for JsonVal {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Number(n) => n.serialize(serializer),
            Self::String(s) => serializer.serialize_str(s),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for JsonVal {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct JsonValVisitor;

        impl<'de> Visitor<'de> for JsonValVisitor {
            type Value = JsonVal;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(JsonVal::Bool(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(JsonVal::Number(serde_json::Number::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(JsonVal::Number(serde_json::Number::from(v)))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(JsonVal::Number)
                    .ok_or_else(|| E::custom("non-finite JSON number"))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(JsonVal::String(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(JsonVal::String(v))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(JsonVal::Null)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(JsonVal::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<JsonVal>()? {
                    items.push(item);
                }
                Ok(JsonVal::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries: Vec<(String, JsonVal)> =
                    Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, value)) = map.next_entry::<String, JsonVal>()? {
                    if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k == &key) {
                        *existing = value;
                    } else {
                        entries.push((key, value));
                    }
                }
                Ok(JsonVal::Object(entries))
            }
        }

        deserializer.deserialize_any(JsonValVisitor)
    }
}

#[derive(Clone, Copy, Debug)]
enum PathSeg {
    Index(usize),
    Entry(usize),
}

#[derive(Clone, Copy)]
enum ContainerKind {
    Array,
    Object,
}

enum RemovedRange {
    Array(Vec<JsonVal>),
    Object(Vec<(String, JsonVal)>),
}

#[derive(Clone, Copy, Debug)]
enum EmbeddedStyle {
    Compact,
    Pretty { trailing_newline: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepChannel {
    Hook,
    Statusline,
    Mod,
    Transcript,
    SessionFile,
    SqliteTable(&'static str),
    FileSuffix(&'static str),
    ProbeField(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActiveChannel {
    Hook,
    Statusline,
    Mod,
    Transcript,
    SessionFile,
    SqliteTable(String),
    File(String),
    ProbeField(String),
}

impl ActiveChannel {
    fn matches(&self, rule: KeepChannel) -> bool {
        match (self, rule) {
            (Self::Hook, KeepChannel::Hook)
            | (Self::Statusline, KeepChannel::Statusline)
            | (Self::Mod, KeepChannel::Mod)
            | (Self::Transcript, KeepChannel::Transcript)
            | (Self::SessionFile, KeepChannel::SessionFile) => true,
            (Self::SqliteTable(name), KeepChannel::SqliteTable(target)) => name == target,
            (Self::File(path), KeepChannel::FileSuffix(suffix)) => {
                path == suffix || path.ends_with(&format!("/{suffix}"))
            }
            (Self::ProbeField(field), KeepChannel::ProbeField(target)) => field == target,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepPolicy {
    Exact,
    KeepKey(&'static str),
    KeepKeyNonEmpty(&'static str),
    KeepDelimitedPrefix {
        open: &'static str,
        close: &'static str,
        reader: &'static str,
    },
}

#[derive(Clone, Copy, Debug)]
struct KeepRule {
    adapter: &'static str,
    channel: KeepChannel,
    path: &'static [&'static str],
    policy: KeepPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KeySeg {
    Key(String),
    ArrayElem,
}

const fn keep_exact(
    adapter: &'static str,
    channel: KeepChannel,
    path: &'static [&'static str],
) -> KeepRule {
    KeepRule {
        adapter,
        channel,
        path,
        policy: KeepPolicy::Exact,
    }
}

const fn keep_key(
    adapter: &'static str,
    channel: KeepChannel,
    path: &'static [&'static str],
    reader: &'static str,
) -> KeepRule {
    KeepRule {
        adapter,
        channel,
        path,
        policy: KeepPolicy::KeepKey(reader),
    }
}

const fn keep_non_empty(
    adapter: &'static str,
    channel: KeepChannel,
    path: &'static [&'static str],
    reader: &'static str,
) -> KeepRule {
    KeepRule {
        adapter,
        channel,
        path,
        policy: KeepPolicy::KeepKeyNonEmpty(reader),
    }
}

const fn keep_delimited_prefix(
    adapter: &'static str,
    channel: KeepChannel,
    path: &'static [&'static str],
    open: &'static str,
    close: &'static str,
    reader: &'static str,
) -> KeepRule {
    KeepRule {
        adapter,
        channel,
        path,
        policy: KeepPolicy::KeepDelimitedPrefix {
            open,
            close,
            reader,
        },
    }
}

const KEEP_RULES: &[KeepRule] = &[
    keep_exact("antigravity", KeepChannel::Transcript, &["step_index"]),
    keep_exact("antigravity", KeepChannel::Transcript, &["source"]),
    keep_exact("antigravity", KeepChannel::Transcript, &["type"]),
    keep_exact("antigravity", KeepChannel::Transcript, &["status"]),
    keep_exact("antigravity", KeepChannel::Transcript, &["created_at"]),
    keep_non_empty(
        "antigravity",
        KeepChannel::Transcript,
        &["content"],
        "crates/rimz/src/agents/adapters/antigravity/session.rs::user_row_prompt",
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Transcript,
        &["content", "conversationId"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Transcript,
        &["content", "logAbsoluteUri"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Transcript,
        &["content", "workspaceUris"],
    ),
    keep_non_empty(
        "antigravity",
        KeepChannel::Transcript,
        &["error"],
        "crates/rimz/src/agents/adapters/antigravity/session.rs::is_generic_step_error",
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Transcript,
        &["tool_calls", "[]", "name"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Transcript,
        &["tool_calls", "[]", "args", "questions"],
    ),
    keep_exact("antigravity", KeepChannel::Transcript, &["model"]),
    keep_exact("antigravity", KeepChannel::Transcript, &["input_tokens"]),
    keep_exact("antigravity", KeepChannel::Transcript, &["output_tokens"]),
    keep_exact("antigravity", KeepChannel::Hook, &["conversationId"]),
    keep_exact("antigravity", KeepChannel::Hook, &["transcriptPath"]),
    keep_exact("antigravity", KeepChannel::Hook, &["workspacePaths"]),
    keep_exact("antigravity", KeepChannel::Hook, &["invocationNum"]),
    keep_exact("antigravity", KeepChannel::Hook, &["initialNumSteps"]),
    keep_non_empty(
        "antigravity",
        KeepChannel::Hook,
        &["lastUserInput"],
        "crates/rimz/src/agents/adapters/antigravity/payloads.rs::InvocationPayload::opens_native_subagent",
    ),
    keep_exact("antigravity", KeepChannel::Hook, &["stepIdx"]),
    keep_exact("antigravity", KeepChannel::Hook, &["toolCall", "name"]),
    keep_exact("antigravity", KeepChannel::Hook, &["terminationReason"]),
    keep_exact("antigravity", KeepChannel::Hook, &["fullyIdle"]),
    keep_exact("antigravity", KeepChannel::Hook, &["error"]),
    keep_exact("antigravity", KeepChannel::Statusline, &["conversation_id"]),
    keep_exact("antigravity", KeepChannel::Statusline, &["agent_state"]),
    keep_exact("antigravity", KeepChannel::Statusline, &["task_count"]),
    keep_exact(
        "antigravity",
        KeepChannel::Statusline,
        &["tool_confirmation_pending"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Statusline,
        &["subagents", "[]", "status"],
    ),
    keep_exact("antigravity", KeepChannel::Statusline, &["cycle_mode"]),
    keep_exact(
        "antigravity",
        KeepChannel::Statusline,
        &["context_window", "current_usage"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Statusline,
        &["quota", "*", "remaining_fraction"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::Statusline,
        &["quota", "*", "reset_time"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::FileSuffix("cache/last_conversations.json"),
        &["*"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::FileSuffix("settings.json"),
        &["trustedWorkspaces"],
    ),
    keep_exact(
        "antigravity",
        KeepChannel::ProbeField("stdout"),
        &["status"],
    ),
    keep_non_empty(
        "antigravity",
        KeepChannel::ProbeField("stdout"),
        &["error"],
        "crates/rimz/src/agents/adapters/antigravity/usage.rs::classify",
    ),
    keep_exact("claude", KeepChannel::Transcript, &["message", "id"]),
    keep_exact("claude", KeepChannel::Transcript, &["requestId"]),
    keep_exact("claude", KeepChannel::Transcript, &["timestamp"]),
    keep_exact("claude", KeepChannel::Transcript, &["type"]),
    keep_exact("claude", KeepChannel::Transcript, &["subtype"]),
    keep_exact("claude", KeepChannel::Transcript, &["querySource"]),
    keep_exact("claude", KeepChannel::Transcript, &["isSidechain"]),
    keep_exact("claude", KeepChannel::Transcript, &["agentId"]),
    keep_exact("claude", KeepChannel::Transcript, &["isMeta"]),
    keep_exact("claude", KeepChannel::Transcript, &["isApiErrorMessage"]),
    keep_exact("claude", KeepChannel::Transcript, &["error"]),
    keep_exact("claude", KeepChannel::Transcript, &["apiErrorStatus"]),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["permissionDecision", "reasonCode"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["permissionDecision", "decision"],
    ),
    keep_non_empty(
        "claude",
        KeepChannel::Transcript,
        &["message", "content"],
        "crates/rimz/src/agents/adapters/claude/statusline.rs::is_interruption_row",
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "content", "[]", "type"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "content", "[]", "tool_use_id"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "content", "[]", "name"],
    ),
    keep_non_empty(
        "claude",
        KeepChannel::Transcript,
        &["message", "content", "[]", "text"],
        "crates/rimz/src/agents/adapters/claude/statusline.rs::text_from_content",
    ),
    keep_key(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage"],
        "crates/rimz/src/agents/adapters/claude/spend.rs::parse_claude_spend_with_retention",
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage", "input_tokens"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage", "output_tokens"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage", "cache_read_input_tokens"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage", "cache_creation_input_tokens"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &[
            "message",
            "usage",
            "cache_creation",
            "ephemeral_5m_input_tokens",
        ],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &[
            "message",
            "usage",
            "cache_creation",
            "ephemeral_1h_input_tokens",
        ],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage", "speed"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Transcript,
        &["message", "usage", "iterations", "[]", "type"],
    ),
    keep_exact("claude", KeepChannel::Transcript, &["message", "model"]),
    keep_exact("claude", KeepChannel::Transcript, &["cwd"]),
    keep_exact("claude", KeepChannel::Transcript, &["sessionId"]),
    keep_exact("claude", KeepChannel::Transcript, &["version"]),
    keep_exact("claude", KeepChannel::Hook, &["hook_event_name"]),
    keep_exact("claude", KeepChannel::Hook, &["session_id"]),
    keep_exact("claude", KeepChannel::Hook, &["agent_id"]),
    keep_exact("claude", KeepChannel::Hook, &["transcript_path"]),
    keep_exact("claude", KeepChannel::Hook, &["agent_transcript_path"]),
    keep_exact("claude", KeepChannel::Hook, &["tool_use_id"]),
    keep_exact("claude", KeepChannel::Hook, &["tool_name"]),
    keep_key(
        "claude",
        KeepChannel::Hook,
        &["tool_input"],
        "crates/rimz/src/agents/definition.rs::AgentDefinition::tool_call_signature",
    ),
    keep_exact(
        "claude",
        KeepChannel::Hook,
        &["tool_response", "questions", "[]", "question"],
    ),
    keep_key(
        "claude",
        KeepChannel::Hook,
        &["tool_response", "answers", "*"],
        "crates/rimz/src/agents/adapters/claude/ask.rs::answers_map_detail",
    ),
    keep_exact(
        "claude",
        KeepChannel::Hook,
        &["tool_response", "backgroundTaskId"],
    ),
    keep_key(
        "claude",
        KeepChannel::Hook,
        &["background_tasks"],
        "crates/rimz/src/agents/adapters/claude/payloads.rs::ClaudeStop::decode",
    ),
    keep_exact(
        "claude",
        KeepChannel::Hook,
        &["background_tasks", "[]", "id"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Hook,
        &["background_tasks", "[]", "type"],
    ),
    keep_non_empty(
        "claude",
        KeepChannel::Hook,
        &["background_tasks", "[]", "command"],
        "crates/rimz/src/agents/hook_types.rs::BackgroundTask::as_shell_or_script",
    ),
    keep_exact(
        "claude",
        KeepChannel::Hook,
        &["background_tasks", "[]", "status"],
    ),
    keep_non_empty(
        "claude",
        KeepChannel::Hook,
        &["session_crons"],
        "crates/rimz/src/agents/adapters/claude/payloads.rs::ClaudeStop::decode",
    ),
    keep_delimited_prefix(
        "claude",
        KeepChannel::Hook,
        &["prompt"],
        "<task-notification>",
        "</task-notification>",
        "crates/rimz/src/agents/payload.rs::finished_task_notification_ids",
    ),
    keep_exact("claude", KeepChannel::Hook, &["source"]),
    keep_exact("claude", KeepChannel::Hook, &["trigger"]),
    keep_exact("claude", KeepChannel::Hook, &["permission_mode"]),
    keep_exact("claude", KeepChannel::Hook, &["error"]),
    keep_non_empty(
        "claude",
        KeepChannel::Hook,
        &["last_assistant_message"],
        "crates/rimz/src/agents/adapters/claude/payloads.rs::ClaudeStop::decode",
    ),
    keep_exact("claude", KeepChannel::Hook, &["cwd"]),
    keep_exact("claude", KeepChannel::Statusline, &["session_id"]),
    keep_exact("claude", KeepChannel::Statusline, &["transcript_path"]),
    keep_exact("claude", KeepChannel::Statusline, &["version"]),
    keep_exact("claude", KeepChannel::Statusline, &["model", "id"]),
    keep_exact(
        "claude",
        KeepChannel::Statusline,
        &["cost", "total_duration_ms"],
    ),
    keep_exact(
        "claude",
        KeepChannel::Statusline,
        &["cost", "total_api_duration_ms"],
    ),
    keep_exact("claude", KeepChannel::Mod, &["event"]),
    keep_exact("claude", KeepChannel::Mod, &["session_id"]),
    keep_exact("claude", KeepChannel::Mod, &["agent_id"]),
    keep_exact("claude", KeepChannel::Mod, &["transcript_path"]),
    keep_exact("claude", KeepChannel::Mod, &["reason"]),
    keep_exact("claude", KeepChannel::Mod, &["agents", "[]", "id"]),
    keep_exact("claude", KeepChannel::Mod, &["agents", "[]", "startTime"]),
    keep_key(
        "claude",
        KeepChannel::Mod,
        &["step"],
        "crates/rimz/src/agents/adapters/claude/rimz_mod.rs::observe",
    ),
    keep_exact("claude", KeepChannel::Mod, &["step", "model"]),
    keep_exact("claude", KeepChannel::Mod, &["usage", "context", "tokens"]),
    keep_exact("claude", KeepChannel::Mod, &["v"]),
    keep_exact("claude", KeepChannel::ProbeField("stdout"), &["loggedIn"]),
    keep_exact("claude", KeepChannel::ProbeField("stdout"), &["authMethod"]),
    keep_exact("codex", KeepChannel::SessionFile, &["type"]),
    keep_exact("codex", KeepChannel::SessionFile, &["payload", "type"]),
    keep_exact("codex", KeepChannel::SessionFile, &["timestamp"]),
    keep_exact("codex", KeepChannel::SessionFile, &["payload", "id"]),
    keep_exact("codex", KeepChannel::SessionFile, &["payload", "cwd"]),
    keep_exact("codex", KeepChannel::SessionFile, &["payload", "source"]),
    keep_key(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "last_token_usage"],
        "crates/rimz/src/agents/adapters/codex/spend/parse.rs::codex_line_kind",
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "last_token_usage", "input_tokens"],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "last_token_usage", "cached_input_tokens"],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "last_token_usage", "output_tokens"],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &[
            "payload",
            "info",
            "last_token_usage",
            "reasoning_output_tokens",
        ],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "last_token_usage", "total_tokens"],
    ),
    keep_key(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "total_token_usage"],
        "crates/rimz/src/agents/adapters/codex/spend/parse.rs::codex_line_kind",
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "total_token_usage", "input_tokens"],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &[
            "payload",
            "info",
            "total_token_usage",
            "cached_input_tokens",
        ],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "total_token_usage", "output_tokens"],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &[
            "payload",
            "info",
            "total_token_usage",
            "reasoning_output_tokens",
        ],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "total_token_usage", "total_tokens"],
    ),
    keep_exact(
        "codex",
        KeepChannel::SessionFile,
        &["payload", "info", "model_context_window"],
    ),
    keep_exact("codex", KeepChannel::Hook, &["hook_event_name"]),
    keep_exact("codex", KeepChannel::Hook, &["session_id"]),
    keep_exact("codex", KeepChannel::Hook, &["turn_id"]),
    keep_exact("codex", KeepChannel::Hook, &["transcript_path"]),
    keep_exact("codex", KeepChannel::Hook, &["cwd"]),
    keep_exact("codex", KeepChannel::Hook, &["model"]),
    keep_exact("codex", KeepChannel::Hook, &["tool_name"]),
    keep_key(
        "codex",
        KeepChannel::Hook,
        &["tool_input"],
        "crates/rimz/src/agents/definition.rs::AgentDefinition::tool_call_signature",
    ),
    keep_exact("codex", KeepChannel::Hook, &["tool_use_id"]),
    keep_exact(
        "codex",
        KeepChannel::Hook,
        &["tool_input", "questions", "[]", "id"],
    ),
    keep_exact(
        "codex",
        KeepChannel::Hook,
        &["tool_input", "questions", "[]", "options", "[]", "label"],
    ),
    keep_non_empty(
        "codex",
        KeepChannel::Hook,
        &["prompt"],
        "crates/rimz/src/agents/adapters/codex/mod.rs::CodexAdapter::decode_hook",
    ),
    keep_exact("deepseek", KeepChannel::SessionFile, &["type"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["version"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["id"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["createdAt"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["cwd"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["origin"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["parentSession"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["isSeeded"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["seq"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["time"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["surfaceOp"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "inherited"]),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "source", "kind"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "content", "[]", "type"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "message", "content", "[]", "type"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "reason", "kind"],
    ),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "name"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "callId"]),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "message", "toolCallId"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "message", "id"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "compactionId"],
    ),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "mode"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "childId"]),
    keep_non_empty(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "stream"],
        "crates/rimz/src/agents/adapters/deepseek/log.rs::parse_record_kind",
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "stream", "[]", "type"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "header", "config", "provider"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "header", "config", "model"],
    ),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "provider"]),
    keep_exact("deepseek", KeepChannel::SessionFile, &["data", "model"]),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "agentProvider"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "agentModel"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "message", "source", "provider"],
    ),
    keep_exact(
        "deepseek",
        KeepChannel::SessionFile,
        &["data", "message", "source", "model"],
    ),
    keep_exact("deepseek", KeepChannel::Hook, &["hook_event_name"]),
    keep_exact("deepseek", KeepChannel::Hook, &["session_id"]),
    keep_exact("deepseek", KeepChannel::Hook, &["parent_session_id"]),
    keep_exact("deepseek", KeepChannel::Hook, &["child_id"]),
    keep_exact("deepseek", KeepChannel::Hook, &["cwd"]),
    keep_exact("deepseek", KeepChannel::Hook, &["turn"]),
    keep_exact("deepseek", KeepChannel::Hook, &["state_snapshot"]),
    keep_exact("deepseek", KeepChannel::Hook, &["call_id"]),
    keep_exact("deepseek", KeepChannel::Hook, &["request_id"]),
    keep_exact("deepseek", KeepChannel::Hook, &["ask_kind"]),
    keep_non_empty(
        "deepseek",
        KeepChannel::Hook,
        &["questions"],
        "crates/rimz/src/agents/adapters/deepseek/mod.rs::DeepSeekAdapter::decode_hook",
    ),
    keep_exact("deepseek", KeepChannel::Hook, &["tool_name"]),
    keep_exact("deepseek", KeepChannel::Hook, &["is_error"]),
    keep_exact("deepseek", KeepChannel::Hook, &["reason", "kind"]),
    keep_exact("deepseek", KeepChannel::Hook, &["stop_reason"]),
    keep_exact("deepseek", KeepChannel::Hook, &["source"]),
    keep_exact("deepseek", KeepChannel::Hook, &["forked"]),
    keep_exact("deepseek", KeepChannel::Hook, &["auto"]),
    keep_exact("deepseek", KeepChannel::Hook, &["failed"]),
    keep_exact("grok", KeepChannel::Transcript, &["role"]),
    keep_exact(
        "grok",
        KeepChannel::Transcript,
        &["message", "content", "[]", "type"],
    ),
    keep_delimited_prefix(
        "grok",
        KeepChannel::Transcript,
        &["message", "content"],
        "<timestamp>",
        "</timestamp>",
        "crates/rimz/src/agents/adapters/grok/transcript.rs::strip_leading_timestamp",
    ),
    keep_delimited_prefix(
        "grok",
        KeepChannel::Transcript,
        &["message", "content", "[]", "text"],
        "<timestamp>",
        "</timestamp>",
        "crates/rimz/src/agents/adapters/grok/transcript.rs::strip_leading_timestamp",
    ),
    keep_exact("grok", KeepChannel::FileSuffix("meta.json"), &["sessionId"]),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("meta.json"),
        &["workspacePaths"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("meta.json"),
        &["createdAtMs"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("meta.json"),
        &["updatedAtMs"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("meta.json"),
        &["isArchived"],
    ),
    keep_exact("grok", KeepChannel::FileSuffix("grok-fork"), &[]),
    keep_exact("grok", KeepChannel::FileSuffix("grok-session-effort"), &[]),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["sessionId"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["updatedAt"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["turns", "[]", "turnId"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["turns", "[]", "turnNumber"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["turns", "[]", "endedAt"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["turns", "[]", "primaryModelId"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["session", "primaryModelId"],
    ),
    keep_key(
        "grok",
        KeepChannel::FileSuffix("usage.json"),
        &["turns", "[]", "modelUsage", "*"],
        "crates/rimz/src/agents/adapters/grok/spend.rs::exact_entries",
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "auth_mode"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "create_time"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "expires_at"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "user_id"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "principal_id"],
    ),
    keep_exact(
        "grok",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "team_id"],
    ),
    keep_exact("grok", KeepChannel::FileSuffix("trusted_folders.toml"), &[]),
    keep_exact("grok", KeepChannel::SqliteTable("ItemTable"), &["key"]),
    keep_exact(
        "grok",
        KeepChannel::SqliteTable("ItemTable"),
        &["value", "parameters", "[]", "id"],
    ),
    keep_exact("grok", KeepChannel::Hook, &["hookEventName"]),
    keep_exact("grok", KeepChannel::Hook, &["workspaceRoot"]),
    keep_exact("grok", KeepChannel::Hook, &["cwd"]),
    keep_exact("grok", KeepChannel::Hook, &["sessionId"]),
    keep_exact("grok", KeepChannel::Hook, &["transcriptPath"]),
    keep_exact("grok", KeepChannel::Hook, &["subagentId"]),
    keep_exact("grok", KeepChannel::Hook, &["subagentType"]),
    keep_exact("grok", KeepChannel::Hook, &["promptId"]),
    keep_exact("grok", KeepChannel::Hook, &["toolUseId"]),
    keep_exact("grok", KeepChannel::Hook, &["toolName"]),
    keep_exact("grok", KeepChannel::Hook, &["notificationType"]),
    keep_non_empty(
        "grok",
        KeepChannel::Hook,
        &["message"],
        "crates/rimz/src/agents/adapters/grok/mod.rs::GrokAdapter::decode_hook",
    ),
    keep_exact("grok", KeepChannel::Hook, &["timestamp"]),
    keep_exact("grok", KeepChannel::Hook, &["source"]),
    keep_exact("grok", KeepChannel::Hook, &["reason"]),
    keep_exact("grok", KeepChannel::Hook, &["cancelledBy"]),
    keep_exact("grok", KeepChannel::Hook, &["error"]),
    keep_exact("grok", KeepChannel::Hook, &["permissionMode"]),
    keep_key(
        "grok",
        KeepChannel::Hook,
        &["backgroundTasks"],
        "crates/rimz/src/agents/adapters/grok/mod.rs::grok_background_shells",
    ),
    keep_exact(
        "grok",
        KeepChannel::Hook,
        &["backgroundTasks", "[]", "status"],
    ),
    keep_exact(
        "grok",
        KeepChannel::Hook,
        &["backgroundTasks", "[]", "type"],
    ),
    keep_exact("grok", KeepChannel::Hook, &["backgroundTasks", "[]", "id"]),
    keep_non_empty(
        "grok",
        KeepChannel::Hook,
        &["sessionCrons"],
        "crates/rimz/src/agents/adapters/grok/payloads.rs::HookPayload::has_pending_background_work",
    ),
    keep_exact("grok", KeepChannel::Statusline, &["session_id"]),
    keep_exact("grok", KeepChannel::Statusline, &["trigger"]),
    keep_exact("grok", KeepChannel::ProbeField("stdout"), &["status"]),
    keep_exact("grok", KeepChannel::ProbeField("stdout"), &["resetsAt"]),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["time_created"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["rowid"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["id"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["session_id"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["type"],
    ),
    keep_key(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data"],
        "crates/rimz/src/agents/adapters/opencode/transcript.rs::parse_message",
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "time", "created"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "time", "completed"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "finish"],
    ),
    keep_key(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "error"],
        "crates/rimz/src/agents/adapters/opencode/transcript.rs::COMPLETE_ASSISTANT",
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "error", "type"],
    ),
    keep_non_empty(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "error", "message"],
        "crates/rimz/src/agents/adapters/opencode/transcript.rs::COMPLETE_ASSISTANT",
    ),
    keep_key(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "model"],
        "crates/rimz/src/agents/adapters/opencode/database.rs::latest_provider_in_file",
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "model", "providerID"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "model", "id"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_message"),
        &["data", "content", "[]", "type"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_part"),
        &["message_id"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_part"),
        &["session_id"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_part"),
        &["ordinal"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_part"),
        &["type"],
    ),
    keep_key(
        "opencode",
        KeepChannel::SqliteTable("session_part"),
        &["data"],
        "crates/rimz/src/agents/adapters/opencode/transcript.rs::load_session_text_parts",
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_part"),
        &["data", "name"],
    ),
    keep_exact("opencode", KeepChannel::SqliteTable("session_v2"), &["id"]),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("session_v2"),
        &["directory"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["integration_id"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["active"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["time_created"],
    ),
    keep_exact("opencode", KeepChannel::SqliteTable("credential"), &["id"]),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["time_updated"],
    ),
    keep_key(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value"],
        "crates/rimz/src/agents/adapters/opencode/database.rs::credentials_in_file",
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value", "type"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value", "expires"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value", "metadata", "orgID"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value", "metadata", "accountID"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value", "refresh"],
    ),
    keep_exact(
        "opencode",
        KeepChannel::SqliteTable("credential"),
        &["value", "access"],
    ),
    keep_exact("opencode", KeepChannel::Hook, &["hook_event_name"]),
    keep_exact("opencode", KeepChannel::Hook, &["session_id"]),
    keep_exact("opencode", KeepChannel::Hook, &["parent_session_id"]),
    keep_exact("opencode", KeepChannel::Hook, &["request_id"]),
    keep_exact("opencode", KeepChannel::Hook, &["worktree_path"]),
    keep_exact("opencode", KeepChannel::Hook, &["cwd"]),
    keep_exact("opencode", KeepChannel::Hook, &["plan_proposed"]),
    keep_exact("opencode", KeepChannel::Hook, &["reads_reply"]),
    keep_exact("opencode", KeepChannel::Hook, &["is_error"]),
    keep_exact("opencode", KeepChannel::Hook, &["error_class"]),
    keep_non_empty(
        "opencode",
        KeepChannel::Hook,
        &["error_message"],
        "crates/rimz/src/agents/adapters/opencode/payloads.rs::errored",
    ),
    keep_exact("opencode", KeepChannel::Hook, &["tool_name"]),
    keep_non_empty(
        "opencode",
        KeepChannel::Hook,
        &["questions"],
        "crates/rimz/src/agents/adapters/opencode/payloads.rs::question_asked",
    ),
    keep_exact(
        "opencode",
        KeepChannel::Hook,
        &["questions", "[]", "multiple"],
    ),
    keep_non_empty(
        "opencode",
        KeepChannel::Hook,
        &["answers"],
        "crates/rimz/src/agents/adapters/opencode/payloads.rs::question_replied",
    ),
    keep_exact("pi", KeepChannel::SessionFile, &["type"]),
    keep_exact("pi", KeepChannel::SessionFile, &["timestamp"]),
    keep_exact("pi", KeepChannel::SessionFile, &["message", "role"]),
    keep_exact(
        "pi",
        KeepChannel::SessionFile,
        &["message", "content", "[]", "type"],
    ),
    keep_exact("pi", KeepChannel::SessionFile, &["cwd"]),
    keep_exact("pi", KeepChannel::SessionFile, &["message", "provider"]),
    keep_exact("pi", KeepChannel::SessionFile, &["provider"]),
    keep_exact("pi", KeepChannel::SessionFile, &["message", "model"]),
    keep_exact("pi", KeepChannel::Hook, &["hook_event_name"]),
    keep_exact("pi", KeepChannel::Hook, &["session_id"]),
    keep_exact("pi", KeepChannel::Hook, &["stop_reason"]),
    keep_non_empty(
        "pi",
        KeepChannel::Hook,
        &["error_message"],
        "crates/rimz/src/agents/adapters/pi/payloads.rs::agent_end_errored",
    ),
    keep_exact("pi", KeepChannel::Hook, &["provider"]),
    keep_exact("pi", KeepChannel::Hook, &["model_provider"]),
    keep_exact("pi", KeepChannel::Hook, &["model"]),
    keep_exact("pi", KeepChannel::Hook, &["cwd"]),
    keep_exact("pi", KeepChannel::Hook, &["total_tokens"]),
    keep_exact("pi", KeepChannel::FileSuffix("auth.json"), &["*", "type"]),
    keep_exact(
        "pi",
        KeepChannel::FileSuffix("auth.json"),
        &["*", "expires"],
    ),
];

fn seg_matches(pattern: &str, seg: &KeySeg) -> bool {
    match (pattern, seg) {
        ("[]", KeySeg::ArrayElem) => true,
        ("*", KeySeg::Key(_)) => true,
        (lit, KeySeg::Key(key)) => lit == key,
        _ => false,
    }
}

fn pattern_matches_exact(pattern: &[&str], key_path: &[KeySeg]) -> bool {
    pattern.len() == key_path.len()
        && pattern
            .iter()
            .zip(key_path.iter())
            .all(|(pat, seg)| seg_matches(pat, seg))
}

fn pattern_matches_prefix_of(pattern: &[&str], key_path: &[KeySeg]) -> bool {
    pattern.len() <= key_path.len()
        && pattern
            .iter()
            .zip(key_path.iter())
            .all(|(pat, seg)| seg_matches(pat, seg))
}

fn delimited_prefix_end(raw: &str, open: &str, close: &str) -> Option<usize> {
    let trimmed_offset = raw.len() - raw.trim_start().len();
    let rest = raw[trimmed_offset..].strip_prefix(open)?;
    let close_pos = rest.find(close)?;
    Some(trimmed_offset + open.len() + close_pos + close.len())
}

fn active_rules<'a>(
    adapter: &'a str,
    channel: &'a ActiveChannel,
) -> impl Iterator<Item = &'a KeepRule> {
    KEEP_RULES
        .iter()
        .filter(move |rule| rule.adapter == adapter && channel.matches(rule.channel))
}

fn rule_policy_at(
    adapter: &str,
    channel: Option<&ActiveChannel>,
    key_path: &[KeySeg],
) -> Option<KeepPolicy> {
    let channel = channel?;
    let mut best: Option<KeepPolicy> = None;
    for rule in active_rules(adapter, channel) {
        match rule.policy {
            KeepPolicy::Exact => {
                if pattern_matches_prefix_of(rule.path, key_path) {
                    return Some(KeepPolicy::Exact);
                }
            }
            KeepPolicy::KeepDelimitedPrefix { .. } => {
                if pattern_matches_exact(rule.path, key_path) {
                    best = Some(rule.policy);
                }
            }
            KeepPolicy::KeepKeyNonEmpty(_) => {
                if pattern_matches_exact(rule.path, key_path)
                    && !matches!(best, Some(KeepPolicy::KeepDelimitedPrefix { .. }))
                {
                    best = Some(rule.policy);
                }
            }
            KeepPolicy::KeepKey(_) => {
                if pattern_matches_exact(rule.path, key_path) && best.is_none() {
                    best = Some(rule.policy);
                }
            }
        }
    }
    best
}

fn value_has_protected_descendant(
    adapter: &str,
    channel: &ActiveChannel,
    key_path: &mut Vec<KeySeg>,
    value: &JsonVal,
    depth: usize,
) -> bool {
    let any_deeper = active_rules(adapter, channel).any(|rule| {
        rule.path.len() > key_path.len()
            && rule.path[..key_path.len()]
                .iter()
                .zip(key_path.iter())
                .all(|(pat, seg)| seg_matches(pat, seg))
    });
    if !any_deeper {
        return false;
    }
    match value {
        JsonVal::Object(entries) => {
            for (k, v) in entries {
                key_path.push(KeySeg::Key(k.clone()));
                let protected = is_node_protected_inner(adapter, channel, key_path, v, depth);
                key_path.pop();
                if protected {
                    return true;
                }
            }
            false
        }
        JsonVal::Array(items) => {
            key_path.push(KeySeg::ArrayElem);
            let protected = items
                .iter()
                .any(|item| is_node_protected_inner(adapter, channel, key_path, item, depth));
            key_path.pop();
            protected
        }
        JsonVal::String(text) if depth < MAX_EMBEDDED_JSON_DEPTH => {
            let Some(parsed) = parse_embedded_json(text) else {
                return false;
            };
            value_has_protected_descendant(adapter, channel, key_path, &parsed, depth + 1)
        }
        _ => false,
    }
}

fn is_node_protected_inner(
    adapter: &str,
    channel: &ActiveChannel,
    key_path: &mut Vec<KeySeg>,
    value: &JsonVal,
    depth: usize,
) -> bool {
    if let Some(policy) = rule_policy_at(adapter, Some(channel), key_path) {
        let matched = match policy {
            KeepPolicy::Exact | KeepPolicy::KeepKey(_) | KeepPolicy::KeepKeyNonEmpty(_) => true,
            KeepPolicy::KeepDelimitedPrefix { open, close, .. } => value
                .as_str()
                .is_some_and(|raw| delimited_prefix_end(raw, open, close).is_some()),
        };
        if matched {
            return true;
        }
    }
    value_has_protected_descendant(adapter, channel, key_path, value, depth)
}

struct EmbeddedLayer {
    host_path: Vec<PathSeg>,
    style: EmbeddedStyle,
    value: JsonVal,
}

struct Session {
    adapter: String,
    root: JsonVal,
    embedded: Vec<EmbeddedLayer>,
    active_channel: Option<ActiveChannel>,
    key_path: Vec<KeySeg>,
    baseline: ReplayTrace,
    mode: TrimMode,
    changed: bool,
    first_drop: Option<String>,
    dry_run_changes: Vec<DryRunChange>,
}

fn render_pretty(value: &JsonVal) -> Result<String, String> {
    let mut rendered =
        serde_json::to_string_pretty(value).map_err(|err| format!("serializing sample: {err}"))?;
    rendered.push('\n');
    Ok(rendered)
}

fn render_embedded(value: &JsonVal, style: EmbeddedStyle) -> Result<String, String> {
    match style {
        EmbeddedStyle::Compact => {
            serde_json::to_string(value).map_err(|err| format!("serializing embedded JSON: {err}"))
        }
        EmbeddedStyle::Pretty { trailing_newline } => {
            let mut out = serde_json::to_string_pretty(value)
                .map_err(|err| format!("serializing embedded JSON: {err}"))?;
            if trailing_newline {
                out.push('\n');
            }
            Ok(out)
        }
    }
}

fn parse_embedded_json(raw: &str) -> Option<JsonVal> {
    let trimmed = raw.trim();
    let looks_structured = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    if !looks_structured {
        return None;
    }
    let parsed: JsonVal = serde_json::from_str(raw).ok()?;
    matches!(parsed, JsonVal::Object(_) | JsonVal::Array(_)).then_some(parsed)
}

fn is_zero_int(num: &serde_json::Number) -> bool {
    num.as_u64() == Some(0) || num.as_i64() == Some(0)
}

fn is_removable_input_channel(channel_type: &str) -> bool {
    matches!(
        channel_type,
        "transcript" | "session_file" | "file" | "sqlite" | "probe_response"
    )
}

impl Session {
    fn new(raw: &str, mode: TrimMode) -> Result<Self, String> {
        let sample = parse_sample(raw).map_err(|err| err.to_string())?;
        let adapter = sample.adapter.clone();
        let baseline = trace_sample(&sample)?;
        let root: JsonVal =
            serde_json::from_str(raw).map_err(|err| format!("parsing sample JSON AST: {err}"))?;
        Ok(Self {
            adapter,
            root,
            embedded: Vec::new(),
            active_channel: None,
            key_path: Vec::new(),
            baseline,
            mode,
            changed: false,
            first_drop: None,
            dry_run_changes: Vec::new(),
        })
    }

    fn is_check(&self) -> bool {
        self.mode == TrimMode::Check
    }

    fn current_policy(&self) -> Option<KeepPolicy> {
        rule_policy_at(&self.adapter, self.active_channel.as_ref(), &self.key_path)
    }

    fn has_protected_descendant(&self, value: &JsonVal, depth: usize) -> bool {
        let Some(channel) = self.active_channel.as_ref() else {
            return false;
        };
        let mut path = self.key_path.clone();
        value_has_protected_descendant(&self.adapter, channel, &mut path, value, depth)
    }

    fn container_range_has_protected(
        &self,
        path: &[PathSeg],
        kind: ContainerKind,
        lo: usize,
        hi: usize,
        depth: usize,
    ) -> Result<bool, String> {
        let Some(channel) = self.active_channel.as_ref() else {
            return Ok(false);
        };
        let mut scratch = self.key_path.clone();
        let container = self.value_at(path)?;
        match kind {
            ContainerKind::Array => {
                let items = container
                    .as_array()
                    .ok_or_else(|| "expected JSON array".to_owned())?;
                scratch.push(KeySeg::ArrayElem);
                let protected = items[lo..hi].iter().any(|item| {
                    is_node_protected_inner(&self.adapter, channel, &mut scratch, item, depth)
                });
                Ok(protected)
            }
            ContainerKind::Object => {
                let entries = container
                    .as_object()
                    .ok_or_else(|| "expected JSON object".to_owned())?;
                for (key, val) in &entries[lo..hi] {
                    scratch.push(KeySeg::Key(key.clone()));
                    let protected =
                        is_node_protected_inner(&self.adapter, channel, &mut scratch, val, depth);
                    scratch.pop();
                    if protected {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    fn minimize_with_channel(
        &mut self,
        channel: ActiveChannel,
        path: &[PathSeg],
        label: &str,
    ) -> Result<(), String> {
        self.active_channel = Some(channel);
        self.key_path.clear();
        let result = self.minimize_value(path, label, 0);
        self.key_path.clear();
        self.active_channel = None;
        result
    }

    fn minimize_rows(
        &mut self,
        rows_path: &[PathSeg],
        label: &str,
        row_channel: ActiveChannel,
    ) -> Result<(), String> {
        self.active_channel = None;
        self.key_path.clear();
        self.prune_container(rows_path, ContainerKind::Array, true, label, 0)?;
        if self.stopped() {
            return Ok(());
        }
        let len = self
            .value_at(rows_path)?
            .as_array()
            .map_or(0, <[JsonVal]>::len);
        let mut child_path = rows_path.to_vec();
        child_path.push(PathSeg::Index(0));
        for idx in 0..len {
            if self.stopped() {
                return Ok(());
            }
            *child_path.last_mut().ok_or("missing path slot")? = PathSeg::Index(idx);
            let child_label = format!("{label}[{idx}]");
            self.minimize_with_channel(row_channel.clone(), &child_path, &child_label)?;
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.is_check() && self.first_drop.is_some()
    }

    fn active_root(&self) -> &JsonVal {
        self.embedded
            .last()
            .map_or(&self.root, |layer| &layer.value)
    }

    fn active_root_mut(&mut self) -> &mut JsonVal {
        self.embedded
            .last_mut()
            .map_or(&mut self.root, |layer| &mut layer.value)
    }

    fn value_at(&self, path: &[PathSeg]) -> Result<&JsonVal, String> {
        self.active_root()
            .at(path)
            .ok_or_else(|| "internal path missing in JSON AST".to_owned())
    }

    fn value_at_mut(&mut self, path: &[PathSeg]) -> Result<&mut JsonVal, String> {
        self.active_root_mut()
            .at_mut(path)
            .ok_or_else(|| "internal path missing in JSON AST".to_owned())
    }

    fn sync_embedded_to_root(&mut self) -> Result<(), String> {
        for idx in (0..self.embedded.len()).rev() {
            let rendered = render_embedded(&self.embedded[idx].value, self.embedded[idx].style)?;
            let host_path = self.embedded[idx].host_path.clone();
            let target_root = if idx == 0 {
                &mut self.root
            } else {
                &mut self.embedded[idx - 1].value
            };
            let slot = target_root
                .at_mut(&host_path)
                .ok_or_else(|| "embedded host path missing".to_owned())?;
            *slot = JsonVal::String(rendered);
        }
        Ok(())
    }

    fn candidate_preserves_trace(&mut self) -> Result<bool, String> {
        self.sync_embedded_to_root()?;
        let compact = serde_json::to_string(&self.root)
            .map_err(|err| format!("serializing candidate JSON: {err}"))?;
        let Ok(sample) = parse_sample(&compact) else {
            return Ok(false);
        };
        let Ok(trace) = trace_sample(&sample) else {
            return Ok(false);
        };
        Ok(trace == self.baseline)
    }

    fn record_check_drop(&mut self, description: impl FnOnce() -> String) {
        if self.first_drop.is_none() {
            self.first_drop = Some(description());
        }
    }

    fn record_replace(&mut self, label: &str, kind: ReplaceKind) {
        self.changed = true;
        match self.mode {
            TrimMode::Trim => {}
            TrimMode::Check => self.record_check_drop(|| kind.check_description(label)),
            TrimMode::DryRun => {
                if matches!(kind, ReplaceKind::ShortenBytes(_))
                    && let Some(DryRunChange::Replace {
                        path,
                        kind: prev_kind @ ReplaceKind::ShortenBytes(_),
                    }) = self.dry_run_changes.last_mut()
                    && path == label
                {
                    *prev_kind = kind;
                    return;
                }
                self.dry_run_changes.push(DryRunChange::Replace {
                    path: label.to_owned(),
                    kind,
                });
            }
        }
    }

    fn try_replace_value(
        &mut self,
        path: &[PathSeg],
        replacement: JsonVal,
        label: &str,
        kind: ReplaceKind,
    ) -> Result<bool, String> {
        let prev = {
            let slot = self.value_at_mut(path)?;
            std::mem::replace(slot, replacement)
        };
        let accepted = self.candidate_preserves_trace()?;
        if accepted {
            self.record_replace(label, kind);
            if self.is_check() {
                let slot = self.value_at_mut(path)?;
                *slot = prev;
            }
            Ok(true)
        } else {
            let slot = self.value_at_mut(path)?;
            *slot = prev;
            Ok(false)
        }
    }

    fn run_pass(&mut self) -> Result<(), String> {
        let Some(steps_entry) = self.root.field_index("steps") else {
            return Ok(());
        };
        let steps_path = [PathSeg::Entry(steps_entry)];

        self.prune_removable_input_steps(&steps_path)?;
        if self.stopped() {
            return Ok(());
        }

        let step_count = self
            .root
            .at(&steps_path)
            .and_then(JsonVal::as_array)
            .map_or(0, <[JsonVal]>::len);
        for step_idx in 0..step_count {
            if self.stopped() {
                return Ok(());
            }
            let step_path = [PathSeg::Entry(steps_entry), PathSeg::Index(step_idx)];
            let Some(step) = self.root.at(&step_path) else {
                continue;
            };
            if step.field("kind").and_then(JsonVal::as_str) != Some("input") {
                continue;
            }
            let Some(channel_entry) = step.field_index("channel") else {
                continue;
            };
            let channel_path = [
                PathSeg::Entry(steps_entry),
                PathSeg::Index(step_idx),
                PathSeg::Entry(channel_entry),
            ];
            let Some(channel) = self.root.at(&channel_path) else {
                continue;
            };
            let Some(channel_type) = channel
                .field("type")
                .and_then(JsonVal::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            match channel_type.as_str() {
                "hook" | "statusline" | "mod" => {
                    if let Some(payload_entry) = channel.field_index("payload") {
                        let mut path = channel_path.to_vec();
                        path.push(PathSeg::Entry(payload_entry));
                        let label = format!("steps[{step_idx}].channel.payload");
                        let active = match channel_type.as_str() {
                            "hook" => ActiveChannel::Hook,
                            "statusline" => ActiveChannel::Statusline,
                            _ => ActiveChannel::Mod,
                        };
                        self.minimize_with_channel(active, &path, &label)?;
                    }
                }
                "transcript" | "session_file" => {
                    if let Some(rows_entry) = channel.field_index("rows") {
                        let mut path = channel_path.to_vec();
                        path.push(PathSeg::Entry(rows_entry));
                        let label = format!("steps[{step_idx}].channel.rows");
                        let active = if channel_type == "transcript" {
                            ActiveChannel::Transcript
                        } else {
                            ActiveChannel::SessionFile
                        };
                        self.minimize_rows(&path, &label, active)?;
                    }
                }
                "sqlite" => {
                    if let Some(tables_entry) = channel.field_index("tables") {
                        let mut tables_path = channel_path.to_vec();
                        tables_path.push(PathSeg::Entry(tables_entry));
                        let tables_label = format!("steps[{step_idx}].channel.tables");
                        self.active_channel = None;
                        self.key_path.clear();
                        self.prune_container(
                            &tables_path,
                            ContainerKind::Object,
                            true,
                            &tables_label,
                            0,
                        )?;
                        if self.stopped() {
                            return Ok(());
                        }
                        let table_count = self
                            .value_at(&tables_path)?
                            .as_object()
                            .map_or(0, <[(String, JsonVal)]>::len);
                        for table_idx in 0..table_count {
                            if self.stopped() {
                                return Ok(());
                            }
                            let (table_name, rows_entry) = {
                                let entries = self
                                    .value_at(&tables_path)?
                                    .as_object()
                                    .ok_or_else(|| "sqlite tables not an object".to_owned())?;
                                let (name, table_val) = &entries[table_idx];
                                (name.clone(), table_val.field_index("rows"))
                            };
                            if let Some(rows_entry) = rows_entry {
                                let mut rows_path = tables_path.clone();
                                rows_path.push(PathSeg::Entry(table_idx));
                                rows_path.push(PathSeg::Entry(rows_entry));
                                let label =
                                    format!("steps[{step_idx}].channel.tables.{table_name}.rows");
                                self.minimize_rows(
                                    &rows_path,
                                    &label,
                                    ActiveChannel::SqliteTable(table_name),
                                )?;
                            }
                        }
                    }
                }
                "file" => {
                    let file_path = channel
                        .field("path")
                        .and_then(JsonVal::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if let Some(content_entry) = channel.field_index("content") {
                        let mut path = channel_path.to_vec();
                        path.push(PathSeg::Entry(content_entry));
                        let label = format!("steps[{step_idx}].channel.content");
                        self.minimize_with_channel(ActiveChannel::File(file_path), &path, &label)?;
                    }
                }
                "probe_response" => {
                    if let Some(response_entry) = channel.field_index("response") {
                        let mut response_path = channel_path.to_vec();
                        response_path.push(PathSeg::Entry(response_entry));
                        let field_entries: Vec<(String, usize)> = self
                            .value_at(&response_path)?
                            .as_object()
                            .map(|entries| {
                                entries
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, (k, _))| {
                                        matches!(k.as_str(), "stdout" | "stderr" | "body")
                                    })
                                    .map(|(idx, (k, _))| (k.clone(), idx))
                                    .collect()
                            })
                            .unwrap_or_default();
                        for (field_name, field_idx) in field_entries {
                            if self.stopped() {
                                return Ok(());
                            }
                            let mut field_path = response_path.clone();
                            field_path.push(PathSeg::Entry(field_idx));
                            let label = format!("steps[{step_idx}].channel.response.{field_name}");
                            self.minimize_with_channel(
                                ActiveChannel::ProbeField(field_name),
                                &field_path,
                                &label,
                            )?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn prune_removable_input_steps(&mut self, steps_path: &[PathSeg]) -> Result<(), String> {
        let (removable, has_non_removable_input) = {
            let Some(steps) = self.root.at(steps_path).and_then(JsonVal::as_array) else {
                return Ok(());
            };
            let mut removable = Vec::new();
            let mut non_removable = false;
            for (idx, step) in steps.iter().enumerate() {
                if step.field("kind").and_then(JsonVal::as_str) != Some("input") {
                    continue;
                }
                let channel_type = step
                    .field("channel")
                    .and_then(|c| c.field("type"))
                    .and_then(JsonVal::as_str)
                    .unwrap_or("");
                if is_removable_input_channel(channel_type) {
                    removable.push(idx);
                } else {
                    non_removable = true;
                }
            }
            (removable, non_removable)
        };
        self.prune_range(
            removable.len(),
            has_non_removable_input,
            |session, lo, hi| session.try_remove_step_indices(steps_path, &removable[lo..hi]),
        )
    }

    fn try_remove_step_indices(
        &mut self,
        steps_path: &[PathSeg],
        indices: &[usize],
    ) -> Result<bool, String> {
        let mut removed: Vec<(usize, JsonVal)> = Vec::with_capacity(indices.len());
        {
            let steps = self
                .root
                .at_mut(steps_path)
                .and_then(JsonVal::as_array_mut)
                .ok_or_else(|| "steps is not an array".to_owned())?;
            for &idx in indices.iter().rev() {
                removed.push((idx, steps.remove(idx)));
            }
        }
        let accepted = self.candidate_preserves_trace()?;
        if accepted {
            self.changed = true;
            match self.mode {
                TrimMode::Trim => {}
                TrimMode::Check => self.record_check_drop(|| {
                    if indices.len() == 1 {
                        format!("drop input step steps[{}]", indices[0])
                    } else {
                        format!(
                            "drop {} input steps ({}..={})",
                            indices.len(),
                            indices[0],
                            indices[indices.len() - 1]
                        )
                    }
                }),
                TrimMode::DryRun => {
                    for &idx in indices.iter().rev() {
                        self.dry_run_changes
                            .push(DryRunChange::Delete(format!("steps[{idx}]")));
                    }
                }
            }
            if self.is_check() {
                let steps = self
                    .root
                    .at_mut(steps_path)
                    .and_then(JsonVal::as_array_mut)
                    .ok_or_else(|| "steps is not an array".to_owned())?;
                for (idx, val) in removed.into_iter().rev() {
                    steps.insert(idx, val);
                }
            }
            Ok(true)
        } else {
            let steps = self
                .root
                .at_mut(steps_path)
                .and_then(JsonVal::as_array_mut)
                .ok_or_else(|| "steps is not an array".to_owned())?;
            for (idx, val) in removed.into_iter().rev() {
                steps.insert(idx, val);
            }
            Ok(false)
        }
    }

    fn minimize_value(
        &mut self,
        path: &[PathSeg],
        label: &str,
        depth: usize,
    ) -> Result<(), String> {
        if self.stopped() {
            return Ok(());
        }
        let policy = self.current_policy();
        if matches!(policy, Some(KeepPolicy::Exact)) {
            return Ok(());
        }
        enum Kind {
            Null,
            Bool(bool),
            Number(serde_json::Number),
            String,
            Array,
            Object,
        }
        let kind = match self.value_at(path)? {
            JsonVal::Null => Kind::Null,
            JsonVal::Bool(b) => Kind::Bool(*b),
            JsonVal::Number(n) => Kind::Number(n.clone()),
            JsonVal::String(_) => Kind::String,
            JsonVal::Array(_) => Kind::Array,
            JsonVal::Object(_) => Kind::Object,
        };
        match kind {
            Kind::Null => Ok(()),
            Kind::Bool(false) => Ok(()),
            Kind::Bool(true) => {
                let _ = self.try_replace_value(
                    path,
                    JsonVal::Bool(false),
                    label,
                    ReplaceKind::BoolFalse,
                )?;
                Ok(())
            }
            Kind::Number(num) => {
                if is_zero_int(&num) {
                    return Ok(());
                }
                if self.try_replace_value(
                    path,
                    JsonVal::Number(serde_json::Number::from(0u64)),
                    label,
                    ReplaceKind::ZeroInt,
                )? {
                    return Ok(());
                }
                if num.is_f64()
                    && num.as_f64() != Some(0.0)
                    && let Some(zero_f) = serde_json::Number::from_f64(0.0)
                {
                    let _ = self.try_replace_value(
                        path,
                        JsonVal::Number(zero_f),
                        label,
                        ReplaceKind::ZeroFloat,
                    )?;
                }
                Ok(())
            }
            Kind::String => self.minimize_string(path, label, depth, policy),
            Kind::Array => {
                let allow_empty = !matches!(policy, Some(KeepPolicy::KeepKeyNonEmpty(_)));
                self.prune_container(path, ContainerKind::Array, allow_empty, label, depth)?;
                if self.stopped() {
                    return Ok(());
                }
                let len = self.value_at(path)?.as_array().map_or(0, <[JsonVal]>::len);
                let mut child_path = path.to_vec();
                child_path.push(PathSeg::Index(0));
                self.key_path.push(KeySeg::ArrayElem);
                let result = (|| -> Result<(), String> {
                    for idx in 0..len {
                        if self.stopped() {
                            return Ok(());
                        }
                        *child_path.last_mut().ok_or("missing path slot")? = PathSeg::Index(idx);
                        let child_label = format!("{label}[{idx}]");
                        self.minimize_value(&child_path, &child_label, depth)?;
                    }
                    Ok(())
                })();
                self.key_path.pop();
                result
            }
            Kind::Object => {
                let allow_empty = !matches!(policy, Some(KeepPolicy::KeepKeyNonEmpty(_)));
                self.prune_container(path, ContainerKind::Object, allow_empty, label, depth)?;
                if self.stopped() {
                    return Ok(());
                }
                let len = self
                    .value_at(path)?
                    .as_object()
                    .map_or(0, <[(String, JsonVal)]>::len);
                let mut child_path = path.to_vec();
                child_path.push(PathSeg::Entry(0));
                for idx in 0..len {
                    if self.stopped() {
                        return Ok(());
                    }
                    let key = self
                        .value_at(path)?
                        .as_object()
                        .and_then(|entries| entries.get(idx))
                        .map(|(k, _)| k.clone())
                        .ok_or_else(|| "object entry index out of bounds".to_owned())?;
                    *child_path.last_mut().ok_or("missing path slot")? = PathSeg::Entry(idx);
                    let child_label = format!("{label}.{key}");
                    self.key_path.push(KeySeg::Key(key));
                    let result = self.minimize_value(&child_path, &child_label, depth);
                    self.key_path.pop();
                    result?;
                }
                Ok(())
            }
        }
    }

    fn minimize_string(
        &mut self,
        path: &[PathSeg],
        label: &str,
        depth: usize,
        policy: Option<KeepPolicy>,
    ) -> Result<(), String> {
        let initial = self
            .value_at(path)?
            .as_str()
            .ok_or_else(|| "expected string".to_owned())?
            .to_owned();
        if initial.is_empty() {
            return Ok(());
        }
        let locked_prefix_len = match policy {
            Some(KeepPolicy::KeepDelimitedPrefix { open, close, .. }) => {
                delimited_prefix_end(&initial, open, close).unwrap_or(0)
            }
            _ => 0,
        };
        if locked_prefix_len > 0 {
            if locked_prefix_len == initial.len() {
                return Ok(());
            }
            let prefix = initial[..locked_prefix_len].to_owned();
            if self.try_replace_value(
                path,
                JsonVal::String(prefix.clone()),
                label,
                ReplaceKind::DropPreservedSuffix,
            )? {
                return Ok(());
            }
            self.prune_string_lines(path, label, &prefix, false)?;
            if self.stopped() {
                return Ok(());
            }
            return self.minimize_string_tail(path, label, &prefix, false);
        }

        let min_non_empty = matches!(policy, Some(KeepPolicy::KeepKeyNonEmpty(_)));
        let keep_embedded = self.has_protected_descendant(&JsonVal::String(initial.clone()), depth);
        if !min_non_empty
            && !keep_embedded
            && self.try_replace_value(
                path,
                JsonVal::String(String::new()),
                label,
                ReplaceKind::EmptyString,
            )?
        {
            return Ok(());
        }
        if depth < MAX_EMBEDDED_JSON_DEPTH
            && let Some(embedded) = parse_embedded_json(&initial)
        {
            let compact = render_embedded(&embedded, EmbeddedStyle::Compact)?;
            let chosen_style = if compact == initial {
                Some(EmbeddedStyle::Compact)
            } else if compact.len() < initial.len() {
                if self.try_replace_value(
                    path,
                    JsonVal::String(compact),
                    label,
                    ReplaceKind::CompactEmbeddedJson,
                )? {
                    if self.stopped() {
                        return Ok(());
                    }
                    Some(EmbeddedStyle::Compact)
                } else {
                    let pretty = EmbeddedStyle::Pretty {
                        trailing_newline: initial.ends_with('\n'),
                    };
                    (render_embedded(&embedded, pretty)? == initial).then_some(pretty)
                }
            } else {
                None
            };
            if let Some(style) = chosen_style {
                self.embedded.push(EmbeddedLayer {
                    host_path: path.to_vec(),
                    style,
                    value: embedded,
                });
                let result = self.minimize_value(&[], label, depth + 1);
                let Some(layer) = self.embedded.pop() else {
                    return Err("embedded stack underflow".to_owned());
                };
                let final_str = render_embedded(&layer.value, layer.style)?;
                let slot = self.value_at_mut(&layer.host_path)?;
                *slot = JsonVal::String(final_str);
                return result;
            }
            if keep_embedded {
                return Ok(());
            }
        }

        let require_non_ws = min_non_empty && !initial.trim().is_empty();
        if require_non_ws && self.try_first_non_ws_placeholder(path, label, &initial)? {
            return Ok(());
        }
        self.prune_string_lines(path, label, "", require_non_ws)?;
        if self.stopped() {
            return Ok(());
        }
        self.minimize_string_tail(path, label, "", require_non_ws)
    }

    fn try_first_non_ws_placeholder(
        &mut self,
        path: &[PathSeg],
        label: &str,
        text: &str,
    ) -> Result<bool, String> {
        let Some(ch) = text.chars().find(|c| !c.is_whitespace()) else {
            return Ok(false);
        };
        let placeholder = ch.to_string();
        if placeholder.len() >= text.len() {
            return Ok(false);
        }
        self.try_replace_value(
            path,
            JsonVal::String(placeholder),
            label,
            ReplaceKind::ShortenOneChar,
        )
    }

    fn prune_string_lines(
        &mut self,
        path: &[PathSeg],
        label: &str,
        locked_prefix: &str,
        require_non_ws: bool,
    ) -> Result<(), String> {
        let current = self
            .value_at(path)?
            .as_str()
            .ok_or_else(|| "expected string".to_owned())?
            .to_owned();
        let suffix = &current[locked_prefix.len()..];
        if !suffix.contains('\n') {
            return Ok(());
        }
        let mut lines: Vec<String> = suffix.split_inclusive('\n').map(str::to_owned).collect();
        let len = lines.len();
        self.prune_range(len, false, |session, lo, hi| {
            let mut candidate = String::with_capacity(
                locked_prefix.len()
                    + lines[..lo].iter().map(String::len).sum::<usize>()
                    + lines[hi..].iter().map(String::len).sum::<usize>(),
            );
            candidate.push_str(locked_prefix);
            for line in &lines[..lo] {
                candidate.push_str(line);
            }
            for line in &lines[hi..] {
                candidate.push_str(line);
            }
            if require_non_ws && candidate.trim().is_empty() {
                return Ok(false);
            }
            let accepted = session.try_replace_value(
                path,
                JsonVal::String(candidate),
                label,
                ReplaceKind::DropLines { lo, hi },
            )?;
            if accepted && !session.is_check() {
                lines.drain(lo..hi);
            }
            Ok(accepted)
        })
    }

    fn minimize_string_tail(
        &mut self,
        path: &[PathSeg],
        label: &str,
        locked_prefix: &str,
        require_non_ws: bool,
    ) -> Result<(), String> {
        let current = self
            .value_at(path)?
            .as_str()
            .ok_or_else(|| "expected string".to_owned())?
            .to_owned();
        let suffix = &current[locked_prefix.len()..];
        let cuts: Vec<usize> = suffix
            .char_indices()
            .skip(1)
            .map(|(idx, _)| locked_prefix.len() + idx)
            .collect();
        if cuts.is_empty() {
            return Ok(());
        }
        if locked_prefix.is_empty() && require_non_ws {
            if self.try_first_non_ws_placeholder(path, label, &current)? {
                return Ok(());
            }
        } else {
            let first_cut = cuts[0];
            if self.try_replace_value(
                path,
                JsonVal::String(current[..first_cut].to_owned()),
                label,
                ReplaceKind::ShortenOneChar,
            )? {
                return Ok(());
            }
        }
        if cuts.len() == 1 {
            return Ok(());
        }
        let last_idx = cuts.len() - 1;
        let last_cut = cuts[last_idx];
        if require_non_ws && current[..last_cut].trim().is_empty() {
            return Ok(());
        }
        if !self.try_replace_value(
            path,
            JsonVal::String(current[..last_cut].to_owned()),
            label,
            ReplaceKind::ShortenBytes(last_cut),
        )? {
            return Ok(());
        }
        if self.stopped() {
            return Ok(());
        }
        let mut lo = 1usize;
        let mut hi = last_idx;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let cut = cuts[mid];
            if require_non_ws && current[..cut].trim().is_empty() {
                lo = mid + 1;
                continue;
            }
            let next = current[..cut].to_owned();
            if self.try_replace_value(
                path,
                JsonVal::String(next),
                label,
                ReplaceKind::ShortenBytes(cut),
            )? {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Ok(())
    }

    fn prune_range<F>(
        &mut self,
        len: usize,
        allow_empty: bool,
        mut try_remove: F,
    ) -> Result<(), String>
    where
        F: FnMut(&mut Self, usize, usize) -> Result<bool, String>,
    {
        if len == 0 {
            return Ok(());
        }
        if allow_empty && try_remove(self, 0, len)? {
            return Ok(());
        }
        if len <= 1 || self.stopped() {
            return Ok(());
        }
        let mut remaining = len;
        self.prune_range_halves(0, len, &mut remaining, &mut try_remove)
    }

    fn prune_range_halves<F>(
        &mut self,
        lo: usize,
        hi: usize,
        remaining: &mut usize,
        try_remove: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(&mut Self, usize, usize) -> Result<bool, String>,
    {
        if self.stopped() || hi.saturating_sub(lo) <= 1 {
            return Ok(());
        }
        let mid = lo + (hi - lo) / 2;
        for (seg_lo, seg_hi) in [(mid, hi), (lo, mid)] {
            if self.stopped() {
                return Ok(());
            }
            let seg_len = seg_hi - seg_lo;
            if seg_len < *remaining && try_remove(self, seg_lo, seg_hi)? {
                *remaining -= seg_len;
                continue;
            }
            if seg_len > 1 {
                self.prune_range_halves(seg_lo, seg_hi, remaining, try_remove)?;
            }
        }
        Ok(())
    }

    fn prune_container(
        &mut self,
        path: &[PathSeg],
        kind: ContainerKind,
        allow_empty: bool,
        label: &str,
        depth: usize,
    ) -> Result<(), String> {
        let len = match kind {
            ContainerKind::Array => self.value_at(path)?.as_array().map_or(0, <[JsonVal]>::len),
            ContainerKind::Object => self
                .value_at(path)?
                .as_object()
                .map_or(0, <[(String, JsonVal)]>::len),
        };
        self.prune_range(len, allow_empty, |session, lo, hi| {
            session.try_remove_container_range(path, kind, lo, hi, label, depth)
        })
    }

    fn try_remove_container_range(
        &mut self,
        path: &[PathSeg],
        kind: ContainerKind,
        lo: usize,
        hi: usize,
        label: &str,
        depth: usize,
    ) -> Result<bool, String> {
        if self.container_range_has_protected(path, kind, lo, hi, depth)? {
            return Ok(false);
        }
        let removed = match kind {
            ContainerKind::Array => {
                let items = self
                    .value_at_mut(path)?
                    .as_array_mut()
                    .ok_or_else(|| "expected JSON array".to_owned())?;
                RemovedRange::Array(items.drain(lo..hi).collect())
            }
            ContainerKind::Object => {
                let entries = self
                    .value_at_mut(path)?
                    .as_object_mut()
                    .ok_or_else(|| "expected JSON object".to_owned())?;
                RemovedRange::Object(entries.drain(lo..hi).collect())
            }
        };
        let accepted = self.candidate_preserves_trace()?;
        if accepted {
            self.changed = true;
            match self.mode {
                TrimMode::Trim => {}
                TrimMode::Check => self.record_check_drop(|| match &removed {
                    RemovedRange::Array(_) if hi - lo == 1 => format!("drop {label}[{lo}]"),
                    RemovedRange::Array(_) => format!("drop {label}[{lo}..{hi}]"),
                    RemovedRange::Object(entries) if entries.len() == 1 => {
                        format!("drop {label}.{}", entries[0].0)
                    }
                    RemovedRange::Object(entries) => {
                        let first = &entries[0].0;
                        let last = &entries[entries.len() - 1].0;
                        format!(
                            "drop {} keys from {label} ({first}..={last})",
                            entries.len()
                        )
                    }
                }),
                TrimMode::DryRun => match &removed {
                    RemovedRange::Array(_) => {
                        for idx in (lo..hi).rev() {
                            self.dry_run_changes
                                .push(DryRunChange::Delete(format!("{label}[{idx}]")));
                        }
                    }
                    RemovedRange::Object(entries) => {
                        for (key, _) in entries {
                            self.dry_run_changes
                                .push(DryRunChange::Delete(format!("{label}.{key}")));
                        }
                    }
                },
            }
        }
        if !accepted || self.is_check() {
            match removed {
                RemovedRange::Array(removed) => {
                    let items = self
                        .value_at_mut(path)?
                        .as_array_mut()
                        .ok_or_else(|| "expected JSON array".to_owned())?;
                    items.splice(lo..lo, removed);
                }
                RemovedRange::Object(removed) => {
                    let entries = self
                        .value_at_mut(path)?
                        .as_object_mut()
                        .ok_or_else(|| "expected JSON object".to_owned())?;
                    entries.splice(lo..lo, removed);
                }
            }
        }
        Ok(accepted)
    }
}

fn compute_trim_stamp(root: &JsonVal) -> Result<String, String> {
    let entries = root
        .as_object()
        .ok_or_else(|| "sample root must be a JSON object".to_owned())?;
    let without_stamp = JsonVal::Object(
        entries
            .iter()
            .filter(|(key, _)| key != TRIM_STAMP_KEY)
            .cloned()
            .collect(),
    );
    let canonical = render_pretty(&without_stamp)?;
    let digest = Sha256::digest(canonical.as_bytes());
    Ok(hex::encode(digest)[..TRIM_STAMP_LEN].to_owned())
}

fn set_trim_stamp(root: &mut JsonVal, stamp: String) -> Result<(), String> {
    let entries = root
        .as_object_mut()
        .ok_or_else(|| "sample root must be a JSON object".to_owned())?;
    if let Some(existing_idx) = entries.iter().position(|(key, _)| key == TRIM_STAMP_KEY) {
        entries[existing_idx].1 = JsonVal::String(stamp);
        return Ok(());
    }
    let insert_at = entries
        .iter()
        .position(|(key, _)| key == "steps")
        .unwrap_or(entries.len());
    entries.insert(
        insert_at,
        (TRIM_STAMP_KEY.to_owned(), JsonVal::String(stamp)),
    );
    Ok(())
}

fn verify_trim_stamp_val(root: &JsonVal) -> Result<(), String> {
    let actual = root
        .field(TRIM_STAMP_KEY)
        .and_then(JsonVal::as_str)
        .ok_or_else(|| format!("missing `{TRIM_STAMP_KEY}`"))?;
    let expected = compute_trim_stamp(root)?;
    if actual != expected {
        return Err(format!(
            "`{TRIM_STAMP_KEY}` mismatch (found `{actual}`, expected `{expected}`)"
        ));
    }
    Ok(())
}

fn verify_canonical_and_stamp(raw: &str, root: &JsonVal) -> Result<(), String> {
    let canonical = render_pretty(root)?;
    if raw != canonical {
        return Err(
            "sample JSON is not canonically pretty-printed (duplicate keys or non-canonical formatting)"
                .to_owned(),
        );
    }
    verify_trim_stamp_val(root)
}

fn run_to_fixpoint(raw: &str, mode: TrimMode) -> Result<Session, String> {
    let mut session = Session::new(raw, mode)?;
    loop {
        session.changed = false;
        session.run_pass()?;
        if !session.changed {
            return Ok(session);
        }
    }
}

fn render_stamped(mut root: JsonVal) -> Result<String, String> {
    let stamp = compute_trim_stamp(&root)?;
    set_trim_stamp(&mut root, stamp)?;
    render_pretty(&root)
}

pub(super) fn minimize_sample_json(raw: &str) -> Result<String, String> {
    render_stamped(run_to_fixpoint(raw, TrimMode::Trim)?.root)
}

pub(super) fn verify_trim_stamp(raw: &str) -> Result<(), String> {
    let root: JsonVal =
        serde_json::from_str(raw).map_err(|err| format!("parsing sample JSON AST: {err}"))?;
    verify_canonical_and_stamp(raw, &root)
}

pub(super) fn check_sample_json(raw: &str) -> Result<Option<String>, String> {
    let mut session = Session::new(raw, TrimMode::Check)?;
    session.run_pass()?;
    if session.first_drop.is_some() {
        return Ok(session.first_drop);
    }
    match verify_canonical_and_stamp(raw, &session.root) {
        Ok(()) => Ok(None),
        Err(reason) => Ok(Some(reason)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplaceKind {
    BoolFalse,
    ZeroInt,
    ZeroFloat,
    EmptyString,
    DropPreservedSuffix,
    CompactEmbeddedJson,
    ShortenOneChar,
    DropLines { lo: usize, hi: usize },
    ShortenBytes(usize),
}

impl ReplaceKind {
    fn check_description(self, label: &str) -> String {
        match self {
            Self::BoolFalse => format!("replace {label} with false"),
            Self::ZeroInt => format!("replace {label} with 0"),
            Self::ZeroFloat => format!("replace {label} with 0.0"),
            Self::EmptyString => format!("replace {label} with \"\""),
            Self::DropPreservedSuffix => format!("drop suffix after preserved prefix in {label}"),
            Self::CompactEmbeddedJson => format!("compact embedded JSON at {label}"),
            Self::ShortenOneChar => format!("shorten {label} to 1 char"),
            Self::DropLines { lo, hi } if hi - lo == 1 => format!("drop line {lo} in {label}"),
            Self::DropLines { lo, hi } => format!("drop lines {lo}..{hi} in {label}"),
            Self::ShortenBytes(cut) => format!("shorten {label} to {cut} bytes"),
        }
    }

    fn dry_run_detail(self) -> String {
        match self {
            Self::BoolFalse => "false".to_owned(),
            Self::ZeroInt => "0".to_owned(),
            Self::ZeroFloat => "0.0".to_owned(),
            Self::EmptyString => "\"\"".to_owned(),
            Self::DropPreservedSuffix => "drop suffix after preserved prefix".to_owned(),
            Self::CompactEmbeddedJson => "compact embedded JSON".to_owned(),
            Self::ShortenOneChar => "shorten to 1 char past any preserved prefix".to_owned(),
            Self::DropLines { lo, hi } if hi - lo == 1 => format!("drop line {lo}"),
            Self::DropLines { lo, hi } => format!("drop lines {lo}..{hi}"),
            Self::ShortenBytes(cut) => format!("shorten to {cut} bytes"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DryRunChange {
    Delete(String),
    Replace { path: String, kind: ReplaceKind },
    Format(String),
}

impl fmt::Display for DryRunChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Delete(path) => write!(f, "delete {path}"),
            Self::Replace { path, kind } => write!(f, "replace {path}: {}", kind.dry_run_detail()),
            Self::Format(reason) => write!(f, "reformat: {reason}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct DryRunReport {
    before_bytes: usize,
    after_bytes: usize,
    changes: Vec<DryRunChange>,
}

fn dry_run_sample_json(raw: &str) -> Result<DryRunReport, String> {
    let mut session = run_to_fixpoint(raw, TrimMode::DryRun)?;
    if session.dry_run_changes.is_empty()
        && let Err(reason) = verify_canonical_and_stamp(raw, &session.root)
    {
        session.dry_run_changes.push(DryRunChange::Format(reason));
    }
    Ok(DryRunReport {
        before_bytes: raw.len(),
        after_bytes: render_stamped(session.root)?.len(),
        changes: session.dry_run_changes,
    })
}

fn format_dry_run_lines(
    changed: &[(String, DryRunReport)],
    total: usize,
    total_before: usize,
    total_after: usize,
    elapsed_secs: f64,
    workers: usize,
) -> Vec<String> {
    if changed.is_empty() {
        return vec![format!(
            "sample-trim --dry-run: {total}/{total} minimal in {elapsed_secs:.2}s ({workers} workers)"
        )];
    }
    let mut lines = Vec::new();
    let (mut deletions, mut replacements, mut reformats) = (0usize, 0usize, 0usize);
    for (rel, report) in changed {
        lines.push(format!(
            "{rel} ({}B -> {}B, {} change(s)):",
            report.before_bytes,
            report.after_bytes,
            report.changes.len()
        ));
        for change in &report.changes {
            match change {
                DryRunChange::Delete(_) => deletions += 1,
                DryRunChange::Replace { .. } => replacements += 1,
                DryRunChange::Format(_) => reformats += 1,
            }
            lines.push(format!("  {change}"));
        }
    }
    lines.push(
        "note: array indices reflect positions at the time of each change (after earlier deletions)"
            .to_owned(),
    );
    lines.push(format!(
        "sample-trim --dry-run: {} of {total} sample(s) would change ({deletions} deletion(s), {replacements} replacement(s), {reformats} reformat(s)), {total_before}B -> {total_after}B in {elapsed_secs:.2}s ({workers} workers)",
        changed.len()
    ));
    lines
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrimMode {
    Trim,
    Check,
    DryRun,
}

fn parse_trim_env(raw: Option<&str>) -> Result<(TrimMode, Option<String>), String> {
    let Some(raw) = raw.map(str::trim).filter(|val| !val.is_empty()) else {
        return Ok((TrimMode::Check, None));
    };
    let (mode_str, selector) = match raw.split_once(':') {
        Some((mode, sel)) => (mode, Some(sel)),
        None => (raw, None),
    };
    let mode = match mode_str {
        "trim" => TrimMode::Trim,
        "check" => TrimMode::Check,
        "dry-run" => TrimMode::DryRun,
        other => {
            return Err(format!(
                "{SAMPLE_TRIM_ENV} expected `trim`, `check`, `dry-run`, `trim:<selector>`, `check:<selector>`, or `dry-run:<selector>`; got `{other}`"
            ));
        }
    };
    let selector = match selector {
        Some("") => return Err(format!("{SAMPLE_TRIM_ENV} selector must not be empty")),
        Some(sel) => Some(sel.to_owned()),
        None => None,
    };
    Ok((mode, selector))
}

fn matches_selector(adapter: &str, version: &str, selector: Option<&str>) -> bool {
    let Some(selector) = selector else {
        return true;
    };
    match selector.split_once('/') {
        Some((sel_adapter, sel_version)) => adapter == sel_adapter && version == sel_version,
        None => adapter == selector,
    }
}

fn relative_sample_path(path: &Path) -> String {
    let root = corpus_dir();
    path.strip_prefix(&root)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[expect(
    clippy::print_stderr,
    reason = "sample-trim reports progress and summary to stderr"
)]
fn report_stderr(line: &str) {
    eprintln!("{line}");
}

#[ignore]
#[test]
fn checked_in_samples_are_minimal() {
    let raw_env = std::env::var(SAMPLE_TRIM_ENV).ok();
    let (mode, selector) = parse_trim_env(raw_env.as_deref()).unwrap_or_else(|err| panic!("{err}"));
    let loaded = corpus().unwrap_or_else(|err| panic!("loading corpus: {err}"));

    let mut targets: Vec<(usize, PathBuf, String)> = loaded
        .into_iter()
        .filter(|entry| {
            matches_selector(
                &entry.sample.adapter,
                &entry.sample.version,
                selector.as_deref(),
            )
        })
        .map(|entry| {
            let size = fs::metadata(&entry.path).map_or(0, |meta| meta.len() as usize);
            let rel = relative_sample_path(&entry.path);
            (size, entry.path, rel)
        })
        .collect();
    assert!(
        !targets.is_empty(),
        "no samples matched selector `{}`",
        selector.as_deref().unwrap_or("<all>")
    );
    targets.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));

    let started = Instant::now();
    let total = targets.len();
    let workers = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(MAX_CORPUS_WORKERS)
        .min(total)
        .max(1);
    let next_idx = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let shrinkable: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let dry_run_reports: Mutex<Vec<(String, DryRunReport)>> = Mutex::new(Vec::new());
    let stats: Mutex<Vec<(String, usize, usize, u128)>> = Mutex::new(Vec::new());

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some((_, path, rel)) = targets.get(idx) else {
                        break;
                    };
                    let item_started = Instant::now();
                    let raw = match fs::read_to_string(path) {
                        Ok(raw) => raw,
                        Err(err) => {
                            errors
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push(format!("{rel}: reading: {err}"));
                            continue;
                        }
                    };
                    match mode {
                        TrimMode::Trim => match minimize_sample_json(&raw) {
                            Ok(trimmed) => {
                                let before = raw.len();
                                let after = trimmed.len();
                                if trimmed != raw
                                    && let Err(err) = fs::write(path, &trimmed)
                                {
                                    errors
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .push(format!("{rel}: writing: {err}"));
                                    continue;
                                }
                                let elapsed_ms = item_started.elapsed().as_millis();
                                let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                                report_stderr(&format!(
                                    "[{done}/{total}] {rel}: {before}B -> {after}B ({elapsed_ms}ms)"
                                ));
                                stats.lock().unwrap_or_else(|p| p.into_inner()).push((
                                    rel.clone(),
                                    before,
                                    after,
                                    elapsed_ms,
                                ));
                            }
                            Err(err) => {
                                errors
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .push(format!("{rel}: {err}"));
                            }
                        },
                        TrimMode::Check => match check_sample_json(&raw) {
                            Ok(Some(first_drop)) => {
                                shrinkable
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .push((rel.clone(), first_drop));
                            }
                            Ok(None) => {}
                            Err(err) => {
                                errors
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .push(format!("{rel}: {err}"));
                            }
                        },
                        TrimMode::DryRun => match dry_run_sample_json(&raw) {
                            Ok(report) => {
                                dry_run_reports
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .push((rel.clone(), report));
                            }
                            Err(err) => {
                                errors
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .push(format!("{rel}: {err}"));
                            }
                        },
                    }
                }
            });
        }
    });

    let mut errors = errors.into_inner().unwrap_or_else(|p| p.into_inner());
    errors.sort();
    assert!(
        errors.is_empty(),
        "sample-trim failed on {} sample(s):\n  {}",
        errors.len(),
        errors.join("\n  ")
    );

    let elapsed = started.elapsed();
    match mode {
        TrimMode::Trim => {
            let stats = stats.into_inner().unwrap_or_else(|p| p.into_inner());
            let total_before: usize = stats.iter().map(|(_, b, _, _)| *b).sum();
            let total_after: usize = stats.iter().map(|(_, _, a, _)| *a).sum();
            let shrunk = stats.iter().filter(|(_, b, a, _)| a != b).count();
            report_stderr(&format!(
                "sample-trim: {total} samples ({shrunk} rewritten), {total_before}B -> {total_after}B in {:.2}s ({workers} workers)",
                elapsed.as_secs_f64()
            ));
        }
        TrimMode::Check => {
            let mut shrinkable = shrinkable.into_inner().unwrap_or_else(|p| p.into_inner());
            shrinkable.sort_by(|a, b| a.0.cmp(&b.0));
            if !shrinkable.is_empty() {
                let lines: Vec<String> = shrinkable
                    .iter()
                    .map(|(rel, drop_desc)| format!("  {rel}: {drop_desc}"))
                    .collect();
                panic!(
                    "sample-trim --check: {} of {total} sample(s) can still shrink:\n{}\nrun `cargo xtask sample-trim` to rewrite",
                    shrinkable.len(),
                    lines.join("\n")
                );
            }
            report_stderr(&format!(
                "sample-trim --check: {total}/{total} minimal in {:.2}s ({workers} workers)",
                elapsed.as_secs_f64()
            ));
        }
        TrimMode::DryRun => {
            let reports = dry_run_reports
                .into_inner()
                .unwrap_or_else(|p| p.into_inner());
            let total_before: usize = reports.iter().map(|(_, r)| r.before_bytes).sum();
            let total_after: usize = reports.iter().map(|(_, r)| r.after_bytes).sum();
            let mut changed: Vec<(String, DryRunReport)> = reports
                .into_iter()
                .filter(|(_, r)| !r.changes.is_empty())
                .collect();
            changed.sort_by(|a, b| a.0.cmp(&b.0));
            for line in format_dry_run_lines(
                &changed,
                total,
                total_before,
                total_after,
                elapsed.as_secs_f64(),
                workers,
            ) {
                report_stderr(&line);
            }
        }
    }
}

#[test]
fn checked_in_samples_carry_valid_trim_stamps() {
    let loaded = corpus().unwrap_or_else(|err| panic!("loading corpus: {err}"));
    let mut failures = Vec::new();
    for entry in loaded {
        let rel = relative_sample_path(&entry.path);
        match fs::read_to_string(&entry.path) {
            Ok(raw) => {
                if let Err(reason) = verify_trim_stamp(&raw) {
                    failures.push(format!("  {rel}: {reason}"));
                }
            }
            Err(err) => failures.push(format!("  {rel}: reading: {err}")),
        }
    }
    failures.sort();
    assert!(
        failures.is_empty(),
        "{} checked-in sample(s) have a missing or stale trim_stamp:\n{}\nrun `cargo xtask sample-trim` (or `cargo xtask sample-trim <adapter>/<version>`) to rewrite and stamp",
        failures.len(),
        failures.join("\n")
    );
}

fn synthetic_claude_sample() -> &'static str {
    r#"{
  "adapter": "claude",
  "version": "2.1.345",
  "scenario": "turn_starts",
  "provenance": "synthetic",
  "citation": "synthetic minimizer test fixture",
  "clock_epoch": "2026-10-09T12:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "file",
        "path": "unused.json",
        "content": "{\"extra\": \"remove-me\", \"list\": [1, 2, 3]}"
      }
    },
    {
      "kind": "input",
      "offset_ms": 100,
      "channel": {
        "type": "transcript",
        "path": "projects/sample/s1.jsonl",
        "rows": [
          {
            "type": "system",
            "unused_row_field": "drop me"
          },
          {
            "type": "user",
            "uuid": "u-1",
            "message": {
              "role": "user",
              "content": "Ship the fix."
            },
            "unused_deep": {
              "a": 123,
              "b": ["x", "y"]
            }
          }
        ]
      }
    },
    {
      "kind": "input",
      "offset_ms": 200,
      "channel": {
        "type": "hook",
        "event": "UserPromptSubmit",
        "payload": {
          "zeta_unused": "must disappear",
          "session_id": "01a14099-c659-78d2-bf18-e77de8ed4301",
          "transcript_path": "{{provider_home}}/projects/sample/s1.jsonl",
          "cwd": "/workspace/sample",
          "hook_event_name": "UserPromptSubmit",
          "prompt": "Ship the fix.",
          "nested_unused": { "keep": false, "arr": [1, 2, 3] }
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running",
      "prompt": "Ship the fix."
    }
  ]
}
"#
}

fn synthetic_sqlite_sample() -> &'static str {
    r#"{
  "adapter": "opencode",
  "version": "2.5.1",
  "scenario": "context_fill",
  "provenance": "synthetic",
  "citation": "synthetic sqlite minimizer test",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "hook",
        "event": "chat_message",
        "payload": {
          "hook_event_name": "chat_message",
          "session_id": "ses_1",
          "cwd": "/workspace/sample",
          "worktree_path": "/workspace/sample",
          "prompt": "Run tests"
        }
      }
    },
    {
      "kind": "input",
      "offset_ms": 100,
      "channel": {
        "type": "sqlite",
        "root": "home",
        "path": ".local/share/opencode/opencode.db",
        "tables": {
          "unused_table": {
            "ddl": "CREATE TABLE unused_table (id TEXT PRIMARY KEY, body TEXT NOT NULL)",
            "rows": [
              { "id": "u1", "body": "unused payload" }
            ]
          },
          "session_v2": {
            "ddl": "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, slug TEXT NOT NULL, directory TEXT NOT NULL, title TEXT, version TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
            "rows": [
              {
                "id": "ses_1",
                "project_id": "proj_long_unused_suffix",
                "slug": "long-unused-slug",
                "directory": "/workspace/sample",
                "title": "Nullable unused title text",
                "version": "2.5.1",
                "time_created": 1797033600000,
                "time_updated": 1797033607852
              }
            ]
          },
          "session_message": {
            "ddl": "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL)",
            "rows": [
              {
                "id": "msg_1",
                "session_id": "ses_1",
                "type": "assistant",
                "seq": 1,
                "time_created": 1797033600019,
                "time_updated": 1797033601962,
                "data": {
                  "cost": 0,
                  "finish": "stop",
                  "model": {
                    "id": "deepseek-v4.1-flash-free",
                    "providerID": "opencode",
                    "variant": "low"
                  },
                  "time": {
                    "created": 1797033600019,
                    "completed": 1797033601961
                  },
                  "tokens": {
                    "input": 100,
                    "output": 20,
                    "reasoning": 0,
                    "cache": {
                      "read": 50,
                      "write": 0
                    }
                  },
                  "unused_nested": "should drop"
                }
              }
            ]
          },
          "session_part": {
            "ddl": "CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT NOT NULL, ordinal INTEGER NOT NULL, type TEXT NOT NULL, call_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (message_id, ordinal))",
            "rows": [
              {
                "message_id": "msg_1",
                "session_id": "ses_1",
                "ordinal": 0,
                "type": "tool",
                "call_id": "call_1",
                "time_created": 1797033600100,
                "time_updated": 1797033600200,
                "data": {
                  "type": "tool",
                  "name": "read",
                  "unused_part_field": [1, 2, 3]
                }
              }
            ]
          }
        }
      }
    },
    {
      "kind": "input",
      "offset_ms": 200,
      "channel": {
        "type": "hook",
        "event": "session_idle",
        "payload": {
          "hook_event_name": "session_idle",
          "session_id": "ses_1",
          "cwd": "/workspace/sample",
          "worktree_path": "/workspace/sample",
          "is_error": false
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "success",
      "history_effort": {
        "input": 100,
        "output": 20,
        "cache_write": 0,
        "cache_read": 50,
        "display_total": 170
      },
      "history_transcript_path": ".local/share/opencode/opencode.db",
      "history_stats": {
        "sessions": 1,
        "input": 100,
        "output": 20,
        "cache_write": 0,
        "cache_read": 50,
        "cache_hit_pct": 33,
        "usd_micros": 0,
        "tool_calls": 1,
        "tools": {
          "read": 1
        }
      }
    }
  ]
}
"#
}

fn synthetic_probe_prefix_and_json_sample() -> &'static str {
    r#"{
  "adapter": "antigravity",
  "version": "1.5.29",
  "scenario": "account_api_key",
  "provenance": "synthetic",
  "citation": "synthetic probe json and string prefix test",
  "clock_epoch": "2026-12-11T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "probe_response",
        "response": {
          "transport": "subprocess",
          "program": "agy",
          "args": ["-p", "/usage", "--output-format", "json"],
          "exit_code": 1,
          "stdout": "{\"conversation_id\":\"cid-unused\",\"status\":\"ERROR\",\"error\":\"not available with a Gemini API key plus unread tail text\",\"num_turns\":7,\"usage\":{\"input_tokens\":10}}\n",
          "stderr": "Error: unused stderr message.\n"
        }
      }
    },
    {
      "kind": "checkpoint",
      "offset_ms": 1000,
      "account_login": {
        "status": "logged_in",
        "panel_present": false,
        "panel_logged_in": false
      }
    }
  ]
}
"#
}

#[test]
fn minimizer_drops_unread_fields_steps_and_sqlite_tables() {
    let raw = synthetic_claude_sample();
    let trimmed = minimize_sample_json(raw).expect("minimizes claude sample");
    assert!(trimmed.len() < raw.len());
    let before = trace_sample(&parse_sample(raw).unwrap()).unwrap();
    assert!(
        before.unmet.is_empty(),
        "claude fixture unmet: {:?}",
        before.unmet
    );
    let after = trace_sample(&parse_sample(&trimmed).unwrap()).unwrap();
    assert_eq!(before, after);

    let doc: Value = serde_json::from_str(&trimmed).unwrap();
    assert!(
        !trimmed.contains("zeta_unused") && !trimmed.contains("nested_unused"),
        "unread hook fields must be dropped: {trimmed}"
    );
    assert!(
        !trimmed.contains("unused.json"),
        "unused file step must be dropped: {trimmed}"
    );
    assert_eq!(
        doc["steps"].as_array().unwrap().last().unwrap()["prompt"],
        "Ship the fix."
    );

    let sq_raw = synthetic_sqlite_sample();
    let sq_before = trace_sample(&parse_sample(sq_raw).unwrap()).unwrap();
    assert!(
        sq_before.unmet.is_empty(),
        "sqlite fixture unmet: {:?}",
        sq_before.unmet
    );
    let sq_trimmed = minimize_sample_json(sq_raw).expect("minimizes sqlite sample");
    assert!(sq_trimmed.len() < sq_raw.len());
    let sq_after = trace_sample(&parse_sample(&sq_trimmed).unwrap()).unwrap();
    assert_eq!(sq_before, sq_after);
    assert!(
        !sq_trimmed.contains("unused_table"),
        "unused sqlite table must be dropped: {sq_trimmed}"
    );
    assert!(
        !sq_trimmed.contains("\"title\""),
        "unused nullable sqlite column must be dropped: {sq_trimmed}"
    );
    assert!(
        !sq_trimmed.contains("unused_nested"),
        "unused nested sqlite json key must be dropped: {sq_trimmed}"
    );
    assert!(
        !sq_trimmed.contains("unused_part_field"),
        "unused nested sqlite array field must be dropped: {sq_trimmed}"
    );
}

#[test]
fn minimizer_keeps_asserted_values_exact_and_replaces_parse_required_fields_with_placeholders() {
    let raw = synthetic_sqlite_sample();
    let trimmed = minimize_sample_json(raw).expect("minimizes sqlite sample");
    let doc: Value = serde_json::from_str(&trimmed).unwrap();
    let session_row = &doc["steps"][1]["channel"]["tables"]["session_v2"]["rows"][0];
    assert_eq!(session_row["id"], "ses_1");
    assert_eq!(session_row["directory"], "/workspace/sample");
    assert_eq!(
        session_row["project_id"], "",
        "NOT NULL unused string column becomes empty placeholder"
    );
    assert_eq!(
        session_row["slug"], "",
        "NOT NULL unused string column becomes empty placeholder"
    );
    assert_eq!(
        session_row["version"], "",
        "NOT NULL unused string column becomes empty placeholder"
    );
    assert_eq!(
        session_row["time_created"], 0,
        "NOT NULL unused integer column becomes 0 placeholder"
    );
    assert!(trimmed.contains("\"read\""));
}

#[test]
fn minimizer_minimizes_embedded_json_and_cuts_strings_to_shortest_prefix() {
    let raw = synthetic_probe_prefix_and_json_sample();
    let trimmed = minimize_sample_json(raw).expect("minimizes probe sample");
    let before = trace_sample(&parse_sample(raw).unwrap()).unwrap();
    assert!(
        before.unmet.is_empty(),
        "probe fixture unmet: {:?}",
        before.unmet
    );
    let after = trace_sample(&parse_sample(&trimmed).unwrap()).unwrap();
    assert_eq!(before, after);
    assert!(
        !trimmed.contains("cid-unused") && !trimmed.contains("num_turns"),
        "unused embedded JSON keys in probe stdout must drop: {trimmed}"
    );
    assert!(
        !trimmed.contains("plus unread tail text"),
        "unread string tail inside embedded JSON must shrink: {trimmed}"
    );
    let doc: Value = serde_json::from_str(&trimmed).unwrap();
    let stdout = doc["steps"][0]["channel"]["response"]["stdout"]
        .as_str()
        .unwrap();
    let stderr = doc["steps"][0]["channel"]["response"]["stderr"]
        .as_str()
        .unwrap();
    let stdout_json: Value = serde_json::from_str(stdout).unwrap();
    assert_eq!(
        stdout_json["error"], "not available with a Gemini API key",
        "string tail must shrink to the exact shortest prefix that keeps the trace"
    );
    assert!(
        stdout.len() < 120 && stderr.is_empty(),
        "redundant stderr cleared and stdout JSON shrunk: stdout={stdout:?} stderr={stderr:?}"
    );
    assert_eq!(
        check_sample_json(&trimmed).unwrap(),
        None,
        "minimized probe sample must pass check"
    );
}

#[test]
fn minimizer_is_idempotent_deterministic_and_preserves_key_order_and_formatting() {
    let raw = synthetic_claude_sample();
    assert!(
        check_sample_json(raw).unwrap().is_some(),
        "untrimmed sample must report a first drop"
    );

    let first = minimize_sample_json(raw).expect("first minimize");
    let second = minimize_sample_json(&first).expect("second minimize");
    let repeat = minimize_sample_json(raw).expect("repeat minimize");

    assert_eq!(first, second, "second run must change nothing");
    assert_eq!(first, repeat, "two runs must produce identical bytes");
    assert_eq!(
        check_sample_json(&first).unwrap(),
        None,
        "check must pass on minimized sample"
    );
    assert!(first.ends_with('\n'));
    assert!(first.starts_with("{\n  \"adapter\": "));

    let adapter_pos = first.find("\"adapter\"").unwrap();
    let version_pos = first.find("\"version\"").unwrap();
    let scenario_pos = first.find("\"scenario\"").unwrap();
    let workspace_pos = first.find("\"workspace\"").unwrap();
    assert!(
        adapter_pos < version_pos && version_pos < scenario_pos && scenario_pos < workspace_pos,
        "metadata key order must stay preserved (not alphabetized)"
    );
}

#[test]
fn minimizer_respects_antigravity_initial_num_steps_validation_rule() {
    let raw = r#"{
  "adapter": "antigravity",
  "version": "1.5.29",
  "scenario": "turn_starts",
  "provenance": "captured",
  "citation": "synthetic captured agy test",
  "clock_epoch": "2026-10-09T12:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "transcript",
        "path": "conversations/s1.jsonl",
        "rows": [
          {
            "step_index": 0,
            "unused_transcript_blob": "drop this long unused blob"
          }
        ]
      }
    },
    {
      "kind": "input",
      "offset_ms": 100,
      "channel": {
        "type": "hook",
        "event": "PreInvocation",
        "payload": {
          "conversationId": "00000000-0000-4000-8000-000000000304",
          "workspacePaths": ["/workspace/sample"],
          "modelName": "gemini-4-neon-high",
          "lastUserInput": "Run smoke check.",
          "hookEventName": "PreInvocation",
          "cwd": "/workspace/sample",
          "transcriptPath": "{{provider_home}}/conversations/s1.jsonl",
          "invocationNum": 0,
          "initialNumSteps": 1,
          "unused_hook_key": "remove me"
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running"
    }
  ]
}
"#;
    let before = trace_sample(&parse_sample(raw).unwrap()).unwrap();
    assert!(
        before.unmet.is_empty(),
        "antigravity fixture unmet: {:?}",
        before.unmet
    );
    let trimmed = minimize_sample_json(raw).expect("minimizes antigravity sample");
    let parsed = parse_sample(&trimmed).expect("minimized antigravity sample still validates");
    assert_eq!(before, trace_sample(&parsed).unwrap());
    assert!(!trimmed.contains("unused_transcript_blob"));
    assert!(!trimmed.contains("unused_hook_key"));
    assert!(trimmed.contains("\"initialNumSteps\": 1"));
    assert!(trimmed.contains("\"step_index\": 0"));
}

#[test]
fn parse_trim_env_handles_defaults_modes_selectors_and_errors() {
    assert_eq!(parse_trim_env(None).unwrap(), (TrimMode::Check, None));
    assert_eq!(parse_trim_env(Some("")).unwrap(), (TrimMode::Check, None));
    assert_eq!(
        parse_trim_env(Some("trim")).unwrap(),
        (TrimMode::Trim, None)
    );
    assert_eq!(
        parse_trim_env(Some("check")).unwrap(),
        (TrimMode::Check, None)
    );
    assert_eq!(
        parse_trim_env(Some("dry-run")).unwrap(),
        (TrimMode::DryRun, None)
    );
    assert_eq!(
        parse_trim_env(Some("trim:claude")).unwrap(),
        (TrimMode::Trim, Some("claude".to_owned()))
    );
    assert_eq!(
        parse_trim_env(Some("check:antigravity/1.5.29")).unwrap(),
        (TrimMode::Check, Some("antigravity/1.5.29".to_owned()))
    );
    assert_eq!(
        parse_trim_env(Some("dry-run:claude")).unwrap(),
        (TrimMode::DryRun, Some("claude".to_owned()))
    );
    assert_eq!(
        parse_trim_env(Some("dry-run:antigravity/1.5.29")).unwrap(),
        (TrimMode::DryRun, Some("antigravity/1.5.29".to_owned()))
    );
    assert!(parse_trim_env(Some("trim:")).is_err());
    assert!(parse_trim_env(Some("dry-run:")).is_err());
    assert!(parse_trim_env(Some("bogus")).is_err());
}

#[test]
fn minimizer_writes_and_verifies_trim_stamp() {
    let raw = r#"{
  "adapter": "claude",
  "version": "2.1.345",
  "scenario": "turn_starts",
  "provenance": "synthetic",
  "citation": "synthetic test fixture",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "hook",
        "event": "UserPromptSubmit",
        "payload": {
          "session_id": "00000000-0000-4000-8000-000000000501",
          "cwd": "/workspace/sample",
          "unused_field": "drop me"
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running"
    }
  ]
}
"#;
    assert!(verify_trim_stamp(raw).is_err());

    let trimmed = minimize_sample_json(raw).expect("minimizes and stamps sample");
    let parsed = parse_sample(&trimmed).expect("stamped sample parses");
    let stamp = parsed
        .trim_stamp
        .as_deref()
        .expect("minimizer writes trim_stamp");
    assert_eq!(stamp.len(), crate::agents::samples::TRIM_STAMP_LEN);
    verify_trim_stamp(&trimmed).expect("freshly stamped sample verifies");
    assert_eq!(check_sample_json(&trimmed).unwrap(), None);

    let second = minimize_sample_json(&trimmed).expect("second minimize is idempotent");
    assert_eq!(trimmed, second);

    let edited_content = trimmed.replace("synthetic test fixture", "hand-edited citation");
    assert!(verify_trim_stamp(&edited_content).is_err());
    assert!(check_sample_json(&edited_content).unwrap().is_some());

    let edited_stamp = trimmed.replace(stamp, "0000000000000000");
    assert!(verify_trim_stamp(&edited_stamp).is_err());
    assert!(check_sample_json(&edited_stamp).unwrap().is_some());

    let without_stamp = trimmed
        .lines()
        .filter(|line| !line.contains("\"trim_stamp\""))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert!(verify_trim_stamp(&without_stamp).is_err());
    assert!(check_sample_json(&without_stamp).unwrap().is_some());
}

#[test]
fn minimizer_preserves_step_read_only_by_catalog_witness() {
    let raw = r#"{
  "adapter": "claude",
  "version": "2.1.345",
  "scenario": "pre_tool_progress",
  "provenance": "synthetic",
  "citation": "synthetic witness-only step test",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "file",
        "root": "home",
        "path": "unused.txt",
        "content": "unread payload text"
      }
    },
    {
      "kind": "input",
      "offset_ms": 1000,
      "channel": {
        "type": "hook",
        "event": "UserPromptSubmit",
        "payload": {
          "session_id": "00000000-0000-4000-8000-000000000601",
          "cwd": "/workspace/sample",
          "unused_field": "drop me"
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running",
      "last_activity_offset_ms": 1000
    }
  ]
}
"#;
    let full_trace = trace_sample(&parse_sample(raw).unwrap()).unwrap();
    assert!(
        full_trace.unmet.is_empty(),
        "witness fixture unmet: {:?}",
        full_trace.unmet
    );
    let pre_tool_witness = full_trace
        .witnesses
        .iter()
        .find(|witness| witness.element_id == "state.pre_tool_activity")
        .expect("pre_tool_progress evaluates state.pre_tool_activity witness");
    assert_eq!(pre_tool_witness.matched, vec![true, true]);

    let mut dropped_doc: Value = serde_json::from_str(raw).unwrap();
    dropped_doc["steps"].as_array_mut().unwrap().remove(0);
    let dropped_raw = serde_json::to_string_pretty(&dropped_doc).unwrap();
    let dropped_trace = trace_sample(&parse_sample(&dropped_raw).unwrap()).unwrap();
    assert_eq!(dropped_trace.inputs, full_trace.inputs);
    assert_eq!(dropped_trace.checkpoints, full_trace.checkpoints);
    assert_eq!(dropped_trace.unmet, full_trace.unmet);
    let dropped_witness = dropped_trace
        .witnesses
        .iter()
        .find(|witness| witness.element_id == "state.pre_tool_activity")
        .expect("state.pre_tool_activity witness present without step 0");
    assert_eq!(dropped_witness.matched, vec![true, false]);

    let trimmed = minimize_sample_json(raw).expect("minimizes pre_tool_progress fixture");
    let trimmed_trace = trace_sample(&parse_sample(&trimmed).unwrap()).unwrap();
    assert_eq!(trimmed_trace, full_trace);
    let trimmed_doc: Value = serde_json::from_str(&trimmed).unwrap();
    let trimmed_steps = trimmed_doc["steps"].as_array().unwrap();
    assert_eq!(trimmed_steps.len(), 3);
    assert_eq!(trimmed_steps[0]["channel"]["type"], "file");
    assert_eq!(trimmed_steps[0]["channel"]["content"], "");
    assert!(!trimmed.contains("unused_field"));

    let without_witness_scenario = raw.replace("\"pre_tool_progress\"", "\"turn_starts\"");
    let trimmed_without_witness =
        minimize_sample_json(&without_witness_scenario).expect("minimizes turn_starts fixture");
    let without_witness_doc: Value = serde_json::from_str(&trimmed_without_witness).unwrap();
    assert_eq!(without_witness_doc["steps"].as_array().unwrap().len(), 2);
    assert!(!trimmed_without_witness.contains("unused.txt"));
}

#[test]
fn minimizer_keeps_reader_order_type_time_and_join_keys_while_dropping_unused_rows_and_prose() {
    let raw = r#"{
  "adapter": "claude",
  "version": "2.1.345",
  "scenario": "turn_starts",
  "provenance": "synthetic",
  "citation": "synthetic keep-table test",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "transcript",
        "path": "projects/sample/s1.jsonl",
        "rows": [
          {
            "type": "progress",
            "timestamp": "2026-12-12T00:00:00.000Z",
            "unused_row_only": "entire unused row may drop"
          },
          {
            "type": "assistant",
            "timestamp": "2026-12-12T00:00:00.500Z",
            "requestId": "req_exact_keep",
            "isSidechain": false,
            "cwd": "/workspace/elsewhere",
            "unused_extra": "drop me",
            "message": {
              "id": "msg_exact_keep",
              "model": "claude-unknown-test",
              "content": [
                {
                  "type": "tool_use",
                  "tool_use_id": "toolu_keep",
                  "name": "Bash",
                  "text": "Long unasserted prose shrinks to one non-whitespace char"
                }
              ],
              "usage": {
                "input_tokens": 120,
                "output_tokens": 30,
                "service_tier": "drop_me"
              }
            }
          }
        ]
      }
    },
    {
      "kind": "input",
      "offset_ms": 100,
      "channel": {
        "type": "hook",
        "event": "UserPromptSubmit",
        "payload": {
          "session_id": "01a14099-c659-78d2-bf18-e77de8ed4309",
          "transcript_path": "{{provider_home}}/projects/sample/s1.jsonl",
          "cwd": "/workspace/sample",
          "hook_event_name": "UserPromptSubmit",
          "prompt": "Run checks",
          "tool_input": { "command": "drop unread tool input body" },
          "last_assistant_message": "Long final prose text",
          "unread_hook_key": "drop me"
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running",
      "history_models": {
        "claude-unknown-test": {
          "tokens": 150,
          "usd_micros": 0,
          "tool_calls": 1,
          "tools": {
            "Bash": 1
          }
        }
      }
    }
  ]
}
"#;
    let trimmed = minimize_sample_json(raw).expect("minimizes keep-table fixture");
    assert_eq!(check_sample_json(&trimmed).unwrap(), None);
    let doc: Value = serde_json::from_str(&trimmed).unwrap();
    let rows = doc["steps"][0]["channel"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "unused transcript row still drops");
    let row = &rows[0];
    assert_eq!(row["type"], "assistant");
    assert_eq!(row["timestamp"], "2026-12-12T00:00:00.500Z");
    assert_eq!(row["requestId"], "req_exact_keep");
    assert_eq!(row["isSidechain"], false);
    assert_eq!(row["cwd"], "/workspace/elsewhere");
    assert!(row.get("unused_extra").is_none());
    assert_eq!(row["message"]["id"], "msg_exact_keep");
    assert_eq!(row["message"]["model"], "claude-unknown-test");
    assert_eq!(row["message"]["content"][0]["type"], "tool_use");
    assert_eq!(row["message"]["content"][0]["tool_use_id"], "toolu_keep");
    assert_eq!(row["message"]["content"][0]["name"], "Bash");
    assert_eq!(row["message"]["content"][0]["text"], "L");
    assert_eq!(row["message"]["usage"]["input_tokens"], 120);
    assert_eq!(row["message"]["usage"]["output_tokens"], 30);
    assert!(row["message"]["usage"].get("service_tier").is_none());

    let hook = &doc["steps"][1]["channel"]["payload"];
    assert_eq!(hook["tool_input"], serde_json::json!({}));
    assert_eq!(hook["last_assistant_message"], "L");
    assert!(hook.get("unread_hook_key").is_none());
    for rule in KEEP_RULES {
        match rule.policy {
            KeepPolicy::Exact => {}
            KeepPolicy::KeepKey(reader)
            | KeepPolicy::KeepKeyNonEmpty(reader)
            | KeepPolicy::KeepDelimitedPrefix { reader, .. } => {
                assert!(
                    reader.contains("::"),
                    "non-exact keep rule {:?} must cite a symbol anchor, got `{reader}`",
                    rule.path
                );
            }
        }
    }
}

#[test]
fn minimizer_empties_unused_sqlite_tables_deletes_interior_yaml_lines_and_checks_canonical_json() {
    let empty_sqlite_raw = r#"{
  "adapter": "opencode",
  "version": "2.5.1",
  "scenario": "pre_tool_progress",
  "provenance": "synthetic",
  "citation": "synthetic empty sqlite tables test",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "hook",
        "event": "chat_message",
        "payload": {
          "hook_event_name": "chat_message",
          "session_id": "ses_empty_1",
          "cwd": "/workspace/sample",
          "worktree_path": "/workspace/sample",
          "prompt": "Hi"
        }
      }
    },
    {
      "kind": "input",
      "offset_ms": 1000,
      "channel": {
        "type": "sqlite",
        "root": "home",
        "path": ".local/share/opencode/opencode.db",
        "tables": {
          "account": {
            "ddl": "CREATE TABLE account (id TEXT PRIMARY KEY)",
            "rows": []
          }
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running",
      "last_activity_offset_ms": 0
    }
  ]
}
"#;
    let sqlite_trimmed =
        minimize_sample_json(empty_sqlite_raw).expect("minimizes unused sqlite table");
    assert_eq!(check_sample_json(&sqlite_trimmed).unwrap(), None);
    let sqlite_doc: Value = serde_json::from_str(&sqlite_trimmed).unwrap();
    assert_eq!(
        sqlite_doc["steps"][1]["channel"]["tables"],
        serde_json::json!({}),
        "unused sqlite tables must empty to {{}}"
    );

    let yaml_raw = r#"{
  "adapter": "deepseek",
  "version": "0.20.2",
  "scenario": "signed_out",
  "provenance": "synthetic",
  "citation": "synthetic multiline interior line deletion test",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "file",
        "root": "provider_home",
        "path": ".credentials.yaml",
        "content": "version: 1\nrecords:\n  deepseek-account-platform/device:\n    kind: grant\n    payload:\n      id: 00000000-0000-4000-8000-000000000009\n  deepseek-account-platform/default:\n    kind: grant\n    payload:\n      version: 1\n      token: <REDACTED_DEEPSEEK_GRANT_TOKEN>\n      issuer: https://platform.deepseek.com\n"
      }
    },
    {
      "kind": "checkpoint",
      "card_present": false
    }
  ]
}
"#;
    let yaml_trimmed = minimize_sample_json(yaml_raw).expect("minimizes multiline yaml");
    assert_eq!(check_sample_json(&yaml_trimmed).unwrap(), None);
    assert!(
        !yaml_trimmed.contains("deepseek-account-platform/device"),
        "unread interior YAML block must be deleted: {yaml_trimmed}"
    );
    assert!(
        yaml_trimmed.contains("deepseek-account-platform/default")
            && yaml_trimmed.contains("<REDACTED_DEEPSEEK_GRANT_TOKEN>"),
        "read default grant must remain: {yaml_trimmed}"
    );

    let reformatted = yaml_trimmed.replace("  \"adapter\":", "   \"adapter\":");
    assert!(
        verify_trim_stamp(&reformatted).is_err(),
        "whitespace-only reformatting must fail verify_trim_stamp"
    );
    assert!(
        check_sample_json(&reformatted).unwrap().is_some(),
        "whitespace-only reformatting must fail check_sample_json"
    );

    let dup_key = sqlite_trimmed.replace(
        "\"hook_event_name\": \"chat_message\",",
        "\"hook_event_name\": \"ignored\", \"hook_event_name\": \"chat_message\",",
    );
    assert!(
        verify_trim_stamp(&dup_key).is_err(),
        "duplicate JSON keys inside payload must fail verify_trim_stamp"
    );
    assert!(
        check_sample_json(&dup_key).unwrap().is_some(),
        "duplicate JSON keys inside payload must fail check_sample_json"
    );
}

#[test]
fn minimizer_dry_run_lists_fixpoint_deletions_ranges_and_replacements() {
    let raw = r#"{
  "adapter": "opencode",
  "version": "2.5.1",
  "scenario": "turn_starts",
  "provenance": "synthetic",
  "citation": "synthetic dry-run fixpoint and range fixture",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "file",
        "path": "unused_ref.jsonl",
        "content": "unused file body"
      }
    },
    {
      "kind": "input",
      "offset_ms": 100,
      "channel": {
        "type": "hook",
        "event": "chat_message",
        "payload": {
          "hook_event_name": "chat_message",
          "session_id": "ses_dry_1",
          "cwd": "/workspace/sample",
          "worktree_path": "/workspace/sample",
          "prompt": "Run tests",
          "transcript_path": "{{provider_home}}/unused_ref.jsonl",
          "alpha_unused": "drop 1",
          "beta_unused": "drop 2",
          "gamma_unused": "drop 3",
          "delta_unused": "drop 4"
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running",
      "prompt": "Run tests"
    }
  ]
}
"#;
    let mut without_step0: Value = serde_json::from_str(raw).unwrap();
    without_step0["steps"].as_array_mut().unwrap().remove(0);
    let without_step0_raw = serde_json::to_string_pretty(&without_step0).unwrap();
    assert!(
        parse_sample(&without_step0_raw).is_err(),
        "steps[0] must stay blocked until pass 1 deletes transcript_path"
    );

    let first_check = check_sample_json(raw)
        .expect("check succeeds")
        .expect("non-minimal fixture must report a first drop");
    assert!(
        !first_check.contains("drop input step"),
        "check mode stops at the first pass drop and cannot drop steps[0] yet: {first_check}"
    );

    let report = dry_run_sample_json(raw).expect("dry-run succeeds");

    let rendered: Vec<String> = report.changes.iter().map(ToString::to_string).collect();
    for expected_delete in [
        "delete steps[1].channel.payload.transcript_path",
        "delete steps[1].channel.payload.alpha_unused",
        "delete steps[1].channel.payload.beta_unused",
        "delete steps[1].channel.payload.gamma_unused",
        "delete steps[1].channel.payload.delta_unused",
        "delete steps[0]",
    ] {
        assert!(
            rendered.iter().any(|line| line == expected_delete),
            "missing `{expected_delete}` in {rendered:?}"
        );
    }
    for line in &rendered {
        assert!(
            !line.contains("keys from") && !line.contains("..="),
            "dry-run must name every deleted key individually: {line}"
        );
    }
    assert!(
        rendered
            .iter()
            .any(|line| line.starts_with("replace steps[0].channel.content:")),
        "expected value replacement marked apart from deletions in {rendered:?}"
    );

    let trimmed = minimize_sample_json(raw).expect("minimizes fixture");
    assert_eq!(report.before_bytes, raw.len());
    assert_eq!(report.after_bytes, trimmed.len());
    let minimal_report = dry_run_sample_json(&trimmed).expect("dry-run on minimal succeeds");
    assert!(
        minimal_report.changes.is_empty(),
        "minimal sample must report no changes: {:?}",
        minimal_report.changes
    );
    assert_eq!(minimal_report.before_bytes, minimal_report.after_bytes);

    let stale_stamp = trimmed.replace(
        "synthetic dry-run fixpoint and range fixture",
        "hand-edited citation",
    );
    let stamp_report = dry_run_sample_json(&stale_stamp).expect("dry-run on stale stamp succeeds");
    assert_eq!(stamp_report.changes.len(), 1, "{:?}", stamp_report.changes);
    assert!(
        matches!(&stamp_report.changes[0], DryRunChange::Format(msg) if msg.contains("trim_stamp")),
        "{:?}",
        stamp_report.changes
    );

    let claude_report = dry_run_sample_json(synthetic_claude_sample()).expect("dry-run claude");
    let claude_lines: Vec<String> = claude_report
        .changes
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        claude_lines.iter().any(|line| line == "delete steps[0]"),
        "{claude_lines:?}"
    );
    let row_deletes: Vec<&str> = claude_lines
        .iter()
        .map(String::as_str)
        .filter(|line| line.starts_with("delete steps[0].channel.rows["))
        .collect();
    assert_eq!(
        row_deletes,
        [
            "delete steps[0].channel.rows[1]",
            "delete steps[0].channel.rows[0]"
        ],
        "{claude_lines:?}"
    );
    assert!(
        claude_lines
            .iter()
            .any(|line| line == "delete steps[1].channel.payload.zeta_unused"),
        "{claude_lines:?}"
    );
    assert!(
        claude_lines
            .iter()
            .any(|line| line == "delete steps[1].channel.payload.nested_unused"),
        "{claude_lines:?}"
    );

    let probe_report =
        dry_run_sample_json(synthetic_probe_prefix_and_json_sample()).expect("dry-run probe");
    let probe_lines: Vec<String> = probe_report
        .changes
        .iter()
        .map(ToString::to_string)
        .collect();
    for expected in [
        "delete steps[0].channel.response.stdout.conversation_id",
        "delete steps[0].channel.response.stdout.num_turns",
        "delete steps[0].channel.response.stdout.usage",
        "replace steps[0].channel.response.stdout.error: shorten to 35 bytes",
        "replace steps[0].channel.response.stderr: \"\"",
    ] {
        assert!(
            probe_lines.iter().any(|line| line == expected),
            "missing `{expected}` in {probe_lines:?}"
        );
    }
    let error_shortens = probe_lines
        .iter()
        .filter(|line| line.starts_with("replace steps[0].channel.response.stdout.error: shorten"))
        .count();
    assert_eq!(
        error_shortens, 1,
        "binary search shortening should coalesce to one line: {probe_lines:?}"
    );

    let minimal_output = format_dry_run_lines(&[], 2, 1000, 1000, 1.25, 2);
    assert_eq!(
        minimal_output,
        vec!["sample-trim --dry-run: 2/2 minimal in 1.25s (2 workers)"]
    );

    let changed_output = format_dry_run_lines(
        &[("opencode/2.5.1/turn_starts.json".to_owned(), report)],
        2,
        2000,
        1500,
        1.5,
        2,
    );
    assert!(
        changed_output
            .first()
            .is_some_and(|line| line.starts_with("opencode/2.5.1/turn_starts.json (")),
        "{changed_output:?}"
    );
    assert!(
        changed_output
            .iter()
            .any(|line| line == "  delete steps[0]"),
        "{changed_output:?}"
    );
    assert!(
        changed_output
            .iter()
            .any(|line| line.starts_with("note: array indices reflect positions at the time")),
        "{changed_output:?}"
    );
    assert!(
        changed_output.last().is_some_and(|line| {
            line.starts_with("sample-trim --dry-run: 1 of 2 sample(s) would change")
        }),
        "{changed_output:?}"
    );
}

#[test]
fn minimizer_dry_run_lists_one_batch_of_step_deletions_from_the_highest_index_down() {
    let raw = r#"{
  "adapter": "opencode",
  "version": "2.5.1",
  "scenario": "turn_starts",
  "provenance": "synthetic",
  "citation": "synthetic dry-run batch order fixture",
  "clock_epoch": "2026-12-12T00:00:00Z",
  "workspace": "/workspace/sample",
  "steps": [
    {
      "kind": "input",
      "offset_ms": 0,
      "channel": {
        "type": "file",
        "path": "unused_a.jsonl",
        "content": "a"
      }
    },
    {
      "kind": "input",
      "offset_ms": 50,
      "channel": {
        "type": "file",
        "path": "unused_b.jsonl",
        "content": "b"
      }
    },
    {
      "kind": "input",
      "offset_ms": 100,
      "channel": {
        "type": "hook",
        "event": "chat_message",
        "payload": {
          "hook_event_name": "chat_message",
          "session_id": "ses_dry_2",
          "cwd": "/workspace/sample",
          "worktree_path": "/workspace/sample",
          "prompt": "Run tests"
        }
      }
    },
    {
      "kind": "checkpoint",
      "status": "running",
      "prompt": "Run tests"
    }
  ]
}
"#;
    let report = dry_run_sample_json(raw).expect("dry-run succeeds");
    let rendered: Vec<String> = report.changes.iter().map(ToString::to_string).collect();
    let step_deletes: Vec<&str> = rendered
        .iter()
        .map(String::as_str)
        .filter(|line| {
            line.starts_with("delete steps[") && line.ends_with(']') && !line.contains('.')
        })
        .collect();
    assert_eq!(
        step_deletes,
        ["delete steps[1]", "delete steps[0]"],
        "{rendered:?}"
    );
}
