use super::*;

use crate::agents::{
    AnswerErr, AnswerRequest, AnswerStep, OptionRef, PermissionDecision, PlanDecision,
    QuestionAnswer, QuestionAnswers,
};
use crate::pane::keys::NamedKey;
use crate::transcript::{AskAnswer, AskOption, AskQuestion};

fn ask_payload() -> Value {
    json!({
        "session_id": "sess-1",
        "tool_call_id": "ask-call",
        "tool_name": "ask_user_question",
        "tool_input": {
            "questions": [{
                "question": "Which route?",
                "options": [
                    { "label": "Safe", "description": "Stage it" },
                    { "label": "Fast", "description": "Ship it" }
                ]
            }]
        }
    })
}

#[test]
fn taken_questionnaire_summary_uses_first_question_and_extra_count() {
    let mut payload = ask_payload();
    payload["tool_input"]["questions"] = json!([
        {"question": "Which route?\nMore context"}, {"question": "When?"}
    ]);
    let mut output = decode("tool_call", &payload);
    let LifecycleSignal::AwaitingInput {
        detail,
        extra_questions,
        ..
    } = output.take_lifecycle().unwrap().signal
    else {
        panic!("question wait")
    };
    assert_eq!(
        (detail.as_deref(), extra_questions),
        (Some("Which route?"), 1)
    );
}

#[test]
fn taken_dialog_summary_keeps_its_title() {
    let mut output = decode(
        "ui_prompt_start",
        &json!({
            "session_id": "sess-1", "ui_prompt_title": "  Allow this?  ",
            "ui_prompt_id": "ui_prompt:1", "has_ui": true
        }),
    );
    let LifecycleSignal::AwaitingInput {
        detail,
        extra_questions,
        ..
    } = output.take_lifecycle().unwrap().signal
    else {
        panic!("dialog wait")
    };
    assert_eq!(
        (detail.as_deref(), extra_questions),
        (Some("Allow this?"), 0)
    );
}

fn ask_question(option_count: usize, multi_select: bool, has_option_previews: bool) -> AskQuestion {
    AskQuestion {
        question: "Choose?".to_owned(),
        options: (0..option_count)
            .map(|index| AskOption::from(format!("Option {index}")))
            .collect(),
        multi_select,
        has_option_previews,
    }
}

#[test]
fn questionnaire_opens_only_with_ui_and_closes_on_tool_end() {
    assert_eq!(
        signal("tool_call", &ask_payload()),
        Some(LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: Some("Which route?".to_owned()),
            native_key: Some("ask-call".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        })
    );
    assert_eq!(
        decode("tool_call", &ask_payload()).class(),
        AgentHookClass::AwaitingUser
    );

    // Pi runs ordinary tools unasked, so only the rpiv questionnaire blocks.
    assert_eq!(
        decode(
            "tool_call",
            &json!({ "session_id": "sess-1", "tool_name": "bash" }),
        )
        .class(),
        AgentHookClass::Unknown
    );

    // A headless call has no pane UI to answer in and must not strand a
    // waiting row.
    let mut headless = ask_payload();
    headless["has_ui"] = json!(false);
    assert_eq!(signal("tool_call", &headless), None);
    assert_eq!(
        decode("tool_call", &headless).class(),
        AgentHookClass::Unknown
    );

    // The matching tool end clears the wait, carrying the same native key.
    assert_eq!(
        signal(
            "tool_execution_end",
            &json!({
                "session_id": "sess-1",
                "tool_call_id": "ask-call",
                "tool_name": "ask_user_question",
                "tool_details": { "answers": [], "cancelled": true }
            }),
        ),
        Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: Some("ask_user_question".to_owned()),
            native_key: Some("ask-call".to_owned()),
            turn_id: None,
        })
    );
}

