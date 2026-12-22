use std::borrow::Cow;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SanitizedPrompt(String);

impl SanitizedPrompt {
    pub fn new(raw: Option<&str>) -> Option<Self> {
        sanitize_user_prompt(raw).map(Self)
    }
}

impl std::ops::Deref for SanitizedPrompt {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub(super) fn optional_payload_string(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|key| payload.get(*key).and_then(Value::as_str))
        .find(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn queued_post_tool_use(
    event_name: &str,
    payload: &Value,
    keep: fn(&str, &Value) -> Option<Value>,
) -> Option<Value> {
    if event_name != "PostToolUse" {
        return None;
    }
    let fields = payload.as_object()?;
    let tool_name = fields.get("tool_name")?.as_str()?;
    let response = fields
        .get("tool_response")
        .filter(|value| !value.is_null())?;
    let kept = keep(tool_name, response).filter(|kept| kept != response)?;
    let mut queued: Map<String, Value> = fields
        .iter()
        .filter(|(key, _)| *key != "tool_response")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    queued.insert("tool_response".to_owned(), kept);
    Some(Value::Object(queued))
}

pub(super) fn keep_read_tool_response(
    tool_name: Option<&str>,
    response: &mut Option<Value>,
    keep: fn(&str, &Value) -> Option<Value>,
) {
    if let (Some(tool_name), Some(response)) = (tool_name, response.as_mut())
        && let Some(kept) = keep(tool_name, response)
    {
        *response = kept;
    }
}

pub(super) fn decode_or_default<T: DeserializeOwned + Default>(payload: &Value) -> T {
    T::deserialize(payload).unwrap_or_default()
}

pub(crate) fn non_empty_trimmed(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub(super) fn stop_payload_errored(payload: &Value) -> bool {
    payload
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || value_is_error(payload.get("error"))
        || matches!(
            payload.get("status").and_then(Value::as_str),
            Some("error" | "failed" | "failure")
        )
        || matches!(
            payload.get("subtype").and_then(Value::as_str),
            Some("error" | "error_during_execution" | "error_max_turns")
        )
}

pub(super) fn value_is_error(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(value)) => !value.trim().is_empty(),
        Some(Value::Bool(false)) => false,
        Some(Value::Array(values)) => !values.is_empty(),
        Some(Value::Object(values)) => !values.is_empty(),
        Some(_) => true,
    }
}

pub(super) const CONTROL_TAG_PREFIXES: &[&str] = &[
    "<task-notification>",
    "<system-reminder>",
    "<system_reminder>",
    "<previous-attempt-failure>",
    "<command-message>",
    "<command-name>",
    "<local-command-stdout>",
    "<skill name=",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RimzBlock {
    SystemReminder,
    PreviousAttemptFailure,
}

impl RimzBlock {
    const ALL: [Self; 2] = [Self::SystemReminder, Self::PreviousAttemptFailure];

    pub fn tag(self) -> &'static str {
        match self {
            Self::SystemReminder => "system_reminder",
            Self::PreviousAttemptFailure => "previous-attempt-failure",
        }
    }
}

pub(crate) fn wrap_rimz_block(block: RimzBlock, body: &str) -> String {
    let tag = block.tag();
    format!("<{tag}>\n{body}\n</{tag}>")
}

pub fn peel_rimz_blocks(text: &str) -> String {
    let tags = RimzBlock::ALL.map(|block| {
        let tag = block.tag();
        (format!("<{tag}>"), format!("</{tag}>"))
    });
    let mut stack = Vec::new();
    let mut pieces = Vec::new();
    let mut kept_start = 0;
    let mut cursor = 0;
    while let Some((offset, block, closing, len)) = tags
        .iter()
        .enumerate()
        .flat_map(|(block, (open, close))| {
            [(false, open), (true, close)]
                .into_iter()
                .filter_map(move |(closing, tag)| {
                    text[cursor..]
                        .find(tag)
                        .map(|offset| (offset, block, closing, tag.len()))
                })
        })
        .min_by_key(|token| token.0)
    {
        let start = cursor + offset;
        cursor = start + len;
        if closing {
            if stack.pop() != Some(block) {
                return text.trim().to_owned();
            }
            if stack.is_empty() {
                kept_start = cursor;
            }
        } else {
            if stack.is_empty() {
                pieces.push(text[kept_start..start].trim());
            }
            stack.push(block);
        }
    }
    if !stack.is_empty() {
        return text.trim().to_owned();
    }
    pieces.push(text[kept_start..].trim());
    pieces
        .into_iter()
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

const TASK_NOTIFICATION_OPEN: &str = "<task-notification>";
const TASK_NOTIFICATION_CLOSE: &str = "</task-notification>";

pub(crate) fn is_task_notification_turn(payload: &Value) -> bool {
    payload
        .get("prompt")
        .and_then(Value::as_str)
        .is_some_and(|prompt| prompt.trim_start().starts_with(TASK_NOTIFICATION_OPEN))
}

pub(in crate::agents) fn finished_task_notification_ids(prompt: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = prompt.trim_start();
    while let Some(after_open) = rest.strip_prefix(TASK_NOTIFICATION_OPEN) {
        let (block, tail) = after_open
            .split_once(TASK_NOTIFICATION_CLOSE)
            .unwrap_or((after_open, ""));
        if let (Some(id), Some(status)) = (tag_text(block, "task-id"), tag_text(block, "status"))
            && status != "running"
        {
            ids.push(id.to_owned());
        }
        rest = tail.trim_start();
    }
    ids
}

fn tag_text<'a>(body: &'a str, tag: &str) -> Option<&'a str> {
    let (_, after_open) = body.split_once(&format!("<{tag}>"))?;
    let (text, _) = after_open.split_once(&format!("</{tag}>"))?;
    Some(text.trim()).filter(|text| !text.is_empty())
}

