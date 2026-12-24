use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::agents::answer::{DecisionOffer, DecisionOption, StaticAnswerStep};
use crate::agents::payload::non_empty_trimmed;
use crate::agents::{AnswerActions, AnswerStep, PermissionDecision, PlanDecision, QuestionAnswers};
use crate::pane::keys::NamedKey;
use crate::transcript::{AskAnswer, AskQuestion};

const PERMISSION_OFFER: DecisionOffer<PermissionDecision> = DecisionOffer {
    decision: PermissionDecision::Allow,
    option: DecisionOption {
        label: "allow",
        description: None,
        caution: None,
    },
    steps: &[StaticAnswerStep::Text("1")],
    pane_actions: "deny and persistent grants",
};

const PLAN_OFFER: DecisionOffer<PlanDecision> = DecisionOffer {
    decision: PlanDecision::Approve,
    option: DecisionOption {
        label: "approve",
        description: Some("Approve in Claude with auto-accept edits"),
        caution: Some("enables auto-accept for subsequent edits"),
    },
    steps: &[StaticAnswerStep::Key(NamedKey::ShiftTab)],
    pane_actions: "keep-planning, refinement text, and manual-review approval",
};

pub(super) const ANSWER_ACTIONS: AnswerActions = AnswerActions {
    permission: Some(&PERMISSION_OFFER),
    plan_approval: Some(&PLAN_OFFER),
    question: Some(plan_questions),
};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AskUserQuestionResponse {
    #[serde(deserialize_with = "lossy_map")]
    annotations: Map<String, Value>,
    #[serde(deserialize_with = "null_to_default")]
    answers: Map<String, Value>,
    #[serde(deserialize_with = "null_to_default")]
    questions: Value,
}

pub(super) fn question_detail(tool_name: &str, tool_input: &Value) -> Option<Vec<AskQuestion>> {
    match tool_name {
        "AskUserQuestion" => super::super::question::questions(
            tool_input,
            super::super::question::PreviewPolicy::AnyValue,
        ),
        "ExitPlanMode" => super::super::question::plan_question(
            tool_input.get("plan")?.as_str()?,
            vec![PLAN_OFFER.ask_option()],
        ),
        _ => None,
    }
}

pub(super) fn plan_body(tool_name: &str, tool_input: &Value) -> Option<String> {
    if tool_name != "ExitPlanMode" {
        return None;
    }
    non_empty_trimmed(tool_input.get("plan")?.as_str()?)
}

pub(super) fn answer_detail(tool_name: &str, tool_response: &Value) -> Option<Vec<AskAnswer>> {
    match tool_name {
        "AskUserQuestion" => ask_user_question_answer(tool_response),
        "ExitPlanMode" => Some(single_answer("approved plan".to_owned())),
        _ => None,
    }
}

fn plan_questions(answers: QuestionAnswers<'_>) -> Result<Vec<AnswerStep>, String> {
    let items = answers.items();
    let mut steps = Vec::new();
    let mut needs_review = items.len() > 1;
    for answer in items {
        let question = answer.question();
        if answer.text().is_some() && !answer.picks().is_empty() && !question.multi_select {
            return Err(
                "picks and text can be combined only on a multi-select question".to_owned(),
            );
        }
        if let Some(text) = answer.text() {
            steps.push(AnswerStep::Text((question.options.len() + 1).to_string()));
            steps.push(AnswerStep::Paste(text.to_owned()));
            steps.push(AnswerStep::Key(NamedKey::Enter));
        }
        for pick in answer.picks() {
            steps.push(AnswerStep::Text((pick.index() + 1).to_string()));
            if question.has_option_previews {
                steps.push(AnswerStep::Key(NamedKey::Enter));
            }
        }
        if question.multi_select {
            needs_review = true;
            let down_count = if answer.text().is_some() {
                1
            } else {
                question.options.len() + 1
            };
            steps.extend(std::iter::repeat_n(
                AnswerStep::Key(NamedKey::Down),
                down_count,
            ));
            steps.push(AnswerStep::Key(NamedKey::Enter));
        }
    }
    if needs_review {
        steps.push(AnswerStep::Key(NamedKey::Enter));
    }
    Ok(steps)
}

fn ask_user_question_answer(tool_response: &Value) -> Option<Vec<AskAnswer>> {
    value_text(tool_response)
        .map(single_answer)
        .or_else(|| answers_map_detail(tool_response))
        .or_else(|| {
            ["answers", "choices", "selectedOptions"]
                .into_iter()
                .find_map(|key| tool_response.get(key).and_then(answer_value_text))
                .map(single_answer)
        })
        .or_else(|| serde_json::to_string(tool_response).ok().map(single_answer))
}