#[test]
fn question_detail_carries_the_rpiv_preview_policy() {
    // Schema normalization itself belongs to `agents::question`; pi only picks
    // the preview policy, under which a non-empty string preview counts and an
    // empty one does not.
    let questions = decode(
        "tool_call",
        &json!({
            "tool_name": "ask_user_question",
            "tool_input": {
                "questions": [{
                    "question": "Which route?",
                    "options": [
                        { "label": "Safe", "description": "Stage the rollout", "preview": "## Staged" },
                        { "label": "Fast", "preview": "" }
                    ],
                    "multiSelect": true
                }]
            }
        }),
    )
    .questions()
    .to_vec();
    assert_eq!(
        questions,
        vec![AskQuestion {
            question: "Which route?".to_owned(),
            options: vec![
                AskOption {
                    label: "Safe".to_owned(),
                    description: Some("Stage the rollout".to_owned()),
                    caution: None,
                },
                AskOption::from("Fast".to_owned()),
            ],
            multi_select: true,
            has_option_previews: true,
        }]
    );

    for payload in [
        json!({ "tool_name": "bash", "tool_input": {} }),
        json!({ "tool_name": "ask_user_question", "tool_input": { "questions": "bad" } }),
        json!({
            "tool_name": "ask_user_question",
            "tool_input": { "questions": [{ "question": " ", "options": [] }] }
        }),
        json!({
            "tool_name": "ask_user_question",
            "has_ui": false,
            "tool_input": {
                "questions": [{ "question": "Hidden?", "options": [] }]
            }
        }),
    ] {
        assert!(
            decode("tool_call", &payload).questions().is_empty(),
            "payload {payload}"
        );
    }
}

#[test]
fn multi_answer_keeps_picks_and_typed_text() {
    for (selected, answer, expected) in [
        (json!([]), json!(" text "), vec!["text"]),
        (
            json!([" a ", "b", " "]),
            json!(" text "),
            vec!["a", "b", "text"],
        ),
        (json!(["a", "b"]), Value::Null, vec!["a", "b"]),
        (json!([]), json!(" "), vec![]),
    ] {
        let hook = decode(
            "tool_execution_end",
            &json!({
                "tool_name": "ask_user_question",
                "tool_details": {"answers": [{
                    "kind": "multi", "selected": selected, "answer": answer
                }]}
            }),
        );
        let chosen = hook
            .native_answers()
            .and_then(|answers| answers.first())
            .map(|answer| answer.chosen.clone())
            .unwrap_or_default();
        assert_eq!(chosen, expected);
    }
}

#[test]
fn native_answer_detail_maps_rpiv_2_answer_kinds() {
    let answers = decode(
        "tool_execution_end",
        &json!({
            "tool_name": "ask_user_question",
            "tool_details": {
                "answers": [
                    {
                        "questionIndex": 0,
                        "question": "  Route?  ",
                        "kind": "option",
                        "answer": "  Safe  ",
                        "notes": "  gradual  "
                    },
                    {
                        "questionIndex": 1,
                        "question": "Name?",
                        "kind": "custom",
                        "answer": "  Canary  "
                    },
                    {
                        "questionIndex": 2,
                        "question": "Discuss?",
                        "kind": "chat",
                        "answer": "localized label"
                    },
                    {
                        "questionIndex": 3,
                        "question": "Checks?",
                        "kind": "multi",
                        "answer": null,
                        "selected": ["  Unit  ", "Integration"]
                    },
                    {
                        "questionIndex": 4,
                        "question": "Skipped?",
                        "kind": "custom",
                        "answer": null
                    }
                ],
                "cancelled": false
            }
        }),
    )
    .native_answers()
    .map(<[_]>::to_vec)
    .expect("answer detail");
    assert_eq!(
        answers,
        vec![
            AskAnswer {
                question: Some("Route?".to_owned()),
                chosen: vec!["Safe".to_owned()],
                note: Some("gradual".to_owned()),
            },
            AskAnswer {
                question: Some("Name?".to_owned()),
                chosen: vec!["Canary".to_owned()],
                note: None,
            },
            AskAnswer {
                question: Some("Checks?".to_owned()),
                chosen: vec!["Unit".to_owned(), "Integration".to_owned()],
                note: None,
            },
        ]
    );

    assert_eq!(
        decode(
            "tool_execution_end",
            &json!({
                "tool_name": "ask_user_question",
                "tool_details": {
                    "answers": [{
                        "question": "Partially answered?",
                        "kind": "option",
                        "answer": "Yes"
                    }],
                    "cancelled": true
                }
            }),
        )
        .native_answers(),
        None,
        "cancelling after a partial answer must not record that answer"
    );
}

