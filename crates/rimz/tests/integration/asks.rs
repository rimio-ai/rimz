use serde_json::json;

#[cfg(unix)]
use crate::common::path_with_front;
use crate::common::{CommandTimeoutExt, Env, permission_payload, tmux_pane};
use rimz::agents::{AgentState, AgentStatus, AskKind, OpenAsk};
use rimz::ids::AskId;
use rimz::transcript::{AskOption, AskQuestion, TranscriptEntry, TranscriptKind};

const QUESTION_CONTEXT: &str = concat!(
    "A staged rollout limits the blast radius.\n\n",
    "It also leaves time to observe each stage."
);

mod raised;

#[test]
fn codex_auto_review_hides_list_but_preserves_explicit_ask() {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal, PermissionMode, ToolEffect};
    use rimz::store::event::EventEnvelope;

    for age in [10, 61] {
        let env = Env::new();
        env.record(&env.project_root);
        let ask_id = AskId::new();
        let mut observation = AgentLifecycleObservation::new(
            Some("review".into()),
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Permission,
                ask_id: Some(ask_id.clone()),
                detail: Some("shell: cargo test".to_owned()),
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
        );
        observation.launch.mode = Some(PermissionMode::Auto);
        observation.worktree_path = Some(env.project_root.display().to_string());
        let workspace = env.resolve_workspace(&env.project_root);
        let mut event = EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            workspace.session_name,
            "codex",
            "PermissionRequest",
            &observation,
        );
        event.timestamp = jiff::Timestamp::now() - std::time::Duration::from_secs(age);
        env.store().append_event(&event).unwrap();
        let mut transcript_ask = TranscriptEntry::new(
            event.timestamp,
            rimz::ids::AgentKind::new_unchecked("codex"),
            "review".into(),
            TranscriptKind::Ask,
            "shell: cargo test".to_owned(),
        );
        transcript_ask.id = Some(ask_id.clone());
        rimz::transcript::append(env.store().paths(), &transcript_ask).unwrap();
        let output = env
            .rimz()
            .args(["asks", "--json"])
            .bounded_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let asks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            asks.as_array().unwrap().len(),
            usize::from(age >= 60),
            "{asks}"
        );
        let output = env.rimz().args(["asks"]).bounded_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.contains("cargo test"), age >= 60, "{stdout}");
        let output = env
            .rimz()
            .args(["asks", "show", "@codex", "--json"])
            .bounded_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let ask: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(ask["ask_id"], ask_id.as_str());
        assert_eq!(ask["kind"], "permission");
        let output = env
            .rimz()
            .args(["answer", "@codex"])
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("can only be answered in its pane"),
            "{output:?}"
        );
        let output = env
            .rimz()
            .args(["agents", "show", "@codex", "--json"])
            .bounded_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let shown: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            shown["agent"]["status"],
            if age >= 60 { "waiting" } else { "running" }
        );
        assert_eq!(!shown["agent"]["ask"].is_null(), age >= 60, "{shown}");
        assert_eq!(!shown["ask"].is_null(), age >= 60, "{shown}");
        let output = env
            .rimz()
            .args(["agents", "show", "@codex"])
            .bounded_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.contains("  waiting:"), age >= 60, "{stdout}");
        let snapshot = env.store().snapshot_cached().unwrap();
        let source = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id == "review")
            .unwrap();
        assert_eq!(source.status, AgentStatus::Waiting);
        assert!(source.is_awaiting_input());
        observation.signal = LifecycleSignal::ToolUsed {
            name: Some("shell".to_owned()),
            effect: ToolEffect::Observed,
            native_key: None,
            turn_id: None,
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "rimz-test",
                "codex",
                "PostToolUse",
                &observation,
            ))
            .unwrap();
        let snapshot = env.store().snapshot_cached().unwrap();
        let source = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id == "review")
            .unwrap();
        assert_eq!(source.status, AgentStatus::Running);
        assert!(source.open_ask.is_none());
    }
}

#[test]
fn human_question_routes_and_missing_selector_show_options() {
    let env = Env::new();
    env.record(&env.project_root);
    assert!(
        env.run_hook("claude", &question_payload(&env))
            .status
            .success()
    );
    let output = env.rimz().args(["asks"]).bounded_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1 safe · 2 fast"), "{stdout}");
    assert!(!stdout.contains("ask_"), "{stdout}");
    assert!(stdout.contains("<1|2>"), "{stdout}");
    let output = env
        .rimz()
        .args(["answer", "@claude"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("1=safe, 2=fast"), "{stderr}");
    assert!(stderr.contains("rimz answer"), "{stderr}");
}

#[test]
fn missing_plan_answer_quotes_the_plan_body() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "plan-preview",
        "tool_name": "ExitPlanMode",
        "tool_input": { "plan": "\nImplement the safe route\nThen verify" }
    });
    assert!(
        env.run_hook("claude", &payload.to_string())
            .status
            .success()
    );
    let output = env
        .rimz()
        .args(["answer", "@claude"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("asks \"Implement the safe route\": 1=approve"),
        "{stderr}"
    );
    assert!(!stderr.contains("Requesting plan approval:"), "{stderr}");
}

#[test]
fn missing_free_text_answer_has_no_options_tail() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "free-text",
        "tool_name": "AskUserQuestion",
        "tool_input": { "questions": [{ "question": "Why?", "options": [] }] }
    });
    assert!(
        env.run_hook("claude", &payload.to_string())
            .status
            .success()
    );
    let output = env
        .rimz()
        .args(["answer", "@claude"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("asks \"Why?\"\n"), "{stderr}");
    assert!(stderr.contains("--text \"<answer>\""), "{stderr}");
}

#[test]
fn permission_duplicate_picks_keep_the_duplicate_error() {
    let env = Env::new();
    env.record(&env.project_root);
    assert!(
        env.run_hook("claude", &permission_payload("Bash"))
            .status
            .success()
    );
    let output = env
        .rimz()
        .args(["answer", "@claude", "allow,allow"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("an option can be selected only once"),
        "{stderr}"
    );
    assert!(!stderr.contains("only `allow`"), "{stderr}");
}

#[test]
fn permission_json_answer_count_keeps_the_count_error() {
    let env = Env::new();
    env.record(&env.project_root);
    assert!(
        env.run_hook("claude", &permission_payload("Bash"))
            .status
            .success()
    );
    let path = env.home_root.join("answers.json");
    std::fs::write(&path, "[{},{}]").unwrap();
    let output = env
        .rimz()
        .args(["answer", "@claude", "--json"])
        .arg(&path)
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("expected 1 JSON answer objects, got 2"),
        "{stderr}"
    );
    assert!(!stderr.contains("only `allow`"), "{stderr}");
}