const USER_QUERY_OPEN: &str = "<user_query>";
const USER_QUERY_CLOSE: &str = "</user_query>";

fn unwrap_user_query(trimmed: &str) -> &str {
    let Some(rest) = trimmed.strip_prefix(USER_QUERY_OPEN) else {
        return trimmed;
    };
    let Some((inner, _)) = rest.split_once(USER_QUERY_CLOSE) else {
        return trimmed;
    };
    inner.trim()
}

const PASTE_OPEN_PREFIX: &str = "<pasted_content id=\"";
const PASTE_CLOSE_PREFIX: &str = "</pasted_content id=\"";
const PASTE_TAG_SUFFIX: &str = "\">";

fn paste_tag_id<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let id = line
        .trim()
        .strip_prefix(prefix)?
        .strip_suffix(PASTE_TAG_SUFFIX)?;
    (!id.is_empty() && !id.contains('"')).then_some(id)
}

fn unwrap_paste_envelopes(text: &str) -> Cow<'_, str> {
    let lines = text.split_inclusive('\n').collect::<Vec<_>>();
    let mut dropped = vec![false; lines.len()];
    let mut unwrapped = false;
    for open in 0..lines.len() {
        let Some(id) = paste_tag_id(lines[open], PASTE_OPEN_PREFIX) else {
            continue;
        };
        let close = (open + 1..lines.len()).find(|&line| {
            !dropped[line] && paste_tag_id(lines[line], PASTE_CLOSE_PREFIX) == Some(id)
        });
        if let Some(close) = close {
            dropped[open] = true;
            dropped[close] = true;
            unwrapped = true;
        }
    }
    if !unwrapped {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        lines
            .into_iter()
            .zip(dropped)
            .filter_map(|(line, dropped)| (!dropped).then_some(line))
            .collect(),
    )
}

