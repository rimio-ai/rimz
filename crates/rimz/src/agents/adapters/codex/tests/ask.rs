use serde_json::json;

use super::super::ask;
use crate::agents::{
    AnswerErr, AnswerRequest, AnswerStep, AskKind, OptionRef, PermissionDecision, PlanDecision,
    QuestionAnswer, QuestionAnswers,
};
use crate::pane::keys::NamedKey;
use crate::transcript::{AskOption, AskQuestion};

#[test]
fn taken_question_summary_uses_first_line_without_a_suffix() {
    let mut output = crate::agents::testkit::hook_output(
        &super::super::CodexAdapter,
        "PreToolUse",
        &json!({
            "session_id": "sess-1",
            "tool_name": "request_user_input",
            "tool_input": {"questions": [{"question": "Which route?\nMore context"}]}
        }),
    );
    let crate::agents::LifecycleSignal::AwaitingInput {
        detail,
        extra_questions,
        ..
    } = output.take_lifecycle().unwrap().signal
    else {
        panic!("question wait")
    };
    assert_eq!(
        (detail.as_deref(), extra_questions),
        (Some("Which route?"), 0)
    );
}

#[test]
fn async_reply_envelopes_keep_known_ids_and_suppress_legacy_prompts() {
    use crate::agents::testkit::hook_observation;
    let native_key = json!(["request_user_input_async", "call", 0]).to_string();
    for ids in [vec!["legacy", native_key.as_str()], vec!["legacy"]] {
        let replies = ids
            .iter()
            .map(|id| json!({"questionItemId":id,"answer":"Yes"}))
            .collect::<Vec<_>>();
        let prompt = format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!(replies)
        );
        let observation = hook_observation(
            &super::super::CodexAdapter,
            "UserPromptSubmit",
            &json!({"session_id":"s", "prompt":prompt}),
        )
        .unwrap();
        assert!(
            observation.prompt.is_none(),
            "reply envelope became the card prompt"
        );
        let edit = observation.ask_queue.unwrap();
        assert!(!edit.clear_all);
        assert_eq!(edit.answered.len(), ids.len() - 1);
        if let Some(answer) = edit.answered.first() {
            assert_eq!(answer.native_key, native_key);
        }
    }
}