#[test]
fn permission_show_labels_summary_and_pane_actions() {
    let env = Env::new();
    env.record(&env.project_root);
    assert!(
        env.run_hook("claude", &permission_payload("Bash"))
            .status
            .success()
    );
    let output = env
        .rimz()
        .args(["asks", "show", "@claude"])
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    for text in [
        "summary (the pane shows the full tool call):",
        "deny and persistent grants",
        "rimz agents focus",
        "answer here:",
    ] {
        assert!(stdout.contains(text), "{stdout}");
    }
}

#[test]
fn human_table_routes_all_ask_kinds_and_child_to_root() {
    let env = Env::new();
    env.record(&env.project_root);
    assert!(
        env.run_hook("claude", &question_payload(&env))
            .status
            .success()
    );
    for (pane, payload) in [
        (
            "%8",
            json!({"hook_event_name":"PreToolUse","session_id":"plan","tool_name":"ExitPlanMode","tool_input":{"plan":"Implement the safe route"}}),
        ),
        (
            "%9",
            json!({"hook_event_name":"PermissionRequest","session_id":"permission","tool_name":"Bash","tool_input":{"command":"cargo test"}}),
        ),
        (
            "%10",
            json!({"hook_event_name":"SessionStart","session_id":"parent"}),
        ),
        (
            "%10",
            json!({"hook_event_name":"SubagentStart","session_id":"parent","agent_id":"child","subagent_type":"Explore"}),
        ),
        (
            "%10",
            json!({"hook_event_name":"PermissionRequest","session_id":"parent","agent_id":"child","tool_name":"Bash","tool_input":{"command":"cargo test"}}),
        ),
    ] {
        assert!(
            env.run_installed_hook_in_pane("claude", &payload.to_string(), &[("TMUX_PANE", pane)])
                .status
                .success()
        );
    }
    for payload in [
        json!({"hook_event_name":"PostToolUse","session_id":"codex","tool_name":"request_user_input_async","tool_use_id":"async","tool_response":"{\"accepted\":true}","tool_input":{"questions":[{"title":"Which branch?","options":["main","dev"]}]}}),
        json!({"hook_event_name":"PermissionRequest","session_id":"codex","tool_name":"shell","tool_input":{"command":"pwd"}}),
    ] {
        assert!(
            env.run_installed_hook_in_pane("codex", &payload.to_string(), &[("TMUX_PANE", "%11")])
                .status
                .success()
        );
    }
    let asks = listed_asks(&env);
    assert_eq!(asks.as_array().unwrap().len(), 6);
    let child_id = asks
        .as_array()
        .unwrap()
        .iter()
        .find(|ask| ask["agent"]["name"] == "Explore")
        .unwrap()["ask_id"]
        .as_str()
        .unwrap();
    let child_id = &format!("ask_{}", &child_id[child_id.len() - 8..]);
    let output = env.rimz().args(["asks"]).bounded_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("AGENT"), "{stdout}");
    for text in [
        "1 safe · 2 fast",
        "Implement the safe route",
        "→ rimz agents focus",
        "Shift+Left",
        "Explore (via",
        child_id,
    ] {
        assert!(stdout.contains(text), "{stdout}");
    }
    for text in ["Requesting plan approval:", "  1 allow", "  1 approve"] {
        assert!(!stdout.contains(text), "{stdout}");
    }
    assert_eq!(stdout.matches("ask_").count(), 1, "{stdout}");
}

#[test]
fn not_asking_and_unknown_id_share_wording_but_keep_exit_codes() {
    let env = Env::new();
    env.record(&env.project_root);
    assert!(
        env.run_hook(
            "claude",
            &json!({"hook_event_name":"SessionStart", "session_id":"idle"}).to_string()
        )
        .status
        .success()
    );
    for target in ["@claude", "ask_0000000000000000", "ask_00000000"] {
        let shown = env
            .rimz()
            .args(["asks", "show", target])
            .bounded_output()
            .unwrap();
        let answered = env
            .rimz()
            .args(["answer", target])
            .bounded_output()
            .unwrap();
        assert_eq!(shown.status.code(), Some(1));
        assert_eq!(answered.status.code(), Some(2));
        assert_eq!(shown.stderr, answered.stderr);
    }
}

fn question_payload(env: &Env) -> String {
    let transcript_path = env.home_root.join("question-transcript.jsonl");
    let transcript = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": "2026-07-13T10:00:01Z",
        "message": {
            "role": "assistant",
            "content": [{ "type": "text", "text": QUESTION_CONTEXT }]
        }
    }))
    .expect("Claude question transcript");
    std::fs::write(&transcript_path, format!("{transcript}\n"))
        .expect("write Claude question transcript");

    serde_json::to_string(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sess-question",
        "transcript_path": transcript_path,
        "tool_name": "AskUserQuestion",
        "tool_input": {
            "questions": [{
                "question": "Choose deployment path?",
                "options": [
                    { "label": "safe", "description": "Use staged rollout" },
                    { "label": "fast" }
                ],
                "multiSelect": false
            }]
        }
    }))
    .expect("payload")
}

fn codex_plan_payload(transcript_path: &std::path::Path) -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "Stop",
        "session_id": "sess-codex-plan",
        "turn_id": "turn-plan",
        "transcript_path": transcript_path,
        "permission_mode": "plan",
        "last_assistant_message": "Codex says:"
    }))
    .expect("Codex plan payload")
}

fn codex_question_payload() -> String {
    serde_json::to_string(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sess-codex-question",
        "tool_name": "request_user_input",
        "tool_input": {
            "questions": [
                {
                    "id": "first",
                    "question": "First?",
                    "options": [{ "label": "A" }, { "label": "B" }]
                },
                {
                    "id": "second",
                    "question": "Second?",
                    "options": [{ "label": "X" }, { "label": "Y" }, { "label": "Z" }]
                }
            ]
        }
    }))
    .expect("Codex question payload")
}