fn single_answer(text: String) -> Vec<AskAnswer> {
    vec![AskAnswer {
        question: None,
        chosen: vec![text],
        note: None,
    }]
}

fn answers_map_detail(tool_response: &Value) -> Option<Vec<AskAnswer>> {
    let parsed: AskUserQuestionResponse = Deserialize::deserialize(tool_response).ok()?;
    if parsed.answers.is_empty() {
        return None;
    }

    let mut answers = parsed.answers;
    let mut entries = Vec::new();
    let normalized = super::super::question::questions(
        &serde_json::json!({"questions": parsed.questions}),
        super::super::question::PreviewPolicy::None,
    )
    .unwrap_or_default();
    for question in normalized {
        let question_text = question.question;
        if let Some(value) = answers.remove(&question_text)
            && let Some(answer) = answer_entry(Some(question_text), &value, &parsed.annotations)
        {
            entries.push(answer);
        }
    }
    for (question, value) in answers {
        if let Some(answer) = answer_entry(Some(question), &value, &parsed.annotations) {
            entries.push(answer);
        }
    }

    (!entries.is_empty()).then_some(entries)
}

fn answer_entry(
    question: Option<String>,
    value: &Value,
    annotations: &Map<String, Value>,
) -> Option<AskAnswer> {
    let chosen = answer_value_choices(value);
    if chosen.is_empty() {
        return None;
    }
    let note = question
        .as_deref()
        .and_then(|question| answer_note(question, annotations));
    Some(AskAnswer {
        question,
        chosen,
        note,
    })
}

fn answer_note(question: &str, annotations: &Map<String, Value>) -> Option<String> {
    annotations
        .get(question)?
        .get("notes")
        .and_then(Value::as_str)
        .and_then(non_empty_trimmed)
}

fn answer_value_choices(value: &Value) -> Vec<String> {
    if let Some(values) = value.as_array() {
        return values.iter().filter_map(answer_value_text).collect();
    }
    answer_value_text(value).into_iter().collect()
}

fn answer_value_text(value: &Value) -> Option<String> {
    value_text(value).or_else(|| {
        if let Some(values) = value.as_array() {
            let rendered = values
                .iter()
                .filter_map(answer_value_text)
                .collect::<Vec<_>>()
                .join(", ");
            (!rendered.is_empty()).then_some(rendered)
        } else {
            value.as_object()?.iter().find_map(|(key, value)| {
                matches!(
                    key.as_str(),
                    "answer" | "choice" | "label" | "text" | "value" | "name"
                )
                .then(|| answer_value_text(value))
                .flatten()
            })
        }
    })
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => non_empty_trimmed(text),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn lossy_map<'de, D>(deserializer: D) -> Result<Map<String, Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(
        crate::agents::transcript_fs::deserialize_optional_object_lossy(deserializer)?
            .unwrap_or_default(),
    )
}