fn build_answer<'a>(
    question: &'a AskQuestion,
    picks: &[usize],
    text: Option<&str>,
) -> QuestionAnswer<'a> {
    let refs = picks
        .iter()
        .map(|&index| OptionRef::from_question(question, index).unwrap())
        .collect();
    QuestionAnswer::new(question, refs, text.map(str::to_owned)).unwrap()
}

#[test]
fn answer_drives_single_multi_and_free_text() {
    let plan = |question: AskQuestion, picks: &[usize], text: Option<&str>| {
        let questions = [question];
        let answers = [build_answer(&questions[0], picks, text)];
        let request = AnswerRequest::Question(QuestionAnswers::new(&questions, &answers).unwrap());
        PiAdapter
            .answer_actions()
            .plan("pi", &request)
            .expect("answer plan")
    };

    assert_eq!(
        plan(ask_question(3, false, false), &[2], None),
        vec![
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Enter),
        ]
    );

    assert_eq!(
        plan(ask_question(2, false, true), &[1], None),
        vec![
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Enter),
        ]
    );

    // Every question shape carries the free-text row after its options.
    for (multi_select, has_option_previews) in [(false, false), (true, false), (false, true)] {
        assert_eq!(
            plan(
                ask_question(2, multi_select, has_option_previews),
                &[],
                Some("Use a canary"),
            ),
            vec![
                AnswerStep::Key(NamedKey::Down),
                AnswerStep::Key(NamedKey::Down),
                AnswerStep::Paste("Use a canary".to_owned()),
                AnswerStep::Key(NamedKey::Enter),
            ],
            "multi_select={multi_select}, has_option_previews={has_option_previews}",
        );
    }

    // Synthesized extension dialogs have zero options: zero Downs before paste.
    assert_eq!(
        plan(ask_question(0, false, false), &[], Some("yes")),
        vec![
            AnswerStep::Paste("yes".to_owned()),
            AnswerStep::Key(NamedKey::Enter),
        ]
    );

    // Multi-select toggles in ascending order, then walks to submit.
    assert_eq!(
        plan(ask_question(4, true, false), &[2, 0], None),
        vec![
            AnswerStep::Text(" ".to_owned()),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Text(" ".to_owned()),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Enter),
        ]
    );

    // A multi-question ask needs one extra Enter to submit the whole form.
    let questions = [ask_question(2, false, false), ask_question(2, false, false)];
    let answers = [
        build_answer(&questions[0], &[1], None),
        build_answer(&questions[1], &[], Some("Custom")),
    ];
    let request = AnswerRequest::Question(QuestionAnswers::new(&questions, &answers).unwrap());
    assert_eq!(
        PiAdapter
            .answer_actions()
            .plan("pi", &request)
            .expect("answer plan"),
        vec![
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Enter),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Paste("Custom".to_owned()),
            AnswerStep::Key(NamedKey::Enter),
            AnswerStep::Key(NamedKey::Enter),
        ]
    );
}