fn write_codex_plan_rollout(env: &Env) -> std::path::PathBuf {
    let path = env.home_root.join("rollout-plan.jsonl");
    std::fs::write(
        &path,
        concat!(
            r##"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","text":"# Plan\n\nShip safely."}}}"##,
            "\n",
            r#"{"timestamp":"2026-07-13T10:00:03Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-plan","last_agent_message":"Codex says:"}}"#,
            "\n",
        ),
    )
    .expect("write Codex plan rollout");
    path
}

#[test]
fn asks_stray_words_redirect_to_show() {
    let env = Env::new();
    let mut failures = Vec::new();
    for target in ["@nobody", "nobody", "ask_0123456789abcdef"] {
        let output = env.rimz().args(["asks", target]).bounded_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let expected = format!("error: did you mean `rimz asks show {target}`?");
        if output.status.code() != Some(2) || !output.stdout.is_empty() || stderr.trim() != expected
        {
            failures.push(format!("{target}: {:?}: {stderr}", output.status.code()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn asks_lists_and_shows_structured_question_json() {
    let env = Env::new();
    env.record(&env.project_root);
    let hook = env.run_hook("claude", &question_payload(&env));
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run asks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    let ask = &asks[0];
    assert!(
        ask["ask_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("ask_"))
    );
    assert_eq!(ask["kind"], "question");
    assert_eq!(ask["context"], QUESTION_CONTEXT);
    assert_eq!(ask["questions"][0]["question"], "Choose deployment path?");
    assert_eq!(ask["questions"][0]["options"][0]["label"], "safe");
    assert_eq!(ask["questions"][0]["options"][0]["mutates_trust"], false);

    let ask_id = ask["ask_id"].as_str().expect("ask id");
    assert_eq!(
        ask_id.len(),
        "ask_".len() + 16,
        "--json keeps the stored id: {ask}"
    );
    let token = format!("ask_{}", &ask_id[ask_id.len() - 8..]);
    let output = env
        .rimz()
        .args(["asks", "show", &token, "--json"])
        .bounded_output()
        .expect("show ask");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown: serde_json::Value = serde_json::from_slice(&output.stdout).expect("show json");
    assert_eq!(shown["ask_id"], ask_id);
    assert_eq!(shown["context"], QUESTION_CONTEXT);
    assert_eq!(shown["questions"][0]["options"][1]["label"], "fast");

    let output = env
        .rimz()
        .args(["asks", "show", ask_id])
        .bounded_output()
        .expect("show human ask");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown = String::from_utf8(output.stdout).expect("human ask");
    assert!(shown.starts_with(&token), "{shown}");
    assert!(!shown.contains(ask_id), "{shown}");
    assert!(
        shown.contains("▌ A staged rollout limits the blast radius."),
        "{shown}"
    );
    assert!(
        shown.contains("▌ It also leaves time to observe each stage."),
        "{shown}"
    );
    assert!(shown.contains("\n▌\n"), "{shown}");
    assert_eq!(
        shown.matches("Choose deployment path?").count(),
        1,
        "{shown}"
    );
    assert!(shown.contains("question · "), "{shown}");
}

#[test]
fn opencode_parallel_tool_keeps_the_ask_until_its_reply_or_turn_end() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut actual = Vec::new();
    for close in ["question_replied", "question_rejected", "session_idle"] {
        for payload in [
            json!({"hook_event_name":"chat_message","session_id":"ses_ask","prompt":"search"}),
            json!({
                "hook_event_name":"question_ask", "session_id":"ses_ask", "request_id":close,
                "questions":[{"question":"Which route?","options":[{"label":"Safe"}]}]
            }),
            json!({"hook_event_name":"tool_after","session_id":"ses_ask","tool_name":"webfetch"}),
        ] {
            let output = env.run_hook("opencode", &payload.to_string());
            assert!(
                output.status.success(),
                "{payload}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let asks = listed_asks(&env);
        let reserves_input = env.store().snapshot_cached().unwrap().agents[0].is_awaiting_input();
        let payload = json!({
            "hook_event_name":close, "session_id":"ses_ask", "request_id":close,
            "answers":[["Safe"]]
        });
        let output = env.run_hook("opencode", &payload.to_string());
        assert!(
            output.status.success(),
            "{payload}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        actual.push((
            asks.as_array().unwrap().len(),
            asks[0]["questions"][0]["question"].clone(),
            reserves_input,
            listed_asks(&env).as_array().unwrap().len(),
            env.store().snapshot_cached().unwrap().agents[0].is_awaiting_input(),
        ));
    }
    assert_eq!(actual, vec![(1, json!("Which route?"), true, 0, false); 3]);
}

#[test]
fn pi_parallel_sibling_completion_keeps_the_keyed_ask_open() {
    let env = Env::new();
    env.record(&env.project_root);
    let ask = serde_json::to_string(&json!({
        "hook_event_name": "tool_call",
        "session_id": "sess-pi-question",
        "tool_call_id": "ask-call",
        "tool_name": "ask_user_question",
        "has_ui": true,
        "tool_input": {
            "questions": [{
                "question": "Which route?",
                "options": [
                    { "label": "Safe", "description": "Stage it" },
                    { "label": "Fast", "description": "Ship it" }
                ]
            }]
        }
    }))
    .expect("pi ask payload");
    let output = env.run_hook("pi", &ask);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let sibling = serde_json::to_string(&json!({
        "hook_event_name": "tool_execution_end",
        "session_id": "sess-pi-question",
        "tool_call_id": "sibling-call",
        "tool_name": "bash"
    }))
    .expect("pi sibling payload");
    let output = env.run_hook("pi", &sibling);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list pi ask after sibling completion");
    assert!(output.status.success());
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    assert_eq!(asks.as_array().map(Vec::len), Some(1));
    assert_eq!(asks[0]["questions"][0]["question"], "Which route?");

    let matching = serde_json::to_string(&json!({
        "hook_event_name": "tool_execution_end",
        "session_id": "sess-pi-question",
        "tool_call_id": "ask-call",
        "tool_name": "ask_user_question",
        "tool_details": { "answers": [{ "question": "Which route?", "answer": "Safe" }] }
    }))
    .expect("pi matching payload");
    let output = env.run_hook("pi", &matching);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list pi asks after matching completion");
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        json!([])
    );
}

fn feed_claude_hook(env: &Env, payload: serde_json::Value) {
    let body = serde_json::to_string(&payload).expect("claude payload");
    let output = env.run_hook("claude", &body);
    assert!(
        output.status.success(),
        "{body}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn listed_asks(env: &Env) -> serde_json::Value {
    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list asks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("asks json")
}

/// The session's transcript, holding one assistant line and no tool result:
/// every payload below carries its path, so the resolved-call scan runs on
/// each event and only the written result can release an ask.
fn claude_transcript(env: &Env, session: &str) -> std::path::PathBuf {
    let path = env.home_root.join(format!("{session}.jsonl"));
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({
                "type": "assistant",
                "timestamp": "2026-07-13T10:00:01Z",
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "asking" }] }
            })
        ),
    )
    .expect("write Claude transcript");
    path
}

fn claude_question_hook(
    session: &str,
    transcript: &std::path::Path,
    tool_use_id: &str,
    question: &str,
) -> serde_json::Value {
    json!({
        "hook_event_name": "PreToolUse",
        "session_id": session,
        "transcript_path": transcript,
        "tool_name": "AskUserQuestion",
        "tool_use_id": tool_use_id,
        "tool_input": {
            "questions": [{
                "question": question,
                "options": [
                    { "label": "Safe", "description": "Stage it" },
                    { "label": "Fast", "description": "Ship it" }
                ],
                "multiSelect": false
            }]
        }
    })
}

fn claude_tool_hook(
    event: &str,
    session: &str,
    transcript: &std::path::Path,
    tool_use_id: &str,
    tool_name: &str,
) -> serde_json::Value {
    json!({
        "hook_event_name": event,
        "session_id": session,
        "transcript_path": transcript,
        "tool_name": tool_name,
        "tool_use_id": tool_use_id
    })
}

/// The transcript line a rejection writes: the feedback returns as the call's
/// own result, and no completion hook follows it.
fn append_rejected_tool_result(transcript: &std::path::Path, tool_use_id: &str) {
    use std::io::Write;

    let line = json!({
        "type": "user",
        "timestamp": "2026-07-13T10:00:04Z",
        "toolDenialKind": "user-rejected",
        "message": { "role": "user", "content": [{
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "is_error": true,
            "content": "The user doesn't want to proceed with this tool use. To tell you how to proceed, the user said:\nneither, read the log first"
        }]}
    });
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .expect("open Claude transcript"),
        "{line}"
    )
    .expect("append rejected tool result");
}

