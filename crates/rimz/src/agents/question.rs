//! Shared normalization for compatible native questionnaire payloads.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::transcript::{AskOption, AskQuestion};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewPolicy {
    None,
    AnyValue,
    NonEmptyString,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NormalizedQuestion {
    pub native_id: Option<String>,
    pub question: AskQuestion,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct QuestionInput {
    questions: Vec<QuestionWire>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct QuestionWire {
    id: Option<String>,
    header: Option<String>,
    question: Option<String>,
    options: Vec<OptionWire>,
    #[serde(alias = "multiSelect", alias = "multiple")]
    multi_select: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OptionWire {
    label: Option<String>,
    description: Option<String>,
    preview: Option<Value>,
}

pub(super) fn decode(
    input: &Value,
    preview_policy: PreviewPolicy,
) -> Option<Vec<NormalizedQuestion>> {
    decode_inner(input, preview_policy, false)
}

pub(super) fn decode_with_header_fallback(
    input: &Value,
    preview_policy: PreviewPolicy,
) -> Option<Vec<NormalizedQuestion>> {
    decode_inner(input, preview_policy, true)
}

fn decode_inner(
    input: &Value,
    preview_policy: PreviewPolicy,
    header_fallback: bool,
) -> Option<Vec<NormalizedQuestion>> {
    let mut input = input.clone();
    if let Some(questions) = input.get_mut("questions") {
        decode_container_string(questions);
        for question in questions.as_array_mut().into_iter().flatten() {
            decode_container_string(question);
            let Some(options) = question.get_mut("options") else {
                continue;
            };
            decode_container_string(options);
            for option in options.as_array_mut().into_iter().flatten() {
                decode_container_string(option);
            }
        }
    }
    let input: QuestionInput = serde_json::from_value(input).ok()?;
    let questions = input
        .questions
        .into_iter()
        .filter_map(|question| normalize(question, preview_policy, header_fallback))
        .collect::<Vec<_>>();
    (!questions.is_empty()).then_some(questions)
}

fn decode_container_string(value: &mut Value) {
    if let Some(encoded) = value.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(encoded)
        && (parsed.is_array() || parsed.is_object())
    {
        *value = parsed;
    }
}

pub(super) fn questions_with_header_fallback(
    input: &Value,
    preview_policy: PreviewPolicy,
) -> Option<Vec<AskQuestion>> {
    decode_with_header_fallback(input, preview_policy).map(|questions| {
        questions
            .into_iter()
            .map(|question| question.question)
            .collect()
    })
}

pub(super) fn questions(input: &Value, preview_policy: PreviewPolicy) -> Option<Vec<AskQuestion>> {
    decode(input, preview_policy).map(|questions| {
        questions
            .into_iter()
            .map(|question| question.question)
            .collect()
    })
}

pub(super) fn summary(
    questions: &[AskQuestion],
    total_questions: usize,
    lifecycle_detail: Option<&str>,
    ask_detail: Option<&str>,
) -> (Option<String>, usize) {
    if let Some(first) = questions.first() {
        return (
            first.question.lines().next().map(ToOwned::to_owned),
            total_questions - 1,
        );
    }
    (lifecycle_detail.or(ask_detail).map(ToOwned::to_owned), 0)
}

const PLAN_PREAMBLE: &str = "Requesting plan approval:\n\n";

pub(super) const PLAN_EXCERPT_CHARS: usize = 160;

pub(super) fn normalize_plan_body(plan: &str) -> Option<String> {
    non_empty(Some(plan))
}

pub(super) fn plan_excerpt(plan: &str) -> Option<String> {
    let collapsed = super::single_line_description(plan)?;
    if collapsed.chars().count() <= PLAN_EXCERPT_CHARS {
        return Some(collapsed);
    }
    let head = collapsed
        .chars()
        .take(PLAN_EXCERPT_CHARS - 1)
        .collect::<String>();
    let mut trimmed = head.trim_end().to_owned();
    trimmed.push('…');
    Some(trimmed)
}

pub(super) fn strip_plan_preamble(question: &str) -> Option<&str> {
    question
        .strip_prefix(PLAN_PREAMBLE)
        .map(str::trim)
        .filter(|body| !body.is_empty())
}

pub(super) fn plan_question(plan: &str, options: Vec<AskOption>) -> Option<Vec<AskQuestion>> {
    let plan = normalize_plan_body(plan)?;
    Some(vec![AskQuestion {
        question: format!("{PLAN_PREAMBLE}{plan}"),
        options,
        multi_select: false,
        has_option_previews: false,
    }])
}

/// How a permission summary prints the input field it picked.
#[derive(Clone, Copy)]
enum TargetKind {
    /// Free text, with every whitespace run folded to one space.
    Text,
    /// A path, shown relative to the payload's `cwd` when it lies inside it.
    Path,
}

/// Input fields that name what a tool call acts on, in the order a summary
/// tries them: a search tool's `path` only scopes its `pattern`, so it is
/// last. The names cover the Claude, Qwen, and Qoder tool inputs.
const PERMISSION_TARGETS: [(&str, TargetKind); 8] = [
    ("command", TargetKind::Text),
    ("file_path", TargetKind::Path),
    ("notebook_path", TargetKind::Path),
    ("absolute_path", TargetKind::Path),
    ("url", TargetKind::Text),
    ("pattern", TargetKind::Text),
    ("query", TargetKind::Text),
    ("path", TargetKind::Path),
];

/// Longest permission summary after the tool name, in characters.
const PERMISSION_SUMMARY_CHARS: usize = 160;

pub(super) fn extract_tool_target(input: &Value, cwd: Option<&Path>) -> Option<String> {
    if input.is_null() || input.as_object().is_some_and(|fields| fields.is_empty()) {
        return None;
    }
    permission_target(input, cwd).map(|summary| bounded_summary(&summary))
}

pub(super) fn tool_name_and_target(
    name: Option<&str>,
    input: Option<&Value>,
    cwd: Option<&Path>,
) -> Option<crate::agent_activity::ToolUse> {
    let name = name.and_then(super::single_line_description)?;
    let target = input.and_then(|input| extract_tool_target(input, cwd));
    Some(crate::agent_activity::ToolUse { name, target })
}

pub(super) fn join_tool_targets(targets: &[String]) -> Option<String> {
    let joined = targets
        .iter()
        .filter_map(|entry| super::single_line_description(entry))
        .collect::<Vec<_>>()
        .join(", ");
    (!joined.is_empty()).then(|| bounded_summary(&joined))
}

impl crate::agent_activity::ToolUse {
    pub(in crate::agents) fn from_parts(
        name: Option<&str>,
        input: Option<&Value>,
        cwd: Option<&str>,
    ) -> Option<Self> {
        let cwd = cwd
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
            .map(Path::new);
        tool_name_and_target(name, input, cwd)
    }

    pub(in crate::agents) fn from_payload(payload: &Value) -> Option<Self> {
        Self::from_parts(
            payload.get("tool_name").and_then(Value::as_str),
            payload.get("tool_input"),
            payload.get("cwd").and_then(Value::as_str),
        )
    }

    pub(in crate::agents) fn from_name_and_patterns(
        name: Option<&str>,
        patterns: Option<&[String]>,
    ) -> Option<Self> {
        let name = name.and_then(super::single_line_description)?;
        let target = patterns.and_then(join_tool_targets);
        Some(Self { name, target })
    }

    pub(in crate::agents) fn name_only(name: Option<&str>) -> Option<Self> {
        let name = name.and_then(super::single_line_description)?;
        Some(Self { name, target: None })
    }
}

/// The one-line detail of a permission ask: the tool name, then the target
/// the call acts on, or the input's compact JSON when no field in
/// [`PERMISSION_TARGETS`] holds a nonblank string.
pub(super) fn permission_detail(payload: &Value) -> Option<String> {
    let tool = non_empty(payload.get("tool_name").and_then(Value::as_str))?;
    let Some(input) = payload.get("tool_input").filter(|input| {
        !input.is_null() && input.as_object().is_none_or(|fields| !fields.is_empty())
    }) else {
        return Some(tool);
    };
    let cwd = payload.get("cwd").and_then(Value::as_str).map(Path::new);
    let summary =
        extract_tool_target(input, cwd).unwrap_or_else(|| bounded_summary(&input.to_string()));
    Some(format!("{tool}: {summary}"))
}

fn permission_target(input: &Value, cwd: Option<&Path>) -> Option<String> {
    PERMISSION_TARGETS.iter().find_map(|&(field, kind)| {
        let value = input.get(field)?.as_str()?;
        match kind {
            TargetKind::Text => super::single_line_description(value),
            TargetKind::Path => {
                let path = single_line_path(value)?;
                Some(display_path(&path, cwd))
            }
        }
    })
}

fn single_line_path(text: &str) -> Option<String> {
    let cleaned: String = text.trim().chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn display_path(path: &str, cwd: Option<&Path>) -> String {
    cwd.and_then(|cwd| Path::new(path).strip_prefix(cwd).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .map_or_else(
            || path.to_owned(),
            |relative| relative.display().to_string(),
        )
}

fn bounded_summary(summary: &str) -> String {
    if summary.chars().count() <= PERMISSION_SUMMARY_CHARS {
        return summary.to_owned();
    }
    let mut head = summary
        .chars()
        .take(PERMISSION_SUMMARY_CHARS - 1)
        .collect::<String>();
    head.push('…');
    head
}

fn normalize(
    question: QuestionWire,
    preview_policy: PreviewPolicy,
    header_fallback: bool,
) -> Option<NormalizedQuestion> {
    let question_text = non_empty(question.question.as_deref()).or_else(|| {
        header_fallback
            .then(|| non_empty(question.header.as_deref()))
            .flatten()
    })?;
    let has_option_previews = question
        .options
        .iter()
        .any(|option| preview_policy.matches(option.preview.as_ref()));
    let options = question
        .options
        .into_iter()
        .filter_map(|option| {
            Some(AskOption {
                label: non_empty(option.label.as_deref())?,
                description: non_empty(option.description.as_deref()),
                caution: None,
            })
        })
        .collect();
    Some(NormalizedQuestion {
        native_id: non_empty(question.id.as_deref()),
        question: AskQuestion {
            question: question_text,
            options,
            multi_select: question.multi_select,
            has_option_previews,
        },
    })
}

impl PreviewPolicy {
    fn matches(self, preview: Option<&Value>) -> bool {
        match self {
            Self::None => false,
            Self::AnyValue => preview.is_some(),
            Self::NonEmptyString => preview
                .and_then(Value::as_str)
                .is_some_and(|preview| !preview.is_empty()),
        }
    }
}

fn non_empty(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn summary_questions(texts: &[&str]) -> Vec<AskQuestion> {
        let native = texts
            .iter()
            .map(|text| json!({"question": text}))
            .collect::<Vec<_>>();
        questions(&json!({"questions": native}), PreviewPolicy::None).unwrap()
    }

    #[test]
    fn summary_uses_one_question_instead_of_adapter_details() {
        assert_eq!(
            summary(
                &summary_questions(&["Which route?"]),
                1,
                Some("Form"),
                Some("Tool")
            ),
            (Some("Which route?".to_owned()), 0)
        );
    }

    #[test]
    fn summary_uses_only_the_first_line() {
        assert_eq!(
            summary(
                &summary_questions(&["Which route?\nMore context"]),
                1,
                None,
                None
            ),
            (Some("Which route?".to_owned()), 0)
        );
    }

    #[test]
    fn summary_counts_extra_questions() {
        assert_eq!(
            summary(
                &summary_questions(&["First?", "Second?", "Third?"]),
                3,
                None,
                None
            ),
            (Some("First?".to_owned()), 2)
        );
    }

    #[test]
    fn summary_counts_the_native_total_before_storage_caps() {
        assert_eq!(
            summary(&summary_questions(&["First?", "Second?"]), 6, None, None),
            (Some("First?".to_owned()), 5)
        );
    }

    #[test]
    fn summary_without_questions_preserves_fallback_order() {
        let actual = [
            summary(&[], 0, Some("Lifecycle"), Some("Ask")),
            summary(&[], 0, None, Some("Ask")),
            summary(&[], 0, Some("Lifecycle"), None),
            summary(&[], 0, None, None),
        ];
        assert_eq!(
            actual,
            [
                (Some("Lifecycle".to_owned()), 0),
                (Some("Ask".to_owned()), 0),
                (Some("Lifecycle".to_owned()), 0),
                (None, 0),
            ]
        );
    }

    #[test]
    fn normalizes_all_multi_select_spellings_and_preview_policies() {
        let input = json!({
            "questions": [
                {
                    "id": " first ",
                    "question": " Pick? ",
                    "multi_select": true,
                    "options": [
                        {"label": " A ", "description": " useful ", "preview": 0},
                        {"label": " ", "preview": "ignored"}
                    ]
                },
                {
                    "header": " Fallback ",
                    "multiSelect": true,
                    "options": [{"label": "B", "preview": ""}]
                },
                {
                    "question": " OpenCode? ",
                    "multiple": true,
                    "options": [{"label": " C ", "description": "   ", "preview": 0}]
                },
                {"question": " "}
            ]
        });

        let any = decode_with_header_fallback(&input, PreviewPolicy::AnyValue).expect("questions");
        assert_eq!(any.len(), 3);
        assert_eq!(any[0].native_id.as_deref(), Some("first"));
        assert_eq!(any[0].question.options.len(), 1);
        assert_eq!(
            any[0].question.options[0].description.as_deref(),
            Some("useful")
        );
        assert_eq!(any[2].question.options[0].description, None);
        assert!(any.iter().all(|question| question.question.multi_select));
        assert!(
            any.iter()
                .all(|question| question.question.has_option_previews)
        );

        let strings = questions_with_header_fallback(&input, PreviewPolicy::NonEmptyString)
            .expect("questions");
        assert!(strings[0].has_option_previews);
        assert!(!strings[1].has_option_previews);
        assert!(!strings[2].has_option_previews);
        assert_eq!(questions(&input, PreviewPolicy::None).unwrap().len(), 2);
        assert!(questions(&json!({"questions": []}), PreviewPolicy::None).is_none());
    }

    #[test]
    fn decodes_json_strings_at_questionnaire_container_levels() {
        let input = json!({"questions": [{
            "question": "Pick?", "options": [{"label": "A"}], "multiSelect": true
        }]});
        let expected = decode(&input, PreviewPolicy::None);
        for pointer in [
            "/questions",
            "/questions/0",
            "/questions/0/options",
            "/questions/0/options/0",
        ] {
            let mut encoded = input.clone();
            let value = encoded.pointer_mut(pointer).unwrap();
            *value = Value::String(value.to_string());
            assert_eq!(decode(&encoded, PreviewPolicy::None), expected, "{pointer}");
        }
        let nested = json!({"questions": serde_json::to_string(&vec![
            json!({"question": "Pick?", "options": serde_json::to_string(&vec![
                json!({"label": "A"}).to_string()
            ]).unwrap(), "multiSelect": true}).to_string()
        ]).unwrap()});
        assert_eq!(decode(&nested, PreviewPolicy::None), expected);
    }

    #[test]
    fn rejects_invalid_strings_at_questionnaire_container_levels() {
        let input = json!({"questions": [{"question": "Pick?", "options": [{"label": "A"}]}]});
        for pointer in [
            "/questions",
            "/questions/0",
            "/questions/0/options",
            "/questions/0/options/0",
        ] {
            for invalid in ["not json", "null", "42", "true", "\"text\""] {
                let mut encoded = input.clone();
                *encoded.pointer_mut(pointer).unwrap() = json!(invalid);
                assert_eq!(
                    decode(&encoded, PreviewPolicy::None),
                    None,
                    "{pointer}: {invalid}"
                );
            }
        }
        assert_eq!(decode(&json!(input.to_string()), PreviewPolicy::None), None);
    }

    #[test]
    fn permission_detail_suppresses_empty_input_and_bounds_summary() {
        for payload in [
            json!({"tool_name": " shell "}),
            json!({"tool_name": " shell ", "tool_input": {}}),
            json!({"tool_name": " shell ", "tool_input": null}),
        ] {
            assert_eq!(permission_detail(&payload).as_deref(), Some("shell"));
        }
        assert_eq!(permission_detail(&json!({})), None);
        assert_eq!(permission_detail(&json!({"tool_name": "  "})), None);

        let detail = permission_detail(&json!({
            "tool_name": "shell",
            "tool_input": {"command": "x".repeat(200)}
        }))
        .expect("detail");
        let summary = detail.strip_prefix("shell: ").expect("summary");
        assert_eq!(summary.chars().count(), 160);
        assert!(summary.starts_with("xxx"));
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn permission_detail_names_the_target_and_falls_back_to_json() {
        let cwd = "/work/tree";
        for (tool_input, expected) in [
            (
                json!({"command": "cargo test \\\n  --all", "description": "Run tests"}),
                "Bash: cargo test \\ --all",
            ),
            (
                json!({"file_path": "/work/tree/.rimz/team/notes.md", "old_string": "a", "new_string": ""}),
                "Bash: .rimz/team/notes.md",
            ),
            (
                // `content` sorts before `file_path` in the JSON: the path still leads.
                json!({"content": "# Review\n\nverdict", "file_path": "/work/tree/review.md"}),
                "Bash: review.md",
            ),
            (
                json!({"file_path": "/elsewhere/notes.md"}),
                "Bash: /elsewhere/notes.md",
            ),
            (json!({"path": "/work/tree"}), "Bash: /work/tree"),
            (
                json!({"path": "/work/treehouse/a"}),
                "Bash: /work/treehouse/a",
            ),
            (
                json!({"pattern": "fn main", "path": "/work/tree/src"}),
                "Bash: fn main",
            ),
            (
                json!({"url": "https://docs.rs/serde"}),
                "Bash: https://docs.rs/serde",
            ),
            (json!({"query": "  rust\tserde "}), "Bash: rust serde"),
            // A blank or non-string target field moves on to the next field.
            (
                json!({"command": "  ", "file_path": "/work/tree/a.rs"}),
                "Bash: a.rs",
            ),
            (
                json!({"command": ["ls"], "url": "https://x.test"}),
                "Bash: https://x.test",
            ),
            // No readable target: the input's compact JSON.
            (json!({"command": 7}), r#"Bash: {"command":7}"#),
            (
                json!({"prompt": "review it"}),
                r#"Bash: {"prompt":"review it"}"#,
            ),
            (json!(["ls"]), r#"Bash: ["ls"]"#),
        ] {
            let payload = json!({"tool_name": "Bash", "cwd": cwd, "tool_input": tool_input});
            assert_eq!(
                permission_detail(&payload).as_deref(),
                Some(expected),
                "{tool_input}"
            );
        }

        let without_cwd =
            json!({"tool_name": "Edit", "tool_input": {"file_path": "/work/tree/a.rs"}});
        assert_eq!(
            permission_detail(&without_cwd).as_deref(),
            Some("Edit: /work/tree/a.rs")
        );
        let short_json = permission_detail(
            &json!({"tool_name": "Task", "tool_input": {"prompt": "y".repeat(200)}}),
        )
        .expect("detail");
        let summary = short_json.strip_prefix("Task: ").expect("summary");
        assert_eq!(summary.chars().count(), 160);
        assert!(summary.starts_with(r#"{"prompt":"#));
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn tool_name_and_target_extracts_targets_without_json_fallback() {
        let cwd = Path::new("/work/tree");
        for (input, expected) in [
            (
                json!({"command": "cargo test \\\n  --all", "description": "Run tests"}),
                Some("cargo test \\ --all"),
            ),
            (
                json!({"file_path": "/work/tree/src/main.rs"}),
                Some("src/main.rs"),
            ),
            (
                json!({"notebook_path": "/work/tree/nb.ipynb"}),
                Some("nb.ipynb"),
            ),
            (
                json!({"absolute_path": "/elsewhere/file.rs"}),
                Some("/elsewhere/file.rs"),
            ),
            (
                json!({"url": "https://docs.rs/serde"}),
                Some("https://docs.rs/serde"),
            ),
            (
                json!({"pattern": "fn main", "path": "/work/tree/src"}),
                Some("fn main"),
            ),
            (json!({"query": "  rust\tserde "}), Some("rust serde")),
            (json!({"path": "/work/tree/crates"}), Some("crates")),
            (json!({}), None),
            (json!({"description": "Read second line"}), None),
            (json!({"prompt": "review it"}), None),
            (json!({"command": 7}), None),
            (json!(["ls"]), None),
        ] {
            let extracted = tool_name_and_target(Some("  Read "), Some(&input), Some(cwd));
            assert_eq!(
                extracted,
                Some(crate::agent_activity::ToolUse {
                    name: "Read".to_owned(),
                    target: expected.map(str::to_owned),
                }),
                "{input}"
            );
        }

        let long = tool_name_and_target(
            Some("Bash"),
            Some(&json!({"command": "x".repeat(200)})),
            None,
        )
        .expect("long target");
        let target = long.target.expect("bounded target");
        assert_eq!(target.chars().count(), 160);
        assert!(target.ends_with('…'));

        assert_eq!(
            tool_name_and_target(Some("Read"), None, Some(cwd)),
            Some(crate::agent_activity::ToolUse {
                name: "Read".to_owned(),
                target: None,
            })
        );
        assert_eq!(
            tool_name_and_target(
                Some("  Read\n\x07Tool  "),
                Some(&json!({"file_path": "/work/tree/src/\x1bmain.rs\n"})),
                Some(cwd)
            ),
            Some(crate::agent_activity::ToolUse {
                name: "Read Tool".to_owned(),
                target: Some("src/main.rs".to_owned()),
            })
        );
        assert_eq!(tool_name_and_target(Some("   "), None, Some(cwd)), None);
        assert_eq!(tool_name_and_target(None, None, Some(cwd)), None);
    }

    #[test]
    fn permission_target_preserves_spaces_inside_paths() {
        let cwd = Path::new("/repo");
        let input = json!({"file_path": "/repo/a  b.rs"});
        assert_eq!(
            tool_name_and_target(Some("Read"), Some(&input), Some(cwd)),
            Some(crate::agent_activity::ToolUse {
                name: "Read".to_owned(),
                target: Some("a  b.rs".to_owned()),
            })
        );
        assert_eq!(
            permission_detail(&json!({
                "tool_name": "Read",
                "cwd": "/repo",
                "tool_input": input,
            }))
            .as_deref(),
            Some("Read: a  b.rs")
        );
        assert_eq!(
            tool_name_and_target(
                Some("Read"),
                Some(&json!({"file_path": "  /repo/a  b.rs\n"})),
                None
            ),
            Some(crate::agent_activity::ToolUse {
                name: "Read".to_owned(),
                target: Some("/repo/a  b.rs".to_owned()),
            })
        );
    }

    #[test]
    fn join_tool_targets_joins_trims_folds_and_bounds() {
        assert_eq!(join_tool_targets(&[]), None);
        assert_eq!(
            join_tool_targets(&["   ".to_owned(), "\n\t".to_owned()]),
            None
        );
        assert_eq!(
            join_tool_targets(&["  notes.txt ".to_owned()]),
            Some("notes.txt".to_owned())
        );
        assert_eq!(
            join_tool_targets(&[
                "src/a.rs".to_owned(),
                "  ".to_owned(),
                "src/b.rs\n--flag".to_owned(),
            ]),
            Some("src/a.rs, src/b.rs --flag".to_owned())
        );
        let long = join_tool_targets(&["a".repeat(100), "b".repeat(100)]).expect("bounded");
        assert_eq!(long.chars().count(), 160);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn plan_excerpt_collapses_whitespace_caps_and_preserves_multibyte_boundaries() {
        assert_eq!(plan_excerpt(""), None);
        assert_eq!(plan_excerpt("  \n\t \r\n "), None);
        assert_eq!(
            plan_excerpt("  # Plan:\n\n1. Add\tcolumn\n2. Backfill   rows  "),
            Some("# Plan: 1. Add column 2. Backfill rows".to_owned())
        );
        assert_eq!(
            plan_excerpt("  # Plan\x07:\n\t1.\x1b Add  "),
            Some("# Plan: 1. Add".to_owned())
        );

        let exact = "a".repeat(PLAN_EXCERPT_CHARS);
        assert_eq!(plan_excerpt(&exact), Some(exact));

        let over = format!("{} beta", "a".repeat(PLAN_EXCERPT_CHARS));
        let capped = plan_excerpt(&over).expect("capped excerpt");
        assert_eq!(capped.chars().count(), PLAN_EXCERPT_CHARS);
        assert!(capped.ends_with('…'));
        assert!(!capped.ends_with(" …"));

        let space_at_cap = format!("{} tail", "a".repeat(PLAN_EXCERPT_CHARS - 2));
        let trimmed = plan_excerpt(&space_at_cap).expect("trimmed trailing space before ellipsis");
        assert!(trimmed.ends_with('…'));
        assert!(!trimmed.ends_with(" …"));

        let multibyte = "計".repeat(PLAN_EXCERPT_CHARS + 10);
        let capped_mb = plan_excerpt(&multibyte).expect("multibyte capped excerpt");
        assert_eq!(capped_mb.chars().count(), PLAN_EXCERPT_CHARS);
        assert!(capped_mb.ends_with('…'));
    }

    #[test]
    fn strip_plan_preamble_matches_only_plan_approval_preamble() {
        assert_eq!(
            strip_plan_preamble("Requesting plan approval:\n\n# Plan\n\nStep 1"),
            Some("# Plan\n\nStep 1")
        );
        assert_eq!(
            strip_plan_preamble("Requesting plan approval:\n\n   "),
            None
        );
        assert_eq!(strip_plan_preamble("Requesting plan approval:"), None);
        assert_eq!(strip_plan_preamble("Approve this plan?\n\nDetails"), None);
    }
}