fn null_to_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AnswerErr, AnswerRequest, OptionRef, QuestionAnswer};
    use crate::transcript::AskOption;
    use serde_json::json;

    #[test]
    fn question_detail_normalizes_supported_prompts() {
        let cases = [
            (
                "AskUserQuestion",
                json!({
                    "questions": [
                        {
                            "question": " Choose deployment path? ",
                            "multiSelect": true,
                            "options": [
                                {
                                    "label": " safe ",
                                    "description": " Use staged rollout ",
                                    "preview": { "command": "deploy --staged" }
                                },
                                { "label": " fast ", "description": "   " },
                                { "label": "  ", "description": "ignored" }
                            ]
                        },
                        {
                            "question": " Notify team? ",
                            "options": []
                        }
                    ]
                }),
                Some(vec![
                    AskQuestion {
                        question: "Choose deployment path?".to_owned(),
                        options: vec![
                            AskOption {
                                label: "safe".to_owned(),
                                description: Some("Use staged rollout".to_owned()),
                                caution: None,
                            },
                            AskOption {
                                label: "fast".to_owned(),
                                description: None,
                                caution: None,
                            },
                        ],
                        multi_select: true,
                        has_option_previews: true,
                    },
                    AskQuestion {
                        question: "Notify team?".to_owned(),
                        options: Vec::new(),
                        multi_select: false,
                        has_option_previews: false,
                    },
                ]),
            ),
            (
                "ExitPlanMode",
                json!({ "plan": " 1. Edit parser\n2. Run tests " }),
                Some(vec![AskQuestion {
                    question: "Requesting plan approval:\n\n1. Edit parser\n2. Run tests"
                        .to_owned(),
                    options: vec![AskOption {
                        label: "approve".to_owned(),
                        description: Some("Approve in Claude with auto-accept edits".to_owned()),
                        caution: Some("enables auto-accept for subsequent edits".to_owned()),
                    }],
                    multi_select: false,
                    has_option_previews: false,
                }]),
            ),
            ("AskUserQuestion", json!({ "questions": "invalid" }), None),
            ("ExitPlanMode", json!({ "plan": "   " }), None),
            ("Bash", json!({ "command": "true" }), None),
        ];

        for (tool_name, input, expected) in cases {
            assert_eq!(question_detail(tool_name, &input), expected, "{tool_name}");
        }
    }

    #[test]
    fn answer_detail_preserves_live_question_context() {
        let cases = [
            (
                "observed answer map",
                json!({
                    "annotations": {
                        "Choose deployment path?": { "notes": " use prod window " }
                    },
                    "answers": {
                        "Choose scopes?": ["a", { "label": "b" }],
                        "Notify team?": "yes",
                        "Choose deployment path?": "safe"
                    },
                    "questions": [
                        {
                            "question": "Choose deployment path?",
                            "header": "Path",
                            "options": [{ "label": "safe" }, { "label": "fast" }]
                        },
                        { "question": "Notify team?" },
                        { "question": "Choose scopes?" }
                    ]
                }),
                vec![
                    AskAnswer {
                        question: Some("Choose deployment path?".to_owned()),
                        chosen: vec!["safe".to_owned()],
                        note: Some("use prod window".to_owned()),
                    },
                    AskAnswer {
                        question: Some("Notify team?".to_owned()),
                        chosen: vec!["yes".to_owned()],
                        note: None,
                    },
                    AskAnswer {
                        question: Some("Choose scopes?".to_owned()),
                        chosen: vec!["a".to_owned(), "b".to_owned()],
                        note: None,
                    },
                ],
            ),
            (
                "nullable live fields",
                json!({
                    "annotations": null,
                    "answers": { "Choose deployment path?": "safe" },
                    "questions": null
                }),
                vec![AskAnswer {
                    question: Some("Choose deployment path?".to_owned()),
                    chosen: vec!["safe".to_owned()],
                    note: None,
                }],
            ),
            (
                "non-object annotations keep structured answers",
                json!({
                    "annotations": [],
                    "answers": { "Choose deployment path?": "safe" },
                    "questions": [{ "question": "Choose deployment path?" }]
                }),
                vec![AskAnswer {
                    question: Some("Choose deployment path?".to_owned()),
                    chosen: vec!["safe".to_owned()],
                    note: None,
                }],
            ),
            (
                "scalar annotations keep structured answers",
                json!({
                    "annotations": "unexpected",
                    "answers": { "Choose deployment path?": "safe" }
                }),
                vec![AskAnswer {
                    question: Some("Choose deployment path?".to_owned()),
                    chosen: vec!["safe".to_owned()],
                    note: None,
                }],
            ),
        ];

        for (case, response, expected) in cases {
            assert_eq!(
                answer_detail("AskUserQuestion", &response),
                Some(expected),
                "{case}"
            );
        }
    }

    #[test]
    fn answer_detail_keeps_readable_fallbacks() {
        let cases = [
            (
                "AskUserQuestion",
                json!("safe"),
                Some(vec![AskAnswer {
                    question: None,
                    chosen: vec!["safe".to_owned()],
                    note: None,
                }]),
            ),
            (
                "AskUserQuestion",
                json!({ "unexpected": ["shape"] }),
                Some(vec![AskAnswer {
                    question: None,
                    chosen: vec![r#"{"unexpected":["shape"]}"#.to_owned()],
                    note: None,
                }]),
            ),
            (
                "ExitPlanMode",
                json!({}),
                Some(vec![AskAnswer {
                    question: None,
                    chosen: vec!["approved plan".to_owned()],
                    note: None,
                }]),
            ),
            ("Bash", json!("ok"), None),
        ];

        for (tool_name, response, expected) in cases {
            assert_eq!(answer_detail(tool_name, &response), expected, "{tool_name}");
        }
    }

    #[test]
    fn decision_recipes_emit_allow_digit_and_approve_shift_tab() {
        assert_eq!(
            ANSWER_ACTIONS
                .plan(
                    "claude",
                    &AnswerRequest::Permission(PermissionDecision::Allow)
                )
                .unwrap(),
            vec![AnswerStep::Text("1".to_owned())]
        );
        assert_eq!(
            ANSWER_ACTIONS
                .plan(
                    "claude",
                    &AnswerRequest::PlanApproval(PlanDecision::Approve)
                )
                .unwrap(),
            vec![AnswerStep::Key(NamedKey::ShiftTab)]
        );
    }

    #[test]
    fn question_answer_emits_supported_menu_sequences() {
        type ReplySpec<'a> = (&'a [usize], Option<&'a str>);
        type Case<'a> = (
            &'a str,
            Vec<AskQuestion>,
            Vec<ReplySpec<'a>>,
            Vec<AnswerStep>,
        );
        let cases: [Case<'_>; 4] = [
            (
                "preview selection",
                vec![question("Path?", &["safe", "fast"], false, true)],
                vec![(&[0], None)],
                vec![
                    AnswerStep::Text("1".to_owned()),
                    AnswerStep::Key(NamedKey::Enter),
                ],
            ),
            (
                "free-text Other",
                vec![question("Path?", &["safe", "fast"], false, false)],
                vec![(&[], Some("stage it"))],
                vec![
                    AnswerStep::Text("3".to_owned()),
                    AnswerStep::Paste("stage it".to_owned()),
                    AnswerStep::Key(NamedKey::Enter),
                ],
            ),
            (
                "ordinary and multiselect review",
                vec![
                    question("Path?", &["safe", "fast"], false, false),
                    question("Scopes?", &["read", "write"], true, false),
                ],
                vec![(&[1], None), (&[0, 1], None)],
                vec![
                    AnswerStep::Text("2".to_owned()),
                    AnswerStep::Text("1".to_owned()),
                    AnswerStep::Text("2".to_owned()),
                    AnswerStep::Key(NamedKey::Down),
                    AnswerStep::Key(NamedKey::Down),
                    AnswerStep::Key(NamedKey::Down),
                    AnswerStep::Key(NamedKey::Enter),
                    AnswerStep::Key(NamedKey::Enter),
                ],
            ),
            (
                "multiselect picks and text",
                vec![question("Scopes?", &["read", "write"], true, false)],
                vec![(&[0], Some("extra"))],
                vec![
                    AnswerStep::Text("3".to_owned()),
                    AnswerStep::Paste("extra".to_owned()),
                    AnswerStep::Key(NamedKey::Enter),
                    AnswerStep::Text("1".to_owned()),
                    AnswerStep::Key(NamedKey::Down),
                    AnswerStep::Key(NamedKey::Enter),
                    AnswerStep::Key(NamedKey::Enter),
                ],
            ),
        ];

        for (case, questions, specs, expected) in cases {
            let items = build_answers(&questions, &specs);
            let request =
                AnswerRequest::Question(QuestionAnswers::new(&questions, &items).unwrap());
            assert_eq!(
                ANSWER_ACTIONS.plan("claude", &request).unwrap(),
                expected,
                "{case}"
            );
        }

        let questions = vec![question("Path?", &["safe", "fast"], false, false)];
        let items = build_answers(&questions, &[(&[0], Some("stage it"))]);
        let request = AnswerRequest::Question(QuestionAnswers::new(&questions, &items).unwrap());
        assert_eq!(
            ANSWER_ACTIONS.plan("claude", &request),
            Err(AnswerErr::Invalid(
                "picks and text can be combined only on a multi-select question".to_owned()
            ))
        );
    }

    fn build_answers<'a>(
        questions: &'a [AskQuestion],
        specs: &[(&[usize], Option<&str>)],
    ) -> Vec<QuestionAnswer<'a>> {
        questions
            .iter()
            .zip(specs)
            .map(|(q, (picks, text))| {
                let refs = picks
                    .iter()
                    .map(|&index| OptionRef::from_question(q, index).unwrap())
                    .collect();
                QuestionAnswer::new(q, refs, text.map(str::to_owned)).unwrap()
            })
            .collect()
    }

    fn question(
        question: &str,
        options: &[&str],
        multi_select: bool,
        has_option_previews: bool,
    ) -> AskQuestion {
        AskQuestion {
            question: question.to_owned(),
            options: options
                .iter()
                .map(|option| AskOption::from((*option).to_owned()))
                .collect(),
            multi_select,
            has_option_previews,
        }
    }
}