#[test]
fn claude_parallel_sibling_tool_keeps_the_keyed_ask_open() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = "sess-claude-question";
    let transcript = claude_transcript(&env, session);
    let feed = |payload: serde_json::Value| feed_claude_hook(&env, payload);
    let listed = || listed_asks(&env);

    feed(claude_question_hook(
        session,
        &transcript,
        "toolu_ask",
        "Which route?",
    ));
    let asks = listed();
    assert_eq!(asks.as_array().map(Vec::len), Some(1));
    assert_eq!(asks[0]["questions"][0]["question"], "Which route?");
    let ask_id = asks[0]["ask_id"].as_str().expect("ask id").to_owned();

    // Claude runs concurrency-safe tools in parallel with the question picker,
    // so both of a sibling call's edges land while the ask is unanswered. The
    // transcript holds no result for the question, so nothing releases it.
    for event in ["PreToolUse", "PostToolUse"] {
        feed(claude_tool_hook(
            event,
            session,
            &transcript,
            "toolu_read",
            "Read",
        ));
        let asks = listed();
        assert_eq!(asks.as_array().map(Vec::len), Some(1), "{event}");
        assert_eq!(asks[0]["ask_id"], ask_id.as_str(), "{event}");
    }

    feed(claude_tool_hook(
        "PostToolUse",
        session,
        &transcript,
        "toolu_ask",
        "AskUserQuestion",
    ));
    assert_eq!(listed(), json!([]));
}

/// A question rejected with typed feedback returns to the model as the call's
/// own result and fires no completion hook, so the next tool would hold the
/// ask open as a sibling. The transcript's result for the ask's own call is
/// the proof that releases it.
#[test]
fn claude_resolved_call_releases_the_keyed_ask_on_the_next_tool() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = "sess-claude-rejected";
    let transcript = claude_transcript(&env, session);
    feed_claude_hook(
        &env,
        claude_question_hook(session, &transcript, "toolu_ask", "Which route?"),
    );
    assert_eq!(listed_asks(&env).as_array().map(Vec::len), Some(1));

    append_rejected_tool_result(&transcript, "toolu_ask");
    feed_claude_hook(
        &env,
        claude_tool_hook("PreToolUse", session, &transcript, "toolu_log", "Read"),
    );

    assert_eq!(listed_asks(&env), json!([]));
    let snapshot = env.store().snapshot_cached().expect("agent snapshot");
    let agent = &snapshot.agents[0];
    assert_eq!(agent.status, AgentStatus::Running);
    assert!(agent.open_ask.is_none());
}

#[test]
fn claude_nested_ask_resolved_in_transcript_releases_on_next_nested_tool() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = "sess-claude-nested-rejected";
    let transcript = claude_transcript(&env, session);
    let feed = |payload: serde_json::Value| {
        let mut command = env.hook_command("claude");
        command.env("RIMZ_TEST_HOOK_SAMPLE_WINDOW_MS", "60000");
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let status = env
            .rimz()
            .args(["hooks", "drain", "--project-root"])
            .arg(&env.project_root)
            .arg("--once")
            .status()
            .unwrap();
        assert!(status.success());
    };

    // Prime the nested PreToolUse class before the nested ask opens.
    feed(claude_tool_hook(
        "PreToolUse",
        session,
        &transcript,
        "repl_before",
        "Read",
    ));
    // Nested AskUserQuestion is classless: it opens the ask and clears the sampler.
    feed(claude_question_hook(
        session,
        &transcript,
        "repl_ask",
        "Which route?",
    ));
    assert_eq!(listed_asks(&env).as_array().map(Vec::len), Some(1));

    // Resolve the ask in the transcript; the next nested Read inside the window
    // must be queued (because the ask cleared the sampler) and release the ask.
    append_rejected_tool_result(&transcript, "repl_ask");
    feed(claude_tool_hook(
        "PreToolUse",
        session,
        &transcript,
        "repl_after",
        "Read",
    ));

    assert_eq!(listed_asks(&env), json!([]));
    let snapshot = env.store().snapshot_cached().expect("agent snapshot");
    let agent = &snapshot.agents[0];
    assert_eq!(agent.status, AgentStatus::Running);
    assert!(agent.open_ask.is_none());
}