pub(crate) fn sanitize_user_prompt(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|value| !value.is_empty())?;
    let unwrapped = unwrap_paste_envelopes(unwrap_user_query(trimmed));
    let cleaned = peel_rimz_blocks(&unwrapped);
    if cleaned.is_empty() {
        return None;
    }
    if CONTROL_TAG_PREFIXES.iter().any(|tag| cleaned.contains(tag)) {
        return None;
    }
    Some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_payload_string_reads_past_an_empty_earlier_key() {
        let payload = serde_json::json!({"worktree_path": "", "cwd": "/x", "blank": ""});
        assert_eq!(
            optional_payload_string(&payload, &["worktree_path", "cwd"]).as_deref(),
            Some("/x")
        );
        assert_eq!(
            optional_payload_string(&payload, &["worktree_path", "blank"]),
            None
        );
    }

    #[test]
    fn subagent_fallback_reminder_preserves_the_brief() {
        let brief = "review this change";
        let submitted = format!(
            "{brief}\n\n{}",
            crate::harness::launch_reminders::subagent_reminder()
        );
        assert_ne!(brief.trim(), submitted);
        assert_eq!(
            sanitize_user_prompt(Some(&submitted)),
            Some(brief.to_owned())
        );
        assert_eq!(peel_rimz_blocks(&submitted), brief);
    }

    #[test]
    fn an_empty_error_field_leaves_a_stop_clean() {
        for (error, errored) in [
            (serde_json::json!(null), false),
            (serde_json::json!(false), false),
            (serde_json::json!(" "), false),
            (serde_json::json!({}), false),
            (serde_json::json!([]), false),
            (serde_json::json!(true), true),
            (serde_json::json!("overloaded"), true),
            (serde_json::json!({"type": "api_error"}), true),
        ] {
            assert_eq!(
                stop_payload_errored(&serde_json::json!({ "error": error })),
                errored,
                "{error}"
            );
        }
    }

    #[test]
    fn rimz_blocks_round_trip_and_preserve_authored_text() {
        for block in RimzBlock::ALL {
            let wrapped = wrap_rimz_block(block, "harness words");
            assert_eq!(peel_rimz_blocks(&wrapped), "");
            assert_eq!(sanitize_user_prompt(Some(&wrapped)), None);
            for text in [format!("brief\n\n{wrapped}"), format!("{wrapped}\n\nbrief")] {
                assert_eq!(peel_rimz_blocks(&text), "brief");
                assert_eq!(sanitize_user_prompt(Some(&text)), Some("brief".to_owned()));
            }
            assert_eq!(
                sanitize_user_prompt(Some(&format!("brief <{}>body", block.tag()))),
                None
            );
            assert!(CONTROL_TAG_PREFIXES.contains(&format!("<{}>", block.tag()).as_str()));
            for malformed in [
                format!("  brief <{}>body", block.tag()),
                format!("brief </{}>\n", block.tag()),
            ] {
                assert_eq!(peel_rimz_blocks(&malformed), malformed.trim());
            }
        }
        let reminder = wrap_rimz_block(RimzBlock::SystemReminder, "reminder");
        let failure = wrap_rimz_block(RimzBlock::PreviousAttemptFailure, &reminder);
        assert_eq!(
            peel_rimz_blocks(&format!("before\n\n{failure}\n\n{reminder}\n\nafter")),
            "before\n\nafter"
        );
        let [outer, inner] = RimzBlock::ALL.map(RimzBlock::tag);
        let crossed = format!("<{outer}><{inner}>body</{outer}></{inner}>");
        assert_eq!(peel_rimz_blocks(&crossed), crossed);
        assert_eq!(peel_rimz_blocks("plain\n  text"), "plain\n  text");
    }

    #[test]
    fn sanitized_prompt_preserves_the_lifecycle_wire() {
        use crate::agents::{AgentLifecycleObservation, LifecycleSignal};

        for raw in [None, Some("fix the build\nwith \"quotes\" and λ")] {
            let mut observation = AgentLifecycleObservation::new(
                None,
                LifecycleSignal::TurnStarted { turn_id: None },
            );
            observation.prompt = SanitizedPrompt::new(raw);
            let legacy = match raw {
                Some(prompt) => format!(
                    "{{\"signal\":{{\"signal\":\"turn_started\"}},\"prompt\":{}}}",
                    serde_json::to_string(prompt).unwrap()
                ),
                None => "{\"signal\":{\"signal\":\"turn_started\"}}".to_owned(),
            };
            assert_eq!(serde_json::to_string(&observation).unwrap(), legacy);
            let decoded: AgentLifecycleObservation = serde_json::from_str(&legacy).unwrap();
            assert_eq!(decoded, observation);
        }
    }

    #[test]
    fn sanitize_user_prompt_accepts_real_text_and_rejects_control_payloads() {
        for tag in CONTROL_TAG_PREFIXES {
            let injected = format!("{tag}<task-id>afdc639e18e7ebdb9</...");
            assert_eq!(sanitize_user_prompt(Some(&injected)), None, "tag {tag}");
        }
        assert_eq!(
            sanitize_user_prompt(Some("please fix <system-reminder>noise</system-reminder>")),
            None,
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<skill name=\"merge\" Location=\"/home/u/.agents/skills/merge/SKILL.md\">body</skill>",
            )),
            None,
        );
        assert_eq!(
            sanitize_user_prompt(Some("  add a dark mode toggle  ")),
            Some("add a dark mode toggle".to_owned()),
        );
        assert_eq!(sanitize_user_prompt(None), None);
        assert_eq!(sanitize_user_prompt(Some("   ")), None);
    }

    #[test]
    fn task_notification_prompts_yield_their_finished_task_ids() {
        let block = |id: &str, status: &str| {
            format!(
                "<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n\
                 <output-file>/tmp/{id}.output</output-file>\n<status>{status}</status>\n\
                 <summary>Background command finished</summary>\n</task-notification>"
            )
        };
        assert_eq!(
            finished_task_notification_ids(&block("b1", "completed")),
            vec!["b1".to_owned()]
        );
        assert_eq!(
            finished_task_notification_ids(&format!(
                "{}\n{}\n{}",
                block("b1", "failed"),
                block("b2", "running"),
                block("b3", "killed")
            )),
            vec!["b1".to_owned(), "b3".to_owned()]
        );
        for prompt in [
            "<task-notification><status>completed</status></task-notification>",
            "<task-notification><task-id>b1</task-id>",
            "please check <task-notification><task-id>b1</task-id><status>completed</status>",
            "",
        ] {
            assert!(
                finished_task_notification_ids(prompt).is_empty(),
                "{prompt}"
            );
        }
    }

    #[test]
    fn sanitize_user_prompt_peels_the_user_query_envelope() {
        assert_eq!(
            sanitize_user_prompt(Some("<user_query> ping </user_query>")),
            Some("ping".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<user_query>\n  add a dark mode toggle\n</user_query>"
            )),
            Some("add a dark mode toggle".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<user_query>ship it</user_query>\n<system-reminder>noise</system-reminder>",
            )),
            Some("ship it".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<user_query><task-notification>done</task-notification></user_query>",
            )),
            None,
        );
        assert_eq!(
            sanitize_user_prompt(Some("<user_query>  </user_query>")),
            None
        );
    }

    #[test]
    fn sanitize_user_prompt_unwraps_paste_envelopes() {
        assert_eq!(
            sanitize_user_prompt(Some(
                "<pasted_content id=\"ce95\">\nType: STAGE\nFrom: @rimz\nContent:\nbody\n</pasted_content id=\"ce95\">",
            )),
            Some("Type: STAGE\nFrom: @rimz\nContent:\nbody".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "do you think \n\n<pasted_content id=\"77ca\">\n`cargo x`\n</pasted_content id=\"77ca\">\n\n can be run?",
            )),
            Some("do you think \n\n`cargo x`\n\n can be run?".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<pasted_content id=\"a\">\nfirst\n</pasted_content id=\"a\">\nmid\n<pasted_content id=\"a\">\nsecond\n</pasted_content id=\"a\">",
            )),
            Some("first\nmid\nsecond".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<pasted_content id=\"a\">\r\nkeep\r\nme\r\n</pasted_content id=\"a\">",
            )),
            Some("keep\r\nme".to_owned()),
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<pasted_content id=\"a\">\n \n</pasted_content id=\"a\">"
            )),
            None,
        );
        assert_eq!(
            sanitize_user_prompt(Some(
                "<pasted_content id=\"a\">\n<system-reminder>noise</system-reminder>\n</pasted_content id=\"a\">",
            )),
            None,
        );
    }

    #[test]
    fn sanitize_user_prompt_keeps_unpaired_and_inline_paste_markup() {
        for text in [
            "<pasted_content id=\"a\">\nbody",
            "body\n</pasted_content id=\"a\">",
            "<pasted_content id=\"a\">\nbody\n</pasted_content id=\"b\">",
            "what does <pasted_content id=\"a\"> mean?",
            "<pasted_content id=\"a\"> inline </pasted_content id=\"a\">",
        ] {
            assert_eq!(
                sanitize_user_prompt(Some(text)),
                Some(text.to_owned()),
                "{text}"
            );
        }
    }

    #[test]
    fn sanitize_user_prompt_keeps_a_prompt_that_only_quotes_the_tag() {
        let quoted = "the description flashed <user_query> ping </user_query> on submit. Parse it.";
        assert_eq!(sanitize_user_prompt(Some(quoted)), Some(quoted.to_owned()));
        assert_eq!(
            sanitize_user_prompt(Some("<user_query>truncated")),
            Some("<user_query>truncated".to_owned()),
        );
    }
}