#[test]
fn async_hook_queues_each_accepted_question_and_decodes_replies() {
    use crate::agents::testkit::hook_observation;
    let legacy = json!({"answered":[{"native_key":"first","answer":"Yes"}]});
    let edit: crate::agents::AskQueueEdit = serde_json::from_value(legacy.clone()).unwrap();
    assert!(!edit.clear_all);
    assert_eq!(serde_json::to_value(edit).unwrap(), legacy);
    let payload = json!({"session_id":"01a0ebeb-6ef5-7fe1-ae29-b1dd960bf58e","turn_id":"01a0ebec-0d08-7412-9982-6e0b75039794","hook_event_name":"PostToolUse","tool_name":"request_user_input_async","tool_input":{"questions":[{"title":"Which format do you prefer for brief updates?","options":["Bullet points","Short paragraph"]},{"title":"How much detail should I include in routine replies?","options":["Minimal","Moderate","Detailed"]}]},"tool_response":"{\"accepted\":true}","tool_use_id":"call_f5WQLmsqAVg8rlqr4fedugbj"});
    let observation =
        hook_observation(&super::super::CodexAdapter, "PostToolUse", &payload).unwrap();
    let value = serde_json::to_value(observation).unwrap();
    assert_eq!(value["ask_queue"]["queued"].as_array().unwrap().len(), 2);
    assert_eq!(
        value["ask_queue"]["queued"][0]["native_key"],
        "[\"request_user_input_async\",\"call_f5WQLmsqAVg8rlqr4fedugbj\",0]"
    );
    assert_eq!(
        value["ask_queue"]["queued"][0]["question"]["options"][1],
        "Short paragraph"
    );
    let sol = json!({"session_id":"01a0ebc7-9462-73d3-95a7-cc4b47d87fd0","tool_name":"request_user_input_async","tool_use_id":"call_SiRQhM2aUzaTDnaC7apJsjBT","tool_input":{"questions":[{"title":"What would you like me to do after you capture the state?","options":["Stop after the wait","Continue with a task you send"]}]},"tool_response":"{\"accepted\":true}"});
    let sol = hook_observation(&super::super::CodexAdapter, "PostToolUse", &sol)
        .unwrap()
        .ask_queue
        .unwrap();
    assert_eq!(sol.queued.len(), 1);
    assert_eq!(
        sol.queued[0].native_key,
        "[\"request_user_input_async\",\"call_SiRQhM2aUzaTDnaC7apJsjBT\",0]"
    );
    assert_eq!(
        sol.queued[0]
            .question
            .options
            .iter()
            .map(|option| option.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Stop after the wait", "Continue with a task you send"]
    );
    let prompt = "<send_user_message_question_reply>\n[{\"answer\":\"Bullet points\",\"question\":\"Which format do you prefer for brief updates?\",\"questionItemId\":\"[\\\"request_user_input_async\\\",\\\"call_f5WQLmsqAVg8rlqr4fedugbj\\\",0]\"}]\n</send_user_message_question_reply>";
    let value = serde_json::to_value(
        hook_observation(
            &super::super::CodexAdapter,
            "UserPromptSubmit",
            &json!({"session_id":"s", "prompt":prompt}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(value["ask_queue"]["answered"][0]["answer"], "Bullet points");
    assert_eq!(
        value["ask_queue"]["answered"][0]["native_key"],
        "[\"request_user_input_async\",\"call_f5WQLmsqAVg8rlqr4fedugbj\",0]"
    );
    assert!(value["prompt"].is_null());
    let mut text_only = payload.clone();
    text_only["tool_input"] = json!({"questions":[{"title":"Explain?"}]});
    let value = serde_json::to_value(
        hook_observation(&super::super::CodexAdapter, "PostToolUse", &text_only).unwrap(),
    )
    .unwrap();
    assert_eq!(
        value["ask_queue"]["queued"][0]["question"]["question"],
        "Explain?"
    );
    for response in [json!("{\"accepted\":false}"), json!(null)] {
        text_only["tool_response"] = response;
        let value = serde_json::to_value(
            hook_observation(&super::super::CodexAdapter, "PostToolUse", &text_only).unwrap(),
        )
        .unwrap();
        assert!(value["ask_queue"].is_null());
    }
    let value = serde_json::to_value(
        hook_observation(
            &super::super::CodexAdapter,
            "UserPromptSubmit",
            &json!({"session_id":"s","prompt":"ordinary prompt"}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(value["ask_queue"]["clear_all"], true);
    assert!(!value["prompt"].is_null());
    assert!(!value["task"].is_null());
}

#[test]
fn question_detail_normalizes_verified_codex_schema() {
    let questions = ask::question_detail(
        "request_user_input",
        &json!({
            "questions": [
                {
                    "id": "path",
                    "header": "Migration",
                    "question": " Pick a path? ",
                    "options": [
                        { "label": " Blue ", "description": " Safer " },
                        { "label": "Green", "description": "" }
                    ]
                },
                {
                    "id": "notify",
                    "header": " Notify users ",
                    "multiSelect": true,
                    "options": [{ "label": "Email" }]
                }
            ]
        }),
    )
    .expect("structured questions");

    assert_eq!(questions[0].question, "Pick a path?");
    assert_eq!(questions[0].options[0].label, "Blue");
    assert_eq!(
        questions[0].options[0].description.as_deref(),
        Some("Safer")
    );
    assert_eq!(questions[0].options[1].description, None);
    assert_eq!(questions[1].question, "Notify users");
    assert!(questions[1].multi_select);
    assert!(!questions[0].has_option_previews);
}

#[test]
fn blocking_answer_reads_the_json_string_codex_sends() {
    // Captured from a live Codex 0.171.0 PostToolUse.
    let payload = json!({
        "session_id": "01a206fb-604e-7f92-9ea5-d6eab4e4e012",
        "hook_event_name": "PostToolUse",
        "tool_name": "request_user_input",
        "tool_input": {"questions": [
            {"id": "path", "header": "Migration", "question": "Pick a path?", "options": [
                {"label": "Blue", "description": "Safer rollout"},
                {"label": "Green", "description": "Faster rollout"}
            ]},
            {"id": "notify", "header": "Notify", "question": "Notify users?", "options": [
                {"label": "Email", "description": "Send email"},
                {"label": "Slack", "description": "Post to Slack"}
            ]}
        ]},
        "tool_response": "{\"answers\":{\"notify\":{\"answers\":[\"Slack\"]},\"path\":{\"answers\":[\"Blue\"]}}}",
        "tool_use_id": "call_probe1"
    });
    let output =
        crate::agents::testkit::hook_output(&super::super::CodexAdapter, "PostToolUse", &payload);
    let answers = output.native_answers().expect("native answers");

    assert_eq!(answers[0].question.as_deref(), Some("Pick a path?"));
    assert_eq!(answers[0].chosen, vec!["Blue"]);
    assert_eq!(answers[1].question.as_deref(), Some("Notify users?"));
    assert_eq!(answers[1].chosen, vec!["Slack"]);

    let post = |tool_response: serde_json::Value| super::super::payloads::CodexPostToolUse {
        tool_name: Some("request_user_input".to_owned()),
        tool_input: Some(payload["tool_input"].clone()),
        tool_response: Some(tool_response),
        ..Default::default()
    };
    let noted = ask::answer_detail(&post(json!(
        r#"{"answers":{"path":{"answers":["Blue","user_note: gradual"]},"notify":{"answers":["user_note: Pager"]}}}"#
    )))
    .expect("noted answers");
    assert_eq!(
        (noted[0].chosen.as_slice(), noted[0].note.as_deref()),
        (["Blue".to_owned()].as_slice(), Some("gradual"))
    );
    assert_eq!(
        (noted[1].chosen.as_slice(), noted[1].note.as_deref()),
        (["Pager".to_owned()].as_slice(), None)
    );
    for unanswered in [
        json!(r#"{"answers":{}}"#),
        json!(r#"{"answers":{"path":{"answers":[]}}}"#),
        json!("not json"),
        json!({"answers": {"path": {"answers": ["Blue"]}}}),
    ] {
        assert_eq!(
            ask::answer_detail(&post(unanswered.clone())),
            None,
            "{unanswered}"
        );
    }
}

#[test]
fn submitted_prompt_answer_trims_and_caps_native_plan_reply() {
    let long = format!("  {}  ", "x".repeat(1_100));
    let answers = ask::submitted_prompt_answer(&long).expect("submitted prompt");
    assert_eq!(answers[0].chosen[0].chars().count(), 1_000);
    assert!(ask::submitted_prompt_answer("   ").is_none());
}

#[test]
fn plan_and_single_select_answer_steps_match_codex_01443() {
    assert_eq!(
        ask::ANSWER_ACTIONS
            .plan("codex", &AnswerRequest::PlanApproval(PlanDecision::Approve))
            .unwrap(),
        vec![AnswerStep::Key(NamedKey::Enter)]
    );

    let questions = vec![
        question("First?", &["A", "B"]),
        question("Second?", &["X", "Y", "Z"]),
    ];
    let answers = vec![
        pick_answer(&questions[0], &[1], None),
        pick_answer(&questions[1], &[2], None),
    ];
    let request = AnswerRequest::Question(QuestionAnswers::new(&questions, &answers).unwrap());
    assert_eq!(
        ask::ANSWER_ACTIONS.plan("codex", &request).unwrap(),
        vec![
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Enter),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Down),
            AnswerStep::Key(NamedKey::Enter),
        ]
    );
}

#[test]
fn answer_rejects_unverified_codex_interactions() {
    let mut multi = question("Many?", &["A", "B"]);
    multi.multi_select = true;
    let multi_questions = vec![multi];
    let multi_answers = vec![pick_answer(&multi_questions[0], &[0, 1], None)];
    assert_invalid(
        ask::ANSWER_ACTIONS.plan(
            "codex",
            &AnswerRequest::Question(
                QuestionAnswers::new(&multi_questions, &multi_answers).unwrap(),
            ),
        ),
        "multi-select questions require the Codex pane",
    );

    let free_questions = vec![question("Explain?", &["A", "B"])];
    let free_answers = vec![pick_answer(&free_questions[0], &[], Some("custom"))];
    assert_invalid(
        ask::ANSWER_ACTIONS.plan(
            "codex",
            &AnswerRequest::Question(QuestionAnswers::new(&free_questions, &free_answers).unwrap()),
        ),
        "free-text question answers require the Codex pane",
    );

    for custom_label in ["Other", "None of the above"] {
        let other_questions = vec![question("Other?", &["A", custom_label])];
        let other_answers = vec![pick_answer(&other_questions[0], &[1], None)];
        assert_invalid(
            ask::ANSWER_ACTIONS.plan(
                "codex",
                &AnswerRequest::Question(
                    QuestionAnswers::new(&other_questions, &other_answers).unwrap(),
                ),
            ),
            "custom free-text options require the Codex pane",
        );
    }

    assert_eq!(
        ask::ANSWER_ACTIONS.plan(
            "codex",
            &AnswerRequest::Permission(PermissionDecision::Allow)
        ),
        Err(AnswerErr::Unsupported {
            kind: "codex",
            ask_kind: AskKind::Permission,
        })
    );
}

fn pick_answer<'a>(q: &'a AskQuestion, picks: &[usize], text: Option<&str>) -> QuestionAnswer<'a> {
    let refs = picks
        .iter()
        .map(|&index| OptionRef::from_question(q, index).unwrap())
        .collect();
    QuestionAnswer::new(q, refs, text.map(str::to_owned)).unwrap()
}

fn question(text: &str, labels: &[&str]) -> AskQuestion {
    AskQuestion {
        question: text.to_owned(),
        options: labels
            .iter()
            .map(|label| AskOption::from((*label).to_owned()))
            .collect(),
        multi_select: false,
        has_option_previews: false,
    }
}

fn assert_invalid(result: Result<Vec<AnswerStep>, AnswerErr>, expected: &str) {
    let AnswerErr::Invalid(message) = result.expect_err("interaction must be rejected") else {
        panic!("expected Invalid");
    };
    assert_eq!(message, expected);
}