/// Escape fires no hook, so the transcript's interruption marker is the only
/// evidence that a keyed ask is gone: the next statusline push must take the
/// question out of `rimz asks`.
#[test]
fn claude_escape_releases_the_keyed_ask_on_the_next_statusline_push() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = "sess-claude-escape";
    let transcript = claude_transcript(&env, session);
    feed_claude_hook(
        &env,
        claude_question_hook(session, &transcript, "toolu_ask", "Which route?"),
    );
    assert_eq!(listed_asks(&env).as_array().map(Vec::len), Some(1));

    let marked_at = jiff::Timestamp::now() + std::time::Duration::from_secs(5);
    std::fs::write(
        &transcript,
        format!(
            "{}\n{}\n",
            json!({
                "type": "assistant",
                "timestamp": marked_at.to_string(),
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "asking" }] }
            }),
            json!({
                "type": "user",
                "timestamp": marked_at.to_string(),
                "message": { "role": "user", "content": "[Request interrupted by user for tool use]" }
            })
        ),
    )
    .expect("write Claude escape transcript");
    let payload = serde_json::to_string(&json!({
        "session_id": session,
        "transcript_path": transcript
    }))
    .expect("statusline payload");
    let output = env.run_statusline_feed("claude", &payload);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert_eq!(listed_asks(&env), json!([]));
}

#[test]
fn asks_ignores_newer_transcript_question_with_a_different_id() {
    let env = Env::new();
    env.record(&env.project_root);
    let hook = env.run_hook("claude", &question_payload(&env));
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let snapshot = env.store().snapshot_cached().expect("agent snapshot");
    let agent = &snapshot.agents[0];
    let open = agent.open_ask.as_ref().expect("current ask");

    let mut foreign = TranscriptEntry::new(
        jiff::Timestamp::now(),
        agent.kind.clone(),
        agent.agent_id.clone(),
        TranscriptKind::Ask,
        "Foreign transcript question?".to_owned(),
    );
    let foreign_id = AskId::parse("ask_0123456789abcdef").expect("foreign ask id");
    assert_ne!(foreign_id, open.id);
    foreign.id = Some(foreign_id);
    foreign.questions = vec![AskQuestion {
        question: "Foreign transcript question?".to_owned(),
        options: vec![AskOption::from("foreign-option".to_owned())],
        multi_select: false,
        has_option_previews: false,
    }];
    rimz::transcript::append(env.store().paths(), &foreign).expect("append foreign ask");

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run asks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    assert_eq!(asks[0]["ask_id"], open.id.as_str());
    assert_eq!(
        asks[0]["questions"][0]["question"],
        open.detail.as_deref().expect("current question detail")
    );
    assert_eq!(asks[0]["questions"][0]["options"], json!([]));
    assert!(!asks.to_string().contains("Foreign transcript question?"));
    assert!(!asks.to_string().contains("foreign-option"));
}

#[test]
fn permission_request_does_not_replace_its_native_question_ask() {
    let env = Env::new();
    env.record(&env.project_root);
    let question = env.run_hook("claude", &question_payload(&env));
    assert!(question.status.success());
    let before = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list question ask");
    let before: serde_json::Value = serde_json::from_slice(&before.stdout).expect("asks json");
    let ask_id = before[0]["ask_id"].clone();

    let duplicate = serde_json::to_string(&json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "sess-question",
        "tool_name": "AskUserQuestion",
        "tool_input": { "questions": [] }
    }))
    .expect("duplicate payload");
    let duplicate = env.run_hook("claude", &duplicate);
    assert!(duplicate.status.success());

    let after = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list question after duplicate");
    let after: serde_json::Value = serde_json::from_slice(&after.stdout).expect("asks json");
    assert_eq!(after[0]["kind"], "question");
    assert_eq!(after[0]["ask_id"], ask_id);
}

#[test]
fn asks_synthesizes_safe_permission_options() {
    let env = Env::new();
    env.record(&env.project_root);
    let hook = env.run_hook("claude", &permission_payload("Bash"));
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );

    let snapshot = env.store().snapshot_cached().expect("agent snapshot");
    let agent = &snapshot.agents[0];
    let open = agent.open_ask.as_ref().expect("current permission ask");
    let mut transcript_ask = TranscriptEntry::new(
        jiff::Timestamp::now(),
        agent.kind.clone(),
        agent.agent_id.clone(),
        TranscriptKind::Ask,
        "Foreign permission question?".to_owned(),
    );
    transcript_ask.id = Some(open.id.clone());
    transcript_ask.questions = vec![AskQuestion {
        question: "Foreign permission question?".to_owned(),
        options: vec![AskOption::from("foreign-option".to_owned())],
        multi_select: false,
        has_option_previews: false,
    }];
    rimz::transcript::append(env.store().paths(), &transcript_ask)
        .expect("append permission transcript ask");

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run asks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    assert_eq!(asks[0]["kind"], "permission");
    assert!(asks[0].get("context").is_none());
    assert_eq!(
        asks[0]["questions"][0]["question"],
        open.detail.as_deref().expect("current permission detail")
    );
    assert_eq!(asks[0]["questions"][0]["options"][0]["label"], "allow");
    assert_eq!(
        asks[0]["questions"][0]["options"].as_array().unwrap().len(),
        1
    );
    assert!(!asks.to_string().contains("Foreign permission question?"));
    assert!(!asks.to_string().contains("foreign-option"));
}