#[test]
fn answer_actions_refuse_menu_kinds_and_combined_answers() {
    let questions = [ask_question(2, false, false)];
    assert_eq!(
        PiAdapter
            .answer_actions()
            .plan("pi", &AnswerRequest::Permission(PermissionDecision::Allow)),
        Err(AnswerErr::Unsupported {
            kind: "pi",
            ask_kind: AskKind::Permission,
        })
    );
    assert_eq!(
        PiAdapter
            .answer_actions()
            .plan("pi", &AnswerRequest::PlanApproval(PlanDecision::Approve)),
        Err(AnswerErr::Unsupported {
            kind: "pi",
            ask_kind: AskKind::PlanApproval,
        })
    );
    let combined = [build_answer(&questions[0], &[0], Some("Custom"))];
    let request = AnswerRequest::Question(QuestionAnswers::new(&questions, &combined).unwrap());
    assert_eq!(
        PiAdapter.answer_actions().plan("pi", &request),
        Err(AnswerErr::Invalid(
            "pi questionnaire answers cannot combine picks and text".to_owned()
        ))
    );
}

/// Pi 0.84.4 `ui_prompt_start`/`ui_prompt_end` bracket every extension dialog
/// the RimZ extension forwards (in-turn, TUI, outside the questionnaire).
#[test]
fn extension_dialog_waits_until_its_own_prompt_end() {
    use crate::agents::AgentStatus;
    use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step};

    let start = json!({
        "session_id": "sess-1",
        "ui_prompt_id": "ui_prompt:1",
        "ui_prompt_kind": "select",
        "ui_prompt_title": "  Allow rm -rf build?  ",
        "has_ui": true
    });
    let opened = decode("ui_prompt_start", &start);
    assert_eq!(opened.class(), AgentHookClass::AwaitingUser);
    assert!(opened.questions().is_empty());
    assert_eq!(opened.ask_detail(), Some("Allow rm -rf build?"));
    let wait = opened.lifecycle().expect("wait").signal.clone();
    assert_eq!(
        wait,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: Some("Allow rm -rf build?".to_owned()),
            native_key: Some("ui_prompt:1".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    let mut headless = start.clone();
    headless["has_ui"] = json!(false);
    assert_eq!(signal("ui_prompt_start", &headless), None);
    assert_eq!(
        decode("ui_prompt_start", &headless).class(),
        AgentHookClass::Unknown
    );

    let running = LifecycleState {
        status: AgentStatus::Running,
        phase: TurnPhase::Reasoning,
        compacting: false,
    };
    let waiting = step(Some(&running), None, PriorTurnIds::default(), &wait).next;
    assert_eq!(waiting.status, AgentStatus::Waiting);

    // A parallel sibling tool finishing keeps the dialog's wait open.
    let sibling = observe(
        "tool_execution_end",
        &json!({ "session_id": "sess-1", "tool_call_id": "call-2", "tool_name": "read" }),
    );
    assert_eq!(
        step(
            Some(&waiting),
            Some("ui_prompt:1"),
            PriorTurnIds::default(),
            &sibling.signal
        )
        .next
        .status,
        AgentStatus::Waiting
    );

    let end = decode(
        "ui_prompt_end",
        &json!({ "session_id": "sess-1", "ui_prompt_id": "ui_prompt:1" }),
    );
    assert!(end.records_progress());
    let closed = end.lifecycle().expect("close").signal.clone();
    assert!(matches!(
        closed,
        LifecycleSignal::ToolUsed { name: None, .. }
    ));
    let resumed = step(
        Some(&waiting),
        Some("ui_prompt:1"),
        PriorTurnIds::default(),
        &closed,
    );
    assert_eq!(resumed.next.status, AgentStatus::Running);
    assert!(resumed.waiting_cleared);
}

#[test]
fn tool_call_ask_ignores_ui_prompt_title() {
    let decoded = decode(
        "tool_call",
        &json!({
            "session_id": "sess-1",
            "tool_call_id": "ask-call",
            "tool_name": "ask_user_question",
            "has_ui": true,
            "ui_prompt_title": "Should not leak"
        }),
    );
    assert_eq!(decoded.class(), AgentHookClass::AwaitingUser);
    assert!(decoded.questions().is_empty());
    assert_eq!(decoded.ask_detail(), None);
    assert_eq!(
        decoded.lifecycle().map(|obs| obs.signal.clone()),
        Some(LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: None,
            detail: None,
            native_key: Some("ask-call".to_owned()),
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        })
    );
}
