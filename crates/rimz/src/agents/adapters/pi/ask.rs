use serde::Deserialize;
use serde_json::Value;

use crate::agents::{AnswerActions, AnswerStep, OptionRef, QuestionAnswers, non_empty_trimmed};
use crate::pane::keys::NamedKey;
use crate::transcript::AskAnswer;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ToolDetails {
    answers: Vec<PiAskAnswer>,
    cancelled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PiAskAnswer {
    question: Option<String>,
    kind: Option<String>,
    answer: Option<String>,
    selected: Option<Vec<String>>,
    notes: Option<String>,
}

pub(super) fn answer_detail(payload: &Value) -> Option<Vec<AskAnswer>> {
    let details: ToolDetails = Deserialize::deserialize(payload.get("tool_details")?).ok()?;
    if details.cancelled {
        return None;
    }
    let answers = details
        .answers
        .into_iter()
        .filter_map(|answer| {
            let chosen = match answer.kind.as_deref()? {
                "option" | "custom" => {
                    vec![answer.answer.as_deref().and_then(non_empty_trimmed)?]
                }
                "multi" => answer
                    .selected
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|selected| non_empty_trimmed(&selected))
                    .chain(answer.answer.as_deref().and_then(non_empty_trimmed))
                    .collect(),
                _ => return None,
            };
            if chosen.is_empty() {
                return None;
            }
            Some(AskAnswer {
                question: answer.question.as_deref().and_then(non_empty_trimmed),
                chosen,
                note: answer.notes.as_deref().and_then(non_empty_trimmed),
            })
        })
        .collect::<Vec<_>>();
    (!answers.is_empty()).then_some(answers)
}

pub(super) const ANSWER_ACTIONS: AnswerActions = AnswerActions {
    permission: None,
    plan_approval: None,
    question: Some(plan_questions),
};

fn plan_questions(answers: QuestionAnswers<'_>) -> Result<Vec<AnswerStep>, String> {
    let items = answers.items();
    let mut steps = Vec::new();
    for answer in items {
        let question = answer.question();
        if answer.text().is_some() && !answer.picks().is_empty() {
            return Err("pi questionnaire answers cannot combine picks and text".to_owned());
        }
        if let Some(text) = answer.text() {
            steps.extend(std::iter::repeat_n(
                AnswerStep::Key(NamedKey::Down),
                question.options.len(),
            ));
            steps.push(AnswerStep::Paste(text.to_owned()));
            steps.push(AnswerStep::Key(NamedKey::Enter));
            continue;
        }

        if question.multi_select {
            let mut picks = answer
                .picks()
                .iter()
                .map(OptionRef::index)
                .collect::<Vec<_>>();
            picks.sort_unstable();
            let mut current = 0;
            for pick in picks {
                steps.extend(std::iter::repeat_n(
                    AnswerStep::Key(NamedKey::Down),
                    pick - current,
                ));
                steps.push(AnswerStep::Text(" ".to_owned()));
                current = pick;
            }
            steps.extend(std::iter::repeat_n(
                AnswerStep::Key(NamedKey::Down),
                question.options.len() + 1 - current,
            ));
            steps.push(AnswerStep::Key(NamedKey::Enter));
        } else {
            // QuestionAnswer guarantees a non-empty answer with at most one
            // pick on a single-select question; text was handled above.
            let [pick] = answer.picks() else {
                unreachable!("non-empty single-select answer without text has exactly one pick");
            };
            steps.extend(std::iter::repeat_n(
                AnswerStep::Key(NamedKey::Down),
                pick.index(),
            ));
            steps.push(AnswerStep::Key(NamedKey::Enter));
        }
    }
    if items.len() > 1 {
        steps.push(AnswerStep::Key(NamedKey::Enter));
    }
    Ok(steps)
}