#[test]
fn asks_marks_plan_approval_mode_changes() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sess-plan",
        "tool_name": "ExitPlanMode",
        "tool_input": { "plan": "1. Make the change\n2. Verify it" }
    }))
    .expect("payload");
    let hook = env.run_hook("claude", &payload);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run asks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    let options = asks[0]["questions"][0]["options"]
        .as_array()
        .expect("options");
    assert_eq!(options[0]["label"], "approve");
    assert_eq!(options[0]["mutates_trust"], true);
    assert!(
        options[0]["caution"]
            .as_str()
            .is_some_and(|text| text.contains("auto-accept"))
    );
    assert_eq!(options.len(), 1);
}

#[test]
fn asks_synthesizes_safe_plan_approval_without_transcript() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = serde_json::to_string(&json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sess-plan-missing-transcript",
        "tool_name": "ExitPlanMode",
        "tool_input": { "plan": "1. Make the change\n2. Verify it" }
    }))
    .expect("payload");
    let hook = env.run_hook("claude", &payload);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let snapshot = env.store().snapshot_cached().expect("agent snapshot");
    let open = snapshot.agents[0]
        .open_ask
        .as_ref()
        .expect("current plan ask");
    let transcript_dir = env.store().paths().transcript_dir.clone();
    std::fs::remove_dir_all(transcript_dir).expect("remove transcript bucket");

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run asks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    assert_eq!(
        asks[0]["questions"][0]["question"],
        open.detail.as_deref().expect("current plan detail")
    );
    let options = asks[0]["questions"][0]["options"]
        .as_array()
        .expect("options");
    assert_eq!(options.len(), 1);
    assert_eq!(options[0]["label"], "approve");
    assert_eq!(
        options[0]["caution"],
        "enables auto-accept for subsequent edits"
    );
}

#[test]
fn read_open_ask_rejects_ineligible_state_before_external_reads() {
    let env = Env::new();
    let store = env.store();
    assert!(!store.paths().transcript_dir.exists());

    let mut not_waiting = AgentState::stub("unknown", "sess-not-waiting", AgentStatus::Idle);
    not_waiting.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").expect("ask id"),
        kind: AskKind::Question,
        detail: Some("Ignored question".to_owned()),
        native_key: None,
        since: jiff::Timestamp::now(),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    assert_eq!(
        rimz::agents::read_open_ask(store.paths(), &not_waiting, None).expect("eligible read"),
        None
    );

    let mut missing_open = AgentState::stub("unknown", "sess-no-open", AgentStatus::Waiting);
    missing_open.waiting_since = Some(missing_open.last_activity);
    assert!(missing_open.is_awaiting_input());
    assert_eq!(
        rimz::agents::read_open_ask(store.paths(), &missing_open, None).expect("eligible read"),
        None
    );
    assert!(!store.paths().transcript_dir.exists());
}

#[test]
fn codex_plan_stop_lists_rollout_plan_as_waiting_ask() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript_path = write_codex_plan_rollout(&env);
    let hook = env.run_hook("codex", &codex_plan_payload(&transcript_path));
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    assert!(hook.stdout.is_empty());
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "waiting");

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list Codex plan ask");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    assert_eq!(asks[0]["kind"], "plan_approval");
    assert_eq!(asks[0]["context"], "Codex says:");
    assert_eq!(
        asks[0]["questions"][0]["question"],
        "Requesting plan approval:\n\n# Plan\n\nShip safely."
    );
    assert_eq!(asks[0]["questions"][0]["options"][0]["label"], "implement");
    assert_eq!(asks[0]["questions"][0]["options"][0]["mutates_trust"], true);
}

#[test]
fn asks_empty_and_stale_answer_are_machine_readable() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run empty asks");
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        json!([])
    );

    let output = env
        .rimz()
        .args(["answer", "ask_0123456789abcdef", "1"])
        .bounded_output()
        .expect("run stale answer");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no open ask"));
}

#[test]
fn answer_keeps_unverified_codex_permissions_in_the_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    let hook = env.run_hook("codex", &permission_payload("shell"));
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );

    let output = env
        .rimz()
        .args(["answer", "@codex", "allow"])
        .bounded_output()
        .expect("answer pane-only permission ask");
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rimz agents focus"), "{stderr}");
    assert!(!stderr.contains("valid options"), "{stderr}");
    let output = env
        .rimz()
        .args(["answer", "@codex"])
        .bounded_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rimz agents focus"), "{stderr}");
    assert!(!stderr.contains("valid options"), "{stderr}");
}

#[test]
fn answer_refuses_unconfirmable_claude_menu_actions_before_pane_delivery() {
    for (payload, selector, valid, actions) in [
        (
            permission_payload("Bash"),
            "deny",
            "only `allow`",
            "deny and persistent grants",
        ),
        (
            serde_json::to_string(&json!({
                "hook_event_name": "PreToolUse",
                "session_id": "sess-plan-pane-only",
                "tool_name": "ExitPlanMode",
                "tool_input": { "plan": "1. Make the change" }
            }))
            .expect("plan payload"),
            "keep-planning",
            "only `approve`",
            "keep-planning, refinement text, and manual-review approval",
        ),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let hook = env.run_hook("claude", &payload);
        assert!(hook.status.success());

        for args in [vec![selector], vec!["--text", "refine this"]] {
            let output = env
                .rimz()
                .args(["answer", "@claude"])
                .args(args)
                .bounded_output()
                .expect("answer pane-only action");
            assert_eq!(output.status.code(), Some(3));
            let stderr = String::from_utf8_lossy(&output.stderr);
            for expected in ["rimz agents focus", valid, actions] {
                assert!(stderr.contains(expected), "{stderr}");
            }
        }
    }
}

#[cfg(unix)]
fn fake_tmux(env: &Env) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let bin = env.home_root.join("mux-bin");
    std::fs::create_dir_all(&bin).expect("mkdir mux bin");
    let shim = bin.join("tmux");
    std::fs::write(
        &shim,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$RIMZ_TEST_MUX_LOG\"\nexit 0\n",
    )
    .expect("write tmux shim");
    let mut permissions = std::fs::metadata(&shim).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&shim, permissions).unwrap();
    (bin, env.home_root.join("tmux.log"))
}

#[cfg(unix)]
#[test]
fn answer_question_sends_to_bound_pane_and_timeout_has_distinct_exit() {
    let env = Env::new();
    env.record(&env.project_root);
    let hook =
        env.run_installed_hook_in_pane("claude", &question_payload(&env), &[("TMUX_PANE", "%7")]);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let pane_fixture = env.write_pane_fixture(&[tmux_pane("%7", "claude", &env.project_root)]);
    let (bin, log) = fake_tmux(&env);

    let output = env
        .rimz()
        .args(["answer", "@claude", "safe", "--no-wait", "--mux", "tmux"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MUX_LOG", &log)
        .env("PATH", path_with_front(&bin))
        .bounded_output()
        .expect("answer question");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(std::fs::read_to_string(&log).unwrap().contains("%7"));

    let output = env
        .rimz()
        .args(["answer", "@claude", "fast", "--wait", "1s", "--mux", "tmux"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MUX_LOG", &log)
        .env("PATH", path_with_front(&bin))
        .bounded_output()
        .expect("timeout question answer");
    assert_eq!(output.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&output.stderr).contains("did not confirm"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for text in ["do not resend", "rimz asks show", "rimz pane capture"] {
        assert!(stderr.contains(text), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn subagent_ask_lists_with_parent_and_answers_through_parent_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    let root = serde_json::to_string(&json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-claude-parent",
    }))
    .expect("root payload");
    let root = env.run_installed_hook_in_pane("claude", &root, &[("TMUX_PANE", "%7")]);
    assert!(root.status.success());

    for payload in [
        json!({
            "hook_event_name": "SubagentStart",
            "session_id": "sess-claude-parent",
            "agent_id": "child-1",
            "subagent_type": "Explore",
        }),
        json!({
            "hook_event_name": "PermissionRequest",
            "session_id": "sess-claude-parent",
            "agent_id": "child-1",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test" },
        }),
    ] {
        let payload = serde_json::to_string(&payload).expect("child payload");
        assert!(env.run_hook("claude", &payload).status.success());
    }

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list child ask");
    assert!(output.status.success());
    let asks: serde_json::Value = serde_json::from_slice(&output.stdout).expect("asks json");
    assert_eq!(asks.as_array().unwrap().len(), 1);
    assert!(
        asks[0]["agent"]["handle"]
            .as_str()
            .is_some_and(|handle| handle.starts_with('@'))
    );
    assert_eq!(asks[0]["agent"]["name"], "Explore");
    let ask_id = asks[0]["ask_id"].as_str().expect("ask id");

    let pane_fixture = env.write_pane_fixture(&[tmux_pane("%7", "claude", &env.project_root)]);
    let (bin, log) = fake_tmux(&env);
    let output = env
        .rimz()
        .args(["answer", ask_id, "allow", "--no-wait", "--mux", "tmux"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MUX_LOG", &log)
        .env("PATH", path_with_front(&bin))
        .bounded_output()
        .expect("answer child ask");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = std::fs::read_to_string(&log).expect("tmux trace");
    assert!(sent.contains("send-keys -l -t %7 -- 1"), "{sent}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parent = asks[0]["agent"]["handle"].as_str().unwrap();
    let snapshot = env.store().snapshot().expect("snapshot");
    let parent_name = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-claude-parent")
        .and_then(|agent| agent.name.as_deref());
    let parent = rimz::address::handle_with_name(parent, parent_name);
    assert!(
        stdout.contains(&format!("Explore (via {parent}): allow")),
        "{stdout}"
    );
    let token = format!("ask_{}", &ask_id[ask_id.len() - 8..]);
    assert!(
        stdout.trim_end().ends_with(&format!("  {token}")),
        "{stdout}"
    );
    let output = env
        .rimz()
        .args(["answer", &token, "allow", "--no-wait", "--mux", "tmux"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MUX_LOG", &log)
        .env("PATH", path_with_front(&bin))
        .bounded_output()
        .expect("answer child ask by its shown id");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = std::fs::read_to_string(&log).expect("tmux trace");
    assert_eq!(sent.matches("send-keys -l -t %7 -- 1").count(), 2, "{sent}");
}

#[test]
fn subagent_ask_without_a_live_parent_has_no_routable_handle() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "missing-parent",
        "agent_id": "orphan-child",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
    });
    assert!(
        env.run_hook("claude", &payload.to_string())
            .status
            .success()
    );
    let snapshot = env.snapshot_json();
    let ask_id = snapshot["agents"][0]["open_ask"]["id"]
        .as_str()
        .expect("orphan ask id");

    let listed = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("list asks");
    assert!(listed.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&listed.stdout).unwrap(),
        json!([])
    );

    let shown = env
        .rimz()
        .args(["asks", "show", ask_id])
        .bounded_output()
        .expect("show orphan ask");
    assert!(!shown.status.success());
    assert!(
        String::from_utf8_lossy(&shown.stderr).contains("has no live root agent"),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
}

#[cfg(unix)]
#[test]
fn answer_confirmable_claude_menu_actions_reach_bound_pane() {
    for (payload, selector, expected_command) in [
        (
            permission_payload("Bash"),
            "allow",
            "send-keys -l -t %7 -- 1",
        ),
        (
            serde_json::to_string(&json!({
                "hook_event_name": "PreToolUse",
                "session_id": "sess-plan-approve",
                "tool_name": "ExitPlanMode",
                "tool_input": { "plan": "1. Make the change" }
            }))
            .expect("plan payload"),
            "approve",
            "send-keys -t %7 BTab",
        ),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let hook = env.run_installed_hook_in_pane("claude", &payload, &[("TMUX_PANE", "%7")]);
        assert!(
            hook.status.success(),
            "{}",
            String::from_utf8_lossy(&hook.stderr)
        );
        let pane_fixture = env.write_pane_fixture(&[tmux_pane("%7", "claude", &env.project_root)]);
        let (bin, log) = fake_tmux(&env);

        let output = env
            .rimz()
            .args(["answer", "@claude", selector, "--no-wait", "--mux", "tmux"])
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_TEST_MUX_LOG", &log)
            .env("PATH", path_with_front(&bin))
            .bounded_output()
            .expect("answer confirmed menu action");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let sent = std::fs::read_to_string(&log).unwrap();
        assert!(sent.contains("%7"), "{sent}");
        assert!(sent.contains(expected_command), "{sent}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(&format!(": {selector}")), "{stdout}");
        if selector == "approve" {
            assert!(
                stdout.contains("enables auto-accept for subsequent edits"),
                "{stdout}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn answer_codex_plan_implement_reaches_bound_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    let transcript_path = write_codex_plan_rollout(&env);
    let hook = env.run_installed_hook_in_pane(
        "codex",
        &codex_plan_payload(&transcript_path),
        &[("TMUX_PANE", "%7")],
    );
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let pane_fixture = env.write_pane_fixture(&[tmux_pane("%7", "codex", &env.project_root)]);
    let (bin, log) = fake_tmux(&env);

    let output = env
        .rimz()
        .args([
            "answer",
            "@codex",
            "implement",
            "--no-wait",
            "--mux",
            "tmux",
        ])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MUX_LOG", &log)
        .env("PATH", path_with_front(&bin))
        .bounded_output()
        .expect("answer Codex plan");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = std::fs::read_to_string(&log).unwrap();
    assert!(sent.contains("send-keys -t %7 Enter"), "{sent}");
}

#[cfg(unix)]
#[test]
fn answer_codex_questions_sends_verified_option_choreography() {
    let env = Env::new();
    env.record(&env.project_root);
    let hook =
        env.run_installed_hook_in_pane("codex", &codex_question_payload(), &[("TMUX_PANE", "%7")]);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let pane_fixture = env.write_pane_fixture(&[tmux_pane("%7", "codex", &env.project_root)]);
    let (bin, log) = fake_tmux(&env);

    let output = env
        .rimz()
        .args(["answer", "@codex", "B", "Z", "--no-wait", "--mux", "tmux"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MUX_LOG", &log)
        .env("PATH", path_with_front(&bin))
        .bounded_output()
        .expect("answer Codex questions");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = std::fs::read_to_string(&log).unwrap();
    assert_eq!(sent.matches("send-keys -t %7 Down").count(), 3, "{sent}");
    assert_eq!(sent.matches("send-keys -t %7 Enter").count(), 2, "{sent}");
}

#[cfg(unix)]
#[test]
fn codex_async_asks_list_each_question_and_confirm_native_answers() {
    let env = Env::new();
    env.record(&env.project_root);
    let payload = json!({"hook_event_name":"PostToolUse", "session_id":"sess-async", "tool_name":"request_user_input_async", "tool_use_id":"call-async", "tool_response":"{\"accepted\":true}", "tool_input":{"questions":[{"title":"First?","options":["A","B"]},{"title":"Second?","options":["X","Y"]},{"title":"Third?"}]}});
    assert!(
        env.run_installed_hook_in_pane("codex", &payload.to_string(), &[("TMUX_PANE", "%7")])
            .status
            .success()
    );
    let asks = listed_asks(&env);
    assert_eq!(asks.as_array().unwrap().len(), 3);
    assert_eq!(asks[0]["delivery"], "async");
    assert_eq!(asks[0]["kind"], "question");
    assert_eq!(asks[0]["questions"][0]["question"], "First?");
    assert_eq!(asks[1]["questions"][0]["options"][1]["label"], "Y");
    assert_eq!(
        env.store().snapshot_cached().unwrap().agents[0].status,
        AgentStatus::Running
    );
    let ask_id = asks[1]["ask_id"].as_str().unwrap();
    let shown = env
        .rimz()
        .args(["asks", "show", ask_id, "--json"])
        .bounded_output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&shown.stdout).unwrap()["questions"][0]["question"],
        "Second?"
    );
    let pane_fixture = env.write_pane_fixture(&[tmux_pane("%7", "codex", &env.project_root)]);
    let (bin, log) = fake_tmux(&env);
    for target in [ask_id, "@codex"] {
        let output = env
            .rimz()
            .args(["answer", target, "1", "--no-wait", "--mux", "tmux"])
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_TEST_MUX_LOG", &log)
            .env("PATH", path_with_front(&bin))
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("answered in its pane"), "{error}");
        assert!(error.contains("focus @codex"), "{error}");
        assert!(error.contains("Shift+Left"), "{error}");
    }
    assert!(
        !std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("send-keys")
    );
    assert!(
        !rimz::transcript::read_all(env.store().paths())
            .unwrap()
            .iter()
            .any(|entry| entry.entry == TranscriptKind::Answer)
    );
    assert_eq!(listed_asks(&env).as_array().unwrap().len(), 3);
    let reply = json!([{"answer":"Y","question":"Second?","questionItemId":"[\"request_user_input_async\",\"call-async\",1]"}]);
    let payload = json!({"hook_event_name":"UserPromptSubmit","session_id":"sess-async","prompt":format!("<send_user_message_question_reply>\n{reply}\n</send_user_message_question_reply>")});
    assert!(env.run_hook("codex", &payload.to_string()).status.success());
    let remaining = listed_asks(&env);
    assert_eq!(remaining.as_array().unwrap().len(), 2);
    assert_eq!(remaining[0]["ask_id"], asks[0]["ask_id"]);
    assert_eq!(remaining[1]["ask_id"], asks[2]["ask_id"]);
    let entries = rimz::transcript::read_all(env.store().paths()).unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.entry == TranscriptKind::Answer
                && entry.id.as_ref().is_some_and(|id| id.as_str() == ask_id)
                && entry.answers[0].chosen == ["Y"])
    );
    assert!(
        env.run_hook(
            "codex",
            &json!({"hook_event_name":"Stop","session_id":"sess-async"}).to_string()
        )
        .status
        .success()
    );
    assert_eq!(listed_asks(&env), json!([]));
}

#[test]
fn asks_says_so_when_no_agent_is_blocked() {
    let env = Env::new();
    env.record(&env.project_root);

    let output = env
        .rimz()
        .arg("asks")
        .bounded_output()
        .expect("run asks with nothing open");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listed = String::from_utf8(output.stdout).expect("asks empty state");
    assert!(
        listed.contains("no agent is asking anything"),
        "an empty list must say so: {listed}"
    );

    let output = env
        .rimz()
        .args(["asks", "--json"])
        .bounded_output()
        .expect("run asks --json with nothing open");
    assert_eq!(
        String::from_utf8(output.stdout).expect("asks empty json"),
        "[]\n",
        "--json stays machine-readable"
    );
}
