use super::*;
use crate::agents::ManagedIntegration as _;
use crate::agents::capabilities::{LaunchArgsRequest, LaunchSettingsRequest};
use crate::agents::testkit::{
    EMPTY_ENV, hook_lifecycle, hook_observation, hook_output, hook_signal,
};
use crate::agents::{
    AgentStatus, LocalSessionObservation, LocalSessionProjection, LocalSessionState, PriceBook,
    StatusLineChange, TranscriptRole, TurnPhase,
};
use crate::ids::AgentSessionId;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";
const CHILD_ALPHA: &str = "15b124d3-7753-412b-988b-88b2cd518cf8";
const CHILD_BETA: &str = "c86b1a56-5c62-43b4-9055-102461a074ef";
const NESTED_CHILD: &str = "44444444-4444-4444-8444-444444444444";
const AT_09: &str = "2026-07-13T23:23:09Z";
const AT_10: &str = "2026-07-13T23:23:10Z";
const AT_11: &str = "2026-07-13T23:23:11Z";
const AT_12: &str = "2026-07-13T23:23:12Z";
const FLASH: &str = "Gemini 3.5 Flash";
const PRO: &str = "Gemini 3.1 Pro";
const SONNET: &str = "Claude Sonnet 4.6";
const TURBO: &str = "Gemini 3.5 Flash (Turbo)";
const MALFORMED_MODEL: &str = "Gemini 3.5 Flash (Low";
fn local_state(observation: &LocalSessionObservation) -> &LocalSessionState {
    let LocalSessionProjection::Lifecycle(state) = &observation.projection else {
        panic!("Antigravity discovery must project lifecycle")
    };
    state
}
fn hook_payload() -> Value {
    json_value(
        r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl","modelName":"Gemini 3.5 Flash"}"#,
    )
}
#[test]
fn deadline_context_reply_injects_one_system_message_step_on_pre_invocation() {
    let (pre, other) =
        crate::agents::testkit::deadline_context_replies("antigravity", "PreInvocation");
    insta::assert_json_snapshot!(pre, @r#"
    {
      "injectSteps": [
        {
          "systemMessage": {
            "systemMessage": "deadline context"
          }
        }
      ]
    }
    "#);
    insta::assert_json_snapshot!(other, @"{}");
}

#[test]
fn observer_neutral_hooks_leave_pre_tool_policy_untouched() {
    let payload = hook_payload();
    assert_eq!(
        hook_output(&AntigravityAdapter, "PreInvocation", &Value::Null)
            .json_reply()
            .cloned(),
        Some(json!({}))
    );
    assert_eq!(
        hook_output(&AntigravityAdapter, "Stop", &Value::Null)
            .json_reply()
            .cloned(),
        Some(json!({"decision": ""}))
    );
    assert_eq!(
        hook_output(&AntigravityAdapter, "PreToolUse", &payload).class(),
        AgentHookClass::Unknown
    );
    assert_eq!(
        hook_output(&AntigravityAdapter, "PreToolUse", &Value::Null)
            .json_reply()
            .cloned(),
        None
    );
}
#[test]
fn turn_start_sanitizes_the_transcript_prompt() {
    let payload = with(&hook_payload(), [("invocationNum", json!(0))]);
    for raw in
        std::iter::once("a real request").chain(crate::agents::CONTROL_TAG_PREFIXES.iter().copied())
    {
        let decoded = decode_lifecycle_fields("PreInvocation", &payload, |_, _, _| {
            PromptEvidence::Prompt(raw.to_owned())
        });
        assert_eq!(
            decoded.lifecycle.unwrap().prompt.as_deref(),
            (raw == "a real request").then_some(raw),
        );
    }
}

#[test]
fn native_hooks_normalize_lifecycle() {
    let common = hook_payload();
    let tool = |effect| LifecycleSignal::ToolUsed {
        effect,
        name: None,
        native_key: None,
        turn_id: None,
    };
    let ended = |errored, parked_on_background| LifecycleSignal::TurnEnded {
        turn_id: None,
        errored,
        parked_on_background,
    };
    let started = hook_lifecycle(
        &AntigravityAdapter,
        "PreInvocation",
        &with(&common, [("invocationNum", json!(0))]),
    );
    assert_eq!(
        started.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert_eq!(started.agent_id.as_deref(), Some(SESSION_ID));
    assert_eq!(started.worktree_path.as_deref(), Some("/workspace/project"));
    assert_eq!(
        started.transcript_path.as_deref(),
        Some("/tmp/transcript_full.jsonl")
    );
    assert_eq!(started.launch.model.as_deref(), Some(FLASH));
    assert_eq!(started.launch.effort, None);
    for (model_name, model, effort) in [
        (
            "gemini-4-hydrogen-xhigh",
            "gemini-4-hydrogen",
            Some("xhigh"),
        ),
        ("gemini-3.8-flash-high", "gemini-3.8-flash", Some("high")),
        (
            "gemini-pro-orchestrator-neon",
            "gemini-pro-orchestrator-neon",
            None,
        ),
    ] {
        let suffixed = hook_lifecycle(
            &AntigravityAdapter,
            "PreInvocation",
            &with(
                &common,
                [
                    ("invocationNum", json!(0)),
                    ("modelName", json!(model_name)),
                ],
            ),
        );
        assert_eq!(
            (
                suffixed.launch.model.as_deref(),
                suffixed.launch.effort.as_deref()
            ),
            (Some(model), effort)
        );
    }
    for (event, payload, expected) in [
        (
            "PreInvocation",
            with(&common, [("invocationNum", json!(1))]),
            None,
        ),
        (
            "PostToolUse:edit",
            with(&common, [("error", json!(""))]),
            Some(tool(ToolEffect::Editing)),
        ),
        (
            "PostToolUse:mutating",
            with(&common, [("error", json!(null))]),
            Some(tool(ToolEffect::Mutating)),
        ),
        (
            "PostToolUse:edit",
            with(&common, [("error", json!("write failed"))]),
            Some(tool(ToolEffect::Observed)),
        ),
        (
            "Stop",
            with(
                &common,
                [
                    ("terminationReason", json!("model_stop")),
                    ("error", json!("")),
                    ("fullyIdle", json!(false)),
                ],
            ),
            Some(ended(false, true)),
        ),
        (
            "Stop",
            with(
                &common,
                [
                    ("terminationReason", json!("max_steps_exceeded")),
                    ("fullyIdle", json!(true)),
                ],
            ),
            Some(ended(true, false)),
        ),
        (
            "Stop",
            with(&common, [("terminationReason", json!("model_stop"))]),
            None,
        ),
        ("Stop", json!({"fullyIdle": true}), None),
    ] {
        let signal =
            hook_observation(&AntigravityAdapter, event, &payload).map(|value| value.signal);
        assert_eq!(signal, expected);
    }
}

#[test]
fn bare_compact_hooks_bracket_a_manual_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &[
            user_record(0, AT_09, "<USER_REQUEST>\nremember maple\n</USER_REQUEST>"),
            record(1, "MODEL", "PLANNER_RESPONSE", "DONE", AT_10, "noted.").to_string(),
        ]
        .join("\n"),
    );
    let common = with(&hook_payload(), [("transcriptPath", json!(transcript))]);
    let login_env = BTreeMap::from([(
        session::HOME_ENV.to_owned(),
        dir.path().display().to_string(),
    )]);
    let closed = |failed| LifecycleSignal::CompactionEnded {
        auto: Some(false),
        failed,
        echo: false,
    };
    let ended = |errored, parked_on_background| LifecycleSignal::TurnEnded {
        errored,
        parked_on_background,
        turn_id: None,
    };
    for input in ["/compact", "  /compact\n"] {
        let opened = observe_lifecycle_with_prompt_reader(
            "PreInvocation",
            &with(
                &common,
                [("invocationNum", json!(0)), ("lastUserInput", json!(input))],
            ),
            |_, _, _| panic!("an unbounded compaction reads no prompt"),
        )
        .unwrap();
        assert_eq!(opened.signal, LifecycleSignal::Compacting, "{input:?}");
        assert!(opened.prompt.is_none());
        for (stop, expected, expected_message) in [
            (
                with(
                    &common,
                    [
                        ("lastUserInput", json!(input)),
                        ("terminationReason", json!("TERMINAL_CUSTOM_HOOK")),
                        ("fullyIdle", json!(true)),
                    ],
                ),
                closed(false),
                None,
            ),
            (
                with(
                    &common,
                    [
                        ("lastUserInput", json!(input)),
                        ("terminationReason", json!("terminal_custom_hook")),
                    ],
                ),
                closed(false),
                None,
            ),
            (
                with(
                    &common,
                    [
                        ("lastUserInput", json!(input)),
                        ("terminationReason", json!("TERMINAL_CUSTOM_HOOK")),
                        ("error", json!("compaction failed")),
                        ("fullyIdle", json!(true)),
                    ],
                ),
                closed(true),
                None,
            ),
            (
                with(
                    &common,
                    [
                        ("lastUserInput", json!(input)),
                        ("terminationReason", json!("error")),
                        ("fullyIdle", json!(true)),
                    ],
                ),
                ended(true, false),
                None,
            ),
            (
                with(
                    &common,
                    [
                        ("lastUserInput", json!(input)),
                        ("terminationReason", json!("NO_TOOL_CALL")),
                        ("fullyIdle", json!(false)),
                    ],
                ),
                ended(false, true),
                Some("noted."),
            ),
        ] {
            let decoded = AntigravityAdapter
                .decode_hook("Stop", &stop, &login_env)
                .unwrap();
            assert_eq!(
                decoded.lifecycle().map(|observation| &observation.signal),
                Some(&expected),
                "{stop}"
            );
            assert_eq!(decoded.final_message(), expected_message, "{stop}");
            assert_eq!(decoded.json_reply().cloned(), Some(json!({"decision": ""})));
        }
    }
    let clean_stop = with(
        &common,
        [
            ("terminationReason", json!("NO_TOOL_CALL")),
            ("fullyIdle", json!(true)),
        ],
    );
    let ended = AntigravityAdapter
        .decode_hook("Stop", &clean_stop, &login_env)
        .unwrap();
    assert_eq!(ended.final_message(), Some("noted."));

    let other_home = tempfile::tempdir().unwrap();
    let other_env = BTreeMap::from([(
        session::HOME_ENV.to_owned(),
        other_home.path().display().to_string(),
    )]);
    let other_session = "22222222-2222-4222-8222-222222222222";
    let other_transcript = write_transcript_named(
        dir.path(),
        other_session,
        "transcript_full.jsonl",
        &record(1, "MODEL", "PLANNER_RESPONSE", "DONE", AT_10, "secret.").to_string(),
    );
    let symlink_session = "33333333-3333-4333-8333-333333333333";
    let symlink_path = dir
        .path()
        .join("brain")
        .join(symlink_session)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(symlink_path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&transcript, &symlink_path).unwrap();
    for (label, payload, env) in [
        ("empty env", clean_stop.clone(), BTreeMap::new()),
        ("wrong home", clean_stop.clone(), other_env),
        (
            "wrong conversation id",
            with(&clean_stop, [("transcriptPath", json!(other_transcript))]),
            login_env.clone(),
        ),
        (
            "symlinked transcript",
            with(
                &clean_stop,
                [
                    ("conversationId", json!(symlink_session)),
                    ("transcriptPath", json!(symlink_path)),
                ],
            ),
            login_env,
        ),
    ] {
        let output = AntigravityAdapter
            .decode_hook("Stop", &payload, &env)
            .unwrap();
        assert_eq!(output.final_message(), None, "{label}");
    }
}

#[test]
fn errored_stop_withholds_final_message() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &[
            user_record(0, AT_09, "<USER_REQUEST>\nfirst turn\n</USER_REQUEST>"),
            record(
                1,
                "MODEL",
                "PLANNER_RESPONSE",
                "DONE",
                AT_10,
                "previous reply",
            )
            .to_string(),
        ]
        .join("\n"),
    );
    let common = with(&hook_payload(), [("transcriptPath", json!(transcript))]);
    let login_env = BTreeMap::from([(
        session::HOME_ENV.to_owned(),
        dir.path().display().to_string(),
    )]);
    for (label, payload) in [
        (
            "quota refusal",
            with(
                &common,
                [
                    ("terminationReason", json!("error")),
                    (
                        "error",
                        json!("Error: (ResourceExhausted, HTTP 429) Quota exhausted. Resets in 5m"),
                    ),
                    ("fullyIdle", json!(true)),
                ],
            ),
        ),
        (
            "non-quota API error",
            with(
                &common,
                [
                    ("terminationReason", json!("error")),
                    ("error", json!("transport error (HTTP 500)")),
                ],
            ),
        ),
    ] {
        let decoded = AntigravityAdapter
            .decode_hook("Stop", &payload, &login_env)
            .unwrap();
        assert_eq!(
            decoded.lifecycle().map(|observation| &observation.signal),
            Some(&LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            }),
            "{label}"
        );
        assert_eq!(decoded.final_message(), None, "{label}");
    }
}

#[test]
fn other_inputs_keep_the_turn_bracket() {
    let common = hook_payload();
    let ended = LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    };
    for input in [
        Some(json!("/compact keep the notes")),
        Some(json!("Reply exactly: noted.")),
        Some(json!("/compactor")),
        None,
    ] {
        let mut pre = with(&common, [("invocationNum", json!(0))]);
        let mut stop = with(
            &common,
            [
                ("terminationReason", json!("NO_TOOL_CALL")),
                ("fullyIdle", json!(true)),
            ],
        );
        if let Some(input) = &input {
            pre["lastUserInput"] = input.clone();
            stop["lastUserInput"] = input.clone();
        }
        let started = observe_lifecycle_with_prompt_reader("PreInvocation", &pre, |_, _, _| {
            Some("asked".into())
        })
        .unwrap();
        assert_eq!(
            (started.signal, started.prompt.as_deref()),
            (
                LifecycleSignal::TurnStarted { turn_id: None },
                Some("asked")
            ),
            "{input:?}"
        );
        assert_eq!(
            hook_signal(&AntigravityAdapter, "Stop", &stop),
            ended.clone(),
            "{input:?}"
        );
    }
}

#[test]
fn post_tool_use_tool_call_names_the_tool_when_present() {
    let named = |name: Option<&str>| LifecycleSignal::ToolUsed {
        effect: ToolEffect::Observed,
        name: name.map(ToOwned::to_owned),
        native_key: Some(format!("{SESSION_ID}:step:4")),
        turn_id: None,
    };
    for (tool_call, expected) in [
        (
            json!({"name": " browser_click_element ", "args": {"Index": 3}}),
            Some("browser_click_element"),
        ),
        (json!({"name": "  "}), None),
        (json!({"args": {}}), None),
        (json!(null), None),
    ] {
        let payload = with(
            &hook_payload(),
            [("toolCall", tool_call), ("stepIdx", json!(4))],
        );
        assert_eq!(
            hook_signal(&AntigravityAdapter, "PostToolUse:observed", &payload),
            named(expected)
        );
    }
    let edited = hook_signal(
        &AntigravityAdapter,
        "PostToolUse:edit",
        &with(
            &hook_payload(),
            [("toolCall", json!({"name": "write_to_file"}))],
        ),
    );
    assert!(matches!(
        edited,
        LifecycleSignal::ToolUsed { effect: ToolEffect::Editing, name: Some(ref name), .. }
            if name == "write_to_file"
    ));
}

#[test]
fn catalog_events_without_lifecycle_signal_keep_context_identity() {
    let camel = hook_output(&AntigravityAdapter, "PostInvocation", &hook_payload());
    assert_eq!(
        camel.event_agent_id().map(AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(
        camel.context_agent_id().map(AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(camel.routing().worktree_path(), Some("/workspace/project"));
    assert!(camel.lifecycle().cloned().is_none());

    let snake = hook_output(
        &AntigravityAdapter,
        "PostInvocation",
        &json!({
            "conversation_id": SESSION_ID,
            "conversationId": "camel-fallback",
            "workspacePaths": ["/workspace/project"],
        }),
    );
    assert_eq!(
        snake.event_agent_id().map(AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(
        snake.context_agent_id().map(AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    assert!(snake.lifecycle().cloned().is_none());

    let blank_snake = hook_output(
        &AntigravityAdapter,
        "PostInvocation",
        &json!({
            "conversation_id": "   ",
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
        }),
    );
    assert_eq!(
        blank_snake.event_agent_id().map(AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(
        blank_snake.context_agent_id().map(AgentSessionId::as_str),
        Some(SESSION_ID)
    );
}
#[test]
fn post_tool_use_matchers_route_legacy_and_current_tool_names() {
    for (tool, event, effect) in [
        ("write_to_file", "PostToolUse:edit", ToolEffect::Editing),
        (
            "replace_file_content",
            "PostToolUse:edit",
            ToolEffect::Editing,
        ),
        (
            "multi_replace_file_content",
            "PostToolUse:edit",
            ToolEffect::Editing,
        ),
        ("write_file", "PostToolUse:edit", ToolEffect::Editing),
        ("edit_file", "PostToolUse:edit", ToolEffect::Editing),
        ("run_command", "PostToolUse:mutating", ToolEffect::Mutating),
        ("run_workflow", "PostToolUse:mutating", ToolEffect::Mutating),
        (
            "call_mcp_tool",
            "PostToolUse:mutating",
            ToolEffect::Mutating,
        ),
        ("view_file", "PostToolUse:observed", ToolEffect::Observed),
        ("read_file", "PostToolUse:observed", ToolEffect::Observed),
        ("search_web", "PostToolUse:observed", ToolEffect::Observed),
        (
            "invoke_subagent",
            "PostToolUse:observed",
            ToolEffect::Observed,
        ),
        (
            "browser_click_element",
            "PostToolUse:observed",
            ToolEffect::Observed,
        ),
    ] {
        assert_eq!(post_tool_event(tool), Some(event), "{tool}");
        let payload = with(&hook_payload(), [("toolCall", json!({"name": tool}))]);
        assert_eq!(
            hook_signal(&AntigravityAdapter, event, &payload),
            LifecycleSignal::ToolUsed {
                effect,
                name: Some(tool.to_owned()),
                native_key: None,
                turn_id: None,
            },
            "{tool}"
        );
    }
    for tool in ["mcp_rimz_tools_lsp", "unknown_tool"] {
        assert_eq!(post_tool_event(tool), None, "{tool}");
    }
}
#[test]
fn a_string_stop_error_sets_a_marker_and_an_object_error_sets_none() {
    let string_payload = with(
        &hook_payload(),
        [
            ("terminationReason", json!("error")),
            ("fullyIdle", json!(true)),
            ("error", json!("rate limit reached; retry later")),
        ],
    );
    let string_decoded = hook_output(&AntigravityAdapter, "Stop", &string_payload);
    let marker = string_decoded
        .turn_error()
        .expect("a string Stop error sets a turn-error marker");
    assert_eq!(marker.class, crate::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(
        marker.label.as_deref(),
        Some("rate limit reached; retry later")
    );
    assert!(!marker.ended_turn);
    assert_eq!(marker.model, None);
    assert_eq!(
        hook_signal(&AntigravityAdapter, "Stop", &string_payload),
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }
    );

    let object_payload = with(
        &hook_payload(),
        [
            ("terminationReason", json!("error")),
            ("fullyIdle", json!(true)),
            (
                "error",
                json!({"message": "quota exhausted", "retryAfterSeconds": 30}),
            ),
        ],
    );
    assert!(
        hook_output(&AntigravityAdapter, "Stop", &object_payload)
            .turn_error()
            .is_none(),
        "an uncaptured object error sets no marker"
    );
    assert_eq!(
        hook_signal(&AntigravityAdapter, "Stop", &object_payload),
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }
    );
}

#[test]
fn stop_string_errors_set_capped_turn_error_markers_classed_by_status_form() {
    use crate::agents::TurnErrorClass;

    let captured_quota = "generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 125h15m30s.: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 125h15m30s.";
    let sentence =
        "Individual quota reached. Please upgrade your subscription to increase your limits.";

    for (reason, text, expected_class, expected_label) in [
        (
            "ERROR",
            captured_quota,
            TurnErrorClass::PausedRateLimit,
            sentence,
        ),
        (
            "ERROR",
            "Your spend limit has been reached",
            TurnErrorClass::PausedSpendLimit,
            "Your spend limit has been reached",
        ),
        (
            "ERROR",
            "API Error: 503 Service Unavailable - overloaded",
            TurnErrorClass::PausedOverloaded,
            "API Error: 503 Service Unavailable - overloaded",
        ),
        (
            "ERROR",
            "invalid request: missing parameter",
            TurnErrorClass::Failed,
            "invalid request: missing parameter",
        ),
        (
            "ERROR",
            "transport error (InvalidArgument, HTTP 400): bad: RESOURCE_EXHAUSTED (code 429): Ask \
             again next week.",
            TurnErrorClass::PausedRateLimit,
            "Ask again next week.",
        ),
        (
            "ERROR",
            "transport error (NotFound, HTTP 404): Requested entity was not found.: \
             RESOURCE_EXHAUSTED (code 429): Ask again next week.",
            TurnErrorClass::PausedRateLimit,
            "Ask again next week.",
        ),
        (
            "ERROR",
            "generating: (ResourceExhausted, HTTP 429): Ask again next week.",
            TurnErrorClass::PausedRateLimit,
            "Ask again next week.",
        ),
    ]
    .into_iter()
    .chain(
        [
            (
                "generating and executing: transport error (Unavailable, HTTP 503): backend gone",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (HTTP 500): oops",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "generating and executing: UNAVAILABLE (code 503): backend gone",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "generating and executing: transport error (NotFound, HTTP 404): Requested entity \
                 was not found.: NOT_FOUND (code 404): Requested entity was not found.",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "generating and executing: transport error (NotFound, HTTP 404): Requested entity \
                 was not found.",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (NOT_FOUND, HTTP 404): Requested entity was not found.",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "generating and executing: NOT_FOUND (code 404): Requested entity was not found.",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "generating and executing: transport error (NotFound, HTTP 404): models/gemini-99 \
                 is not found: NOT_FOUND (code 404): models/gemini-99 is not found",
                TurnErrorClass::Failed,
            ),
            (
                "NOT_FOUND (code 404): models/gemini-99 is not found",
                TurnErrorClass::Failed,
            ),
            (
                "transport error (NotFound, HTTP 404): Requested entity was not found. Check the \
                 model id.",
                TurnErrorClass::Failed,
            ),
            (
                "transport error (HTTP 404): Requested entity was not found.",
                TurnErrorClass::Failed,
            ),
            (
                "transport error (InvalidArgument, HTTP 400): Requested entity was not found.",
                TurnErrorClass::Failed,
            ),
            (
                "generating and executing: unknown model key MODEL_PLACEHOLDER_M427: model not \
                 found",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "generating and executing: unknown model key\nMODEL_PLACEHOLDER_M427: model not \
                 found\nError ID: 1428520e-67a5-4ac2-91c7-b3125400b03a-587",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (NotFound, HTTP 404): unknown model key MODEL_PLACEHOLDER_M427: \
                 model not found: NOT_FOUND (code 404): unknown model key MODEL_PLACEHOLDER_M427: \
                 model not found",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "NOT_FOUND (code 404): unknown model key MODEL_PLACEHOLDER_M427: model not found",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (InvalidArgument, HTTP 400): unknown model key \
                 MODEL_PLACEHOLDER_M427: model not found",
                TurnErrorClass::Failed,
            ),
            (
                "unknown model key : model not found",
                TurnErrorClass::Failed,
            ),
            (
                "unknown model key two words: model not found",
                TurnErrorClass::Failed,
            ),
            (
                "unknown model key MODEL_PLACEHOLDER_M427: model not found for org",
                TurnErrorClass::Failed,
            ),
            (
                "transport error (Unavailable): backend gone",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (Internal): boom",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (DeadlineExceeded)",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (DEADLINE_EXCEEDED): slow",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (Unavailable, HTTP 400): request timeout",
                TurnErrorClass::Failed,
            ),
            (
                "INVALID_ARGUMENT (code 400): connection reset",
                TurnErrorClass::Failed,
            ),
            (
                "transport error (InvalidArgument): bad request",
                TurnErrorClass::Failed,
            ),
            (
                "invalid selector: field[2] (code 503) is not a valid key",
                TurnErrorClass::Failed,
            ),
            (
                "transport error (Unavailable): backend exited (code 127)",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "API Error: Overloaded (code 127)",
                TurnErrorClass::PausedOverloaded,
            ),
            (
                "transport error (Unavailable): UNAVAILABLE (code 14)",
                TurnErrorClass::PausedOverloaded,
            ),
        ]
        .map(|(text, class)| ("ERROR", text, class, text)),
    ) {
        let payload = with(
            &hook_payload(),
            [
                ("terminationReason", json!(reason)),
                ("fullyIdle", json!(true)),
                ("error", json!(text)),
            ],
        );
        let decoded = hook_output(&AntigravityAdapter, "Stop", &payload);
        let marker = decoded
            .turn_error()
            .unwrap_or_else(|| panic!("expected marker for {text:?}"));
        assert_eq!(marker.class, expected_class, "{text:?}");
        assert_eq!(marker.label.as_deref(), Some(expected_label), "{text:?}");
        assert!(!marker.ended_turn);
        assert_eq!(marker.model, None);
        assert_eq!(
            decoded.lifecycle().map(|obs| &obs.signal),
            Some(&LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            }),
            "{text:?}"
        );
    }

    for (label, payload) in [
        (
            "empty error string",
            with(
                &hook_payload(),
                [
                    ("terminationReason", json!("ERROR")),
                    ("fullyIdle", json!(true)),
                    ("error", json!("")),
                ],
            ),
        ),
        (
            "whitespace-only error string",
            with(
                &hook_payload(),
                [
                    ("terminationReason", json!("ERROR")),
                    ("fullyIdle", json!(true)),
                    ("error", json!("   \n\t  ")),
                ],
            ),
        ),
        (
            "object error",
            with(
                &hook_payload(),
                [
                    ("terminationReason", json!("ERROR")),
                    ("fullyIdle", json!(true)),
                    ("error", json!({"message": "Individual quota reached"})),
                ],
            ),
        ),
        (
            "bare compact close",
            with(
                &hook_payload(),
                [
                    ("lastUserInput", json!("/compact")),
                    ("terminationReason", json!("TERMINAL_CUSTOM_HOOK")),
                    ("fullyIdle", json!(true)),
                    ("error", json!("Individual quota reached")),
                ],
            ),
        ),
        (
            "clean Stop without fullyIdle",
            with(
                &hook_payload(),
                [
                    ("terminationReason", json!("NO_TOOL_CALL")),
                    ("error", json!("")),
                ],
            ),
        ),
    ] {
        let decoded = hook_output(&AntigravityAdapter, "Stop", &payload);
        assert!(
            decoded.turn_error().is_none(),
            "{label} must set no turn error"
        );
    }

    let clean_no_idle = with(
        &hook_payload(),
        [
            ("terminationReason", json!("NO_TOOL_CALL")),
            ("error", json!("")),
        ],
    );
    let clean_decoded = hook_output(&AntigravityAdapter, "Stop", &clean_no_idle);
    assert!(clean_decoded.lifecycle().is_none());
    assert!(clean_decoded.turn_error().is_none());

    for (payload, expected_class, expected_label) in [
        (
            with(
                &hook_payload(),
                [
                    ("terminationReason", json!("ERROR")),
                    ("error", json!("Individual quota reached")),
                ],
            ),
            TurnErrorClass::PausedRateLimit,
            "Individual quota reached",
        ),
        (
            with(
                &hook_payload(),
                [(
                    "error",
                    json!(
                        "generating and executing: transport error (NotFound, HTTP 404): \
                         Requested entity was not found.: NOT_FOUND (code 404): Requested entity \
                         was not found."
                    ),
                )],
            ),
            TurnErrorClass::PausedOverloaded,
            "generating and executing: transport error (NotFound, HTTP 404): Requested entity was \
             not found.: NOT_FOUND (code 404): Requested entity was not found.",
        ),
    ] {
        let decoded = hook_output(&AntigravityAdapter, "Stop", &payload);
        assert_eq!(
            decoded.lifecycle().map(|obs| &obs.signal),
            Some(&LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            }),
            "failed Stop without fullyIdle must emit errored TurnEnded: {payload}"
        );
        let marker = decoded.turn_error().unwrap_or_else(|| {
            panic!("failed Stop without fullyIdle must set turn_error: {payload}")
        });
        assert_eq!(marker.class, expected_class, "{payload}");
        assert_eq!(marker.label.as_deref(), Some(expected_label), "{payload}");
    }
}
#[test]
fn quota_stops_set_a_rate_limit_marker_with_the_provider_sentence_and_refill() {
    use crate::agents::TurnErrorClass;

    const SENTENCE: &str =
        "Individual quota reached. Please upgrade your subscription to increase your limits.";
    let errored = LifecycleSignal::TurnEnded {
        errored: true,
        parked_on_background: false,
        turn_id: None,
    };
    let marker_of = |payload: &Value| {
        let decoded = hook_output(&AntigravityAdapter, "Stop", payload);
        let marker = decoded.turn_error().cloned();
        (
            decoded
                .lifecycle()
                .map(|observation| observation.signal.clone()),
            marker.map(|marker| (marker.class, marker.label)),
        )
    };
    let refill_after = |payload: &Value| {
        let decoded = hook_output(&AntigravityAdapter, "Stop", payload);
        let marker = decoded.turn_error()?;
        marker
            .refill_at
            .map(|refill| refill.duration_since(marker.at).as_secs())
    };
    let captured = json_value(include_str!("tests/fixtures/quota_stop.json"));
    let quota = Some((TurnErrorClass::PausedRateLimit, Some(SENTENCE.to_owned())));
    assert_eq!(marker_of(&captured), (Some(errored.clone()), quota.clone()));
    assert_eq!(refill_after(&captured), Some(121 * 3600 + 44 * 60 + 54));

    let transport = "generating and executing: transport error (ResourceExhausted, HTTP 429): ";
    let twice = |resets: &str| {
        format!("{transport}{SENTENCE}{resets}: RESOURCE_EXHAUSTED (code 429): {SENTENCE}{resets}")
    };
    for (error, refill) in [
        (
            format!("{transport}{SENTENCE} Resets in 1h26m55s."),
            Some(5215),
        ),
        (twice(" Resets in 1h26m55s."), Some(5215)),
        (twice(" Resets in 90m."), Some(5400)),
        (twice(" Resets in 42s."), Some(42)),
        (twice(" Resets in 1.5s."), Some(2)),
        (twice(" Resets in 2h0m0.25s."), Some(7201)),
        (twice(" Resets in 500ms."), Some(1)),
        (twice(" Resets in 750µs."), Some(1)),
        (twice(""), None),
        (twice(" Resets in -1h."), None),
        (twice(" Resets in soon."), None),
        (twice(" Resets in 3d."), None),
        (twice(" Resets in ."), None),
        (twice(" Resets in 100000000h."), None),
    ] {
        let payload = with(
            &captured,
            [
                ("error", json!(error)),
                ("conversationId", json!(SESSION_ID)),
            ],
        );
        assert_eq!(
            (marker_of(&payload), refill_after(&payload)),
            ((Some(errored.clone()), quota.clone()), refill),
            "{error}"
        );
    }

    for (reason, error) in [
        ("ERROR", json!("rate limit reached; retry later")),
        (
            "ERROR",
            json!({"message": "quota exhausted", "retryAfterSeconds": 30}),
        ),
        (
            "ERROR",
            json!("transport error (Unavailable, HTTP 503): backend unavailable"),
        ),
        ("ERROR", json!("429 Too Many Requests")),
        (
            "ERROR",
            json!(
                "generating and executing: transport error (Internal, HTTP 500): backend \
                 ResourceExhausted while serving request 74291"
            ),
        ),
        (
            "ERROR",
            json!({"message": "RESOURCE_EXHAUSTED (code 429): quota"}),
        ),
        ("MAX_INVOCATIONS", json!("")),
        ("MAX_TOKEN_BUDGET_EXCEEDED", json!(null)),
        ("max_steps_exceeded", json!("")),
    ] {
        let payload = with(
            &captured,
            [
                ("terminationReason", json!(reason)),
                ("error", error.clone()),
            ],
        );
        let (signal, marker) = marker_of(&payload);
        let label = error
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);
        assert_eq!(
            (signal, marker.map(|(_, label)| label)),
            (Some(errored.clone()), label.map(Some)),
            "{reason} {error}"
        );
    }
}
#[test]
fn stop_termination_reasons_fail_only_on_errors_and_limits() {
    let ended = |errored, parked_on_background| LifecycleSignal::TurnEnded {
        errored,
        parked_on_background,
        turn_id: None,
    };
    for (reason, failed) in [
        ("ERROR", true),
        ("MAX_INVOCATIONS", true),
        ("MAX_FORCED_INVOCATIONS", true),
        ("MAX_TOKEN_BUDGET_EXCEEDED", true),
        ("Max_Token_Budget_Exceeded", true),
        ("error", true),
        ("max_steps_exceeded", true),
        (" Max_Steps_Exceeded ", true),
        ("NO_TOOL_CALL", false),
        ("USER_CANCELED", false),
        ("TERMINAL_STEP_TYPE", false),
        ("TERMINAL_CUSTOM_HOOK", false),
        ("terminal_custom_hook", false),
        ("INJECTED_RESPONSE", false),
        ("no_tool_call", false),
        ("SOMETHING_NEW", false),
    ] {
        for fully_idle in [true, false] {
            let payload = with(
                &hook_payload(),
                [
                    ("terminationReason", json!(reason)),
                    ("fullyIdle", json!(fully_idle)),
                    ("error", json!("")),
                ],
            );
            assert_eq!(
                hook_signal(&AntigravityAdapter, "Stop", &payload),
                ended(failed, !fully_idle && !failed),
                "{reason} fullyIdle={fully_idle}"
            );
            let compact = with(&payload, [("lastUserInput", json!("/compact"))]);
            let expected = if reason.trim().eq_ignore_ascii_case("TERMINAL_CUSTOM_HOOK") {
                LifecycleSignal::CompactionEnded {
                    auto: Some(false),
                    failed,
                    echo: false,
                }
            } else {
                ended(failed, !fully_idle && !failed)
            };
            assert_eq!(
                hook_signal(&AntigravityAdapter, "Stop", &compact),
                expected,
                "{reason} with /compact fullyIdle={fully_idle}"
            );
        }
        let no_idle = with(&hook_payload(), [("terminationReason", json!(reason))]);
        assert_eq!(
            hook_observation(&AntigravityAdapter, "Stop", &no_idle)
                .map(|observation| observation.signal),
            failed.then(|| ended(true, false)),
            "{reason} with no fullyIdle"
        );
        let compact_no_idle = with(
            &hook_payload(),
            [
                ("terminationReason", json!(reason)),
                ("lastUserInput", json!("/compact")),
            ],
        );
        let expected_no_idle = if reason.trim().eq_ignore_ascii_case("TERMINAL_CUSTOM_HOOK") {
            Some(LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed,
                echo: false,
            })
        } else if failed {
            Some(ended(true, false))
        } else {
            None
        };
        assert_eq!(
            hook_observation(&AntigravityAdapter, "Stop", &compact_no_idle)
                .map(|observation| observation.signal),
            expected_no_idle,
            "{reason} with /compact and no fullyIdle"
        );
    }
}
struct AgyHome {
    _dir: tempfile::TempDir,
    paths: install::Paths,
    plugin: PathBuf,
    config: PathBuf,
}

impl AgyHome {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".gemini/config");
        let settings_dir = dir.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&settings_dir).unwrap();
        Self {
            paths: install::Paths {
                hooks: config_dir.join("hooks.json"),
                settings: settings_dir.join("settings.json"),
                state: dir.path().join("rimz/antigravity-statusline.json"),
            },
            plugin: config_dir.join("plugins/rimz"),
            config: config_dir.join("config.json"),
            _dir: dir,
        }
    }

    fn integration(&self) -> &'static install::AntigravityManagedIntegration {
        Box::leak(Box::new(install::AntigravityManagedIntegration::at(
            self.paths.clone(),
        )))
    }

    fn plugin_hooks(&self) -> PathBuf {
        self.plugin.join("hooks.json")
    }

    fn manifest(&self) -> PathBuf {
        self.plugin.join("plugin.json")
    }

    fn mcp_config(&self) -> PathBuf {
        self.plugin.join("mcp_config.json")
    }

    fn snapshot(&self) -> Vec<Option<Vec<u8>>> {
        [
            self.plugin_hooks(),
            self.mcp_config(),
            self.manifest(),
            self.paths.hooks.clone(),
            self.paths.settings.clone(),
            self.paths.state.clone(),
        ]
        .iter()
        .map(|path| std::fs::read(path).ok())
        .collect()
    }
}

fn legacy_global_rimz_hook() -> Value {
    let mut rimz = serde_json::Map::new();
    for hook in &ANTIGRAVITY_HOOKS {
        let handler = json!({"type": "command", "command": hook.command, "timeout": 5});
        let entry = match hook.config_matcher {
            Some(matcher) => json!({"matcher": matcher, "hooks": [handler]}),
            None => handler,
        };
        rimz.entry(hook.config_event.to_owned())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(entry);
    }
    Value::Object(rimz)
}

fn rimz_statusline(extra: Value) -> Value {
    let mut statusline = json!({"type": "command", "command": STATUS_LINE_COMMAND});
    for (key, value) in extra.as_object().unwrap() {
        statusline[key] = value.clone();
    }
    statusline
}

fn write_json(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

fn env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn report_paths(files: &[crate::agents::HookInstallFileReport]) -> Vec<(PathBuf, bool)> {
    files
        .iter()
        .map(|file| (file.path.clone(), file.existed))
        .collect()
}

#[test]
fn fresh_install_writes_the_plugin_and_settings_and_no_global_hooks() {
    let home = AgyHome::new();
    let managed = home.integration();
    assert!(!managed.installed(&env()));
    assert!(!managed.managed_artifacts_present(&env()));
    let preview = managed.preview(&env(), Default::default()).unwrap();
    assert_eq!(preview.planned_events, ANTIGRAVITY_EVENT_NAMES);
    assert_eq!(preview.status_line_change, Some(StatusLineChange::Added));
    let previewed: Vec<_> = preview.files.iter().map(|file| file.path.clone()).collect();
    assert_eq!(
        previewed,
        [
            home.plugin_hooks(),
            home.mcp_config(),
            home.manifest(),
            home.paths.settings.clone()
        ]
    );
    let report = managed.install(&env(), Default::default()).unwrap();
    assert_eq!(report.installed_events, ANTIGRAVITY_EVENT_NAMES);
    assert_eq!(
        report_paths(&report.files),
        [
            (home.plugin_hooks(), false),
            (home.mcp_config(), false),
            (home.manifest(), false),
            (home.paths.settings.clone(), false),
        ]
    );
    assert!(!home.paths.hooks.exists());
    assert_eq!(
        read_json(&home.mcp_config()),
        json!({"mcpServers": {"tools": {
            "command": "rimz",
            "args": ["mcp", "serve", "--launch-env"],
            "timeoutSeconds": crate::mcp::catalog::SERVER_CALL_TIMEOUT_SECS,
        }}})
    );
    assert!(
        read_json(&home.paths.settings).get("permissions").is_none(),
        "fresh install adds nothing to permissions"
    );
    assert!(!home.paths.state.exists());
    assert!(!home.config.exists());
    let manifest = read_json(&home.manifest());
    assert_eq!(manifest["name"], "rimz");
    assert_eq!(manifest["author"], "RimZ");
    let hooks = read_json(&home.plugin_hooks());
    assert_eq!(hooks, json!({"rimz": legacy_global_rimz_hook()}));
    assert!(hooks["rimz"].get("PreToolUse").is_none());
    assert_eq!(
        read_json(&home.paths.settings)["statusLine"],
        rimz_statusline(json!({"stack_with_default": true}))
    );
    assert!(managed.installed(&env()));
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .is_empty()
    );
    let once = home.snapshot();
    managed.install(&env(), Default::default()).unwrap();
    assert_eq!(home.snapshot(), once);
}

#[test]
fn install_hides_young_legacy_agent_files_and_prunes_stale_ones() {
    use std::time::{Duration, SystemTime};

    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();

    let agents_dir = home.plugin.join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let young = agents_dir.join("rimz-young-000000000000.md");
    let stale = agents_dir.join("rimz-stale-000000000000.md");
    let legacy = "---\nname: rimz-young-000000000000\ndescription: \"Written by RimZ for an antigravity launch\"\nmainAgent: true\ntools: [read_file]\n---\nBody.\n";
    std::fs::write(&young, legacy).unwrap();
    std::fs::write(&stale, legacy).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&young)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60))
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60))
        .unwrap();
    let before_mtime = std::fs::metadata(&young).unwrap().modified().unwrap();

    managed.install(&env(), Default::default()).unwrap();

    assert!(
        std::fs::read_to_string(&young)
            .unwrap()
            .contains("\nhidden: true\n")
    );
    let after_mtime = std::fs::metadata(&young).unwrap().modified().unwrap();
    let drift = after_mtime
        .duration_since(before_mtime)
        .or_else(|_| before_mtime.duration_since(after_mtime))
        .unwrap();
    assert!(drift < Duration::from_secs(2), "drift={drift:?}");
    assert!(!stale.exists());
}

#[test]
fn a_legacy_install_agy_stripped_migrates_into_the_plugin() {
    let home = AgyHome::new();
    let mine = json!({"Stop": [{"type": "command", "command": "my-stop", "timeout": 9}]});
    write_json(
        &home.paths.hooks,
        &json!({"mine": mine, "rimz": legacy_global_rimz_hook()}),
    );
    write_json(
        &home.paths.settings,
        &json!({
            "colorScheme": "tokyo night",
            "permissions": {"allow": ["mcp(rimz_tools/*)"]},
            "statusLine": rimz_statusline(json!({"stack_with_default": true}))
        }),
    );
    let managed = home.integration();
    assert!(!managed.installed(&env()));
    assert!(managed.managed_artifacts_present(&env()));
    assert_eq!(
        managed.outdated_files(&env(), Default::default()),
        vec![home.paths.hooks.clone(), home.paths.settings.clone()]
    );
    let preview = managed.preview(&env(), Default::default()).unwrap();
    let global = preview
        .files
        .iter()
        .find(|file| file.path == home.paths.hooks)
        .expect("the stripped global hooks file is previewed");
    assert!(!global.candidate.contains("rimz hooks feed"));
    let settings_preview = preview
        .files
        .iter()
        .find(|file| file.path == home.paths.settings)
        .expect("the stripped settings file is previewed");
    assert!(!settings_preview.candidate.contains("mcp(rimz_tools/*)"));
    assert_eq!(
        preview.status_line_change,
        Some(StatusLineChange::Unchanged)
    );
    managed.install(&env(), Default::default()).unwrap();
    assert_eq!(read_json(&home.paths.hooks), json!({"mine": mine}));
    assert_eq!(
        read_json(&home.paths.settings),
        json!({
            "colorScheme": "tokyo night",
            "statusLine": rimz_statusline(json!({"stack_with_default": true}))
        })
    );
    assert!(!home.paths.state.exists());
    assert!(managed.installed(&env()));
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .is_empty()
    );
    let once = home.snapshot();
    managed.install(&env(), Default::default()).unwrap();
    assert_eq!(home.snapshot(), once);
}

#[test]
fn a_legacy_marked_statusline_moves_its_original_into_the_record() {
    let home = AgyHome::new();
    let original =
        json!({"type": "command", "command": "my-statusline --compact", "custom": "kept"});
    write_json(
        &home.paths.settings,
        &json!({"statusLine": rimz_statusline(json!({
            "stack_with_default": false,
            "_rimz_managed": true,
            "_rimz_wrapped": original,
        }))}),
    );
    let managed = home.integration();
    assert_eq!(
        managed.wrapped_status_line_command(&env()).as_deref(),
        Some("my-statusline --compact")
    );
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .contains(&home.paths.settings)
    );
    let preview = managed.preview(&env(), Default::default()).unwrap();
    assert!(
        preview
            .files
            .iter()
            .any(|file| file.path == home.paths.state)
    );
    let report = managed.install(&env(), Default::default()).unwrap();
    assert!(
        report_paths(&report.files).contains(&(home.paths.state.clone(), false)),
        "the displaced-statusline record is a receipt row"
    );
    assert_eq!(
        read_json(&home.paths.state),
        json!({"statusLine": original})
    );
    assert_eq!(
        read_json(&home.paths.settings)["statusLine"],
        rimz_statusline(json!({"stack_with_default": false}))
    );
    assert_eq!(
        managed.wrapped_status_line_command(&env()).as_deref(),
        Some("my-statusline --compact")
    );
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .is_empty()
    );
    managed.uninstall(&env()).unwrap();
    assert_eq!(read_json(&home.paths.settings)["statusLine"], original);
    assert!(!home.paths.state.exists());
    assert!(!home.plugin.exists());
    assert!(!managed.managed_artifacts_present(&env()));
}

#[test]
fn uninstall_removes_a_symlinked_statusline_records_target_and_keeps_the_link() {
    let home = AgyHome::new();
    let managed = home.integration();
    let target = home._dir.path().join("record.json");
    std::fs::create_dir_all(home.paths.state.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &home.paths.state).unwrap();
    std::fs::write(
        &home.paths.settings,
        json!({"statusLine": {"type": "command", "command": "my-line"}}).to_string(),
    )
    .unwrap();
    managed.install(&env(), Default::default()).unwrap();
    assert!(target.is_file());
    managed.uninstall(&env()).unwrap();
    assert!(!target.exists());
    assert!(home.paths.state.is_symlink());
}

#[test]
fn a_complete_plugin_beside_a_surviving_global_handler_is_not_installed() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    write_json(
        &home.paths.hooks,
        &json!({"rimz": legacy_global_rimz_hook()}),
    );
    assert!(!managed.installed(&env()));
    assert_eq!(
        managed.outdated_files(&env(), Default::default()),
        std::slice::from_ref(&home.paths.hooks)
    );
    managed.install(&env(), Default::default()).unwrap();
    assert_eq!(read_json(&home.paths.hooks), json!({}));
    assert!(managed.installed(&env()));
}

#[test]
fn a_user_rimz_hook_in_the_global_file_stays_untouched() {
    for (label, contents) in [
        (
            "user rimz hook",
            r#"{"rimz":{"Stop":[{"type":"command","command":"user-command"}]}}"#,
        ),
        (
            "marker outside handler position",
            r#"{"notes":{"command":"rimz hooks feed --source antigravity"},"user":{"Stop":[{"type":"command","command":"user-command","meta":{"command":"rimz hooks feed --source antigravity"}}]}}"#,
        ),
    ] {
        let home = AgyHome::new();
        std::fs::write(&home.paths.hooks, contents).unwrap();
        let before = std::fs::read(&home.paths.hooks).unwrap();
        let managed = home.integration();
        assert!(!managed.managed_artifacts_present(&env()), "{label}");
        assert!(
            managed
                .outdated_files(&env(), Default::default())
                .is_empty(),
            "{label}"
        );
        let report = managed.uninstall(&env()).unwrap();
        assert!(report.removed_events.is_empty(), "{label}: {report:?}");
        assert_eq!(std::fs::read(&home.paths.hooks).unwrap(), before, "{label}");
        let preview = managed.preview(&env(), Default::default()).unwrap();
        assert!(
            preview
                .files
                .iter()
                .all(|file| file.path != home.paths.hooks),
            "{label}"
        );
        managed.install(&env(), Default::default()).unwrap();
        assert_eq!(std::fs::read(&home.paths.hooks).unwrap(), before, "{label}");
        assert!(managed.installed(&env()), "{label}");
        managed.uninstall(&env()).unwrap();
        assert_eq!(std::fs::read(&home.paths.hooks).unwrap(), before, "{label}");
    }
}

#[test]
fn a_plugin_path_rimz_does_not_own_is_refused_and_left() {
    for case in [
        "file",
        "symlink",
        "foreign manifest",
        "manifest-less user hooks",
        "manifest-less user server",
        "symlinked plugin file",
    ] {
        let home = AgyHome::new();
        std::fs::create_dir_all(home.plugin.parent().unwrap()).unwrap();
        match case {
            "file" => std::fs::write(&home.plugin, "not a plugin").unwrap(),
            "symlink" => {
                let target = home.plugin.with_file_name("elsewhere");
                std::fs::create_dir_all(&target).unwrap();
                std::os::unix::fs::symlink(&target, &home.plugin).unwrap();
            }
            "manifest-less user hooks" => write_json(
                &home.plugin_hooks(),
                &json!({"mine": {"Stop": [{"type": "command", "command": "my-stop"}]}}),
            ),
            "manifest-less user server" => write_json(
                &home.mcp_config(),
                &json!({"mcpServers": {"mine": {"command": "my-server"}}}),
            ),
            "symlinked plugin file" => {
                write_json(&home.manifest(), &json!({"name": "rimz", "author": "RimZ"}));
                let target = home.plugin.with_file_name("elsewhere.json");
                std::fs::write(&target, "{}").unwrap();
                std::os::unix::fs::symlink(&target, home.plugin_hooks()).unwrap();
            }
            _ => write_json(
                &home.manifest(),
                &json!({"name": "rimz", "author": "someone else"}),
            ),
        }
        write_json(&home.paths.settings, &json!({"theme": "dark"}));
        let before = home.snapshot();
        let managed = home.integration();
        let error = managed.install(&env(), Default::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&home.plugin.display().to_string()),
            "{case}: {error}"
        );
        assert!(
            managed.preview(&env(), Default::default()).is_err(),
            "{case}"
        );
        assert_eq!(home.snapshot(), before, "{case}");
        assert!(!managed.installed(&env()), "{case}");
        assert!(!managed.managed_artifacts_present(&env()), "{case}");
        let report = managed.uninstall(&env()).unwrap();
        assert!(
            report.files.is_empty() && report.removed_events.is_empty(),
            "{case}: uninstall reports Antigravity untouched: {report:?}"
        );
        assert!(
            std::fs::symlink_metadata(&home.plugin).is_ok(),
            "{case}: uninstall leaves a plugin path RimZ does not own"
        );
        assert_eq!(home.snapshot(), before, "{case}");
    }
}

struct ScratchAgy {
    managed: &'static install::AntigravityManagedIntegration,
}

impl CoreCapability for ScratchAgy {
    fn spec(&self) -> &'static AgentSpec {
        &ANTIGRAVITY_DESCRIPTOR
    }
}
impl HookCapability for ScratchAgy {}
impl LaunchCapability for ScratchAgy {}
impl SessionCapability for ScratchAgy {}
impl TranscriptCapability for ScratchAgy {}
impl ContextCapability for ScratchAgy {}
impl AccountCapability for ScratchAgy {}
impl SpendingCapability for ScratchAgy {}
impl RuntimeControlCapability for ScratchAgy {}
impl InstallationCapability for ScratchAgy {
    fn managed_integration(&self) -> Option<&'static dyn crate::agents::ManagedIntegration> {
        Some(self.managed)
    }
}

#[test]
fn a_disabled_plugin_is_reported_and_preflight_returns_it_before_reinstalling() {
    let home = AgyHome::new();
    let managed = home.integration();
    let definition =
        crate::agents::AgentDefinition::new(Box::leak(Box::new(ScratchAgy { managed })));
    for config in [
        None,
        Some("{\"plugins\":{\"rimz\":{\"enabled\":true}}}"),
        Some("{\"plugins\":{\"other\":{\"enabled\":false}}}"),
        Some("not json"),
        Some("\u{feff}{\"plugins\":{\"rimz\":{\"enabled\":false}},,}"),
        Some("{\"plugins\":{\"rimz\":{\"enabled\":\"false\"}}}"),
    ] {
        if let Some(config) = config {
            std::fs::write(&home.config, config).unwrap();
        }
        assert!(managed.hooks_disabled(&env()).is_none(), "{config:?}");
    }
    std::fs::write(
        &home.config,
        "\u{feff}{\n  // agy writes this file\n  \"plugins\": {\"rimz\": {\"enabled\": false}},\n}\n",
    )
    .unwrap();
    for installed in [false, true] {
        if installed {
            managed.install(&env(), Default::default()).unwrap();
            assert!(
                managed.installed(&env()),
                "installed stays a statement about files"
            );
        }
        let Some(crate::agents::HookPreflightErr::HooksDisabled { reason, fix }) =
            managed.hooks_disabled(&env())
        else {
            panic!("a disabled plugin must answer hooks_disabled");
        };
        assert!(
            reason.contains(&home.config.display().to_string()),
            "{reason}"
        );
        assert!(reason.contains("plugins.rimz.enabled"), "{reason}");
        assert_eq!(fix, "agy plugin enable rimz");
        let preflight = crate::agents::preflight_hooks(
            &definition,
            &env(),
            crate::agents::TurnLifecycleNeed::None,
        );
        assert!(
            matches!(preflight, Err(crate::agents::HookPreflightErr::HooksDisabled { ref fix, .. }) if fix == "agy plugin enable rimz"),
            "installed={installed}: {preflight:?}"
        );
    }
}

#[test]
fn a_statusline_the_user_replaced_is_left_by_uninstall_and_wrapped_by_install() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    let replaced = json!({"type": "command", "command": "user-statusline"});
    write_json(&home.paths.settings, &json!({"statusLine": replaced}));
    assert!(!managed.installed(&env()));
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .is_empty()
    );
    managed.uninstall(&env()).unwrap();
    assert_eq!(read_json(&home.paths.settings)["statusLine"], replaced);
    let preview = managed.preview(&env(), Default::default()).unwrap();
    assert_eq!(
        preview.status_line_change,
        Some(StatusLineChange::Wrapping {
            original: "user-statusline".to_owned()
        })
    );
    managed.install(&env(), Default::default()).unwrap();
    assert_eq!(
        read_json(&home.paths.state),
        json!({"statusLine": replaced})
    );
    assert_eq!(
        managed.wrapped_status_line_command(&env()).as_deref(),
        Some("user-statusline")
    );
    managed.uninstall(&env()).unwrap();
    assert_eq!(read_json(&home.paths.settings)["statusLine"], replaced);
}

#[test]
fn hook_install_accepts_only_object_statuslines() {
    let home = AgyHome::new();
    let managed = home.integration();
    let object = json!({"custom": "kept", "stack_with_default": false});
    write_json(&home.paths.settings, &json!({"statusLine": object}));
    assert_eq!(
        managed
            .preview(&env(), Default::default())
            .unwrap()
            .status_line_change,
        Some(StatusLineChange::Added)
    );
    managed.install(&env(), Default::default()).unwrap();
    let installed = read_json(&home.paths.settings);
    assert_eq!(installed["statusLine"]["stack_with_default"], false);
    assert_eq!(read_json(&home.paths.state)["statusLine"], object);
    managed.uninstall(&env()).unwrap();
    assert_eq!(read_json(&home.paths.settings)["statusLine"], object);

    let home = AgyHome::new();
    let managed = home.integration();
    std::fs::write(&home.paths.settings, br#"{"statusLine":"user command"}"#).unwrap();
    let before = home.snapshot();
    let error = managed.install(&env(), Default::default()).unwrap_err();
    assert!(error.to_string().contains("to be a JSON object"), "{error}");
    assert_eq!(home.snapshot(), before);
    assert!(!home.plugin.exists());
}

#[test]
fn uninstall_reaches_each_artifact_alone() {
    for artifact in ["plugin", "empty plugin dir", "global handler", "statusline"] {
        let home = AgyHome::new();
        let managed = home.integration();
        match artifact {
            "plugin" => {
                managed.install(&env(), Default::default()).unwrap();
                std::fs::remove_file(&home.paths.settings).unwrap();
            }
            "empty plugin dir" => std::fs::create_dir_all(&home.plugin).unwrap(),
            "global handler" => write_json(
                &home.paths.hooks,
                &json!({"mine": {"Stop": []}, "rimz": legacy_global_rimz_hook()}),
            ),
            _ => write_json(
                &home.paths.settings,
                &json!({"theme": "dark", "statusLine": rimz_statusline(json!({}))}),
            ),
        }
        assert!(managed.managed_artifacts_present(&env()), "{artifact}");
        let report = managed.uninstall(&env()).unwrap();
        assert!(!managed.managed_artifacts_present(&env()), "{artifact}");
        assert!(!home.plugin.exists(), "{artifact}");
        match artifact {
            "plugin" => assert_eq!(report.removed_events, ANTIGRAVITY_EVENT_NAMES),
            "empty plugin dir" => assert!(report.removed_events.is_empty(), "{report:?}"),
            "global handler" => {
                assert_eq!(report.removed_events, ANTIGRAVITY_EVENT_NAMES);
                assert_eq!(read_json(&home.paths.hooks), json!({"mine": {"Stop": []}}));
            }
            _ => assert_eq!(read_json(&home.paths.settings), json!({"theme": "dark"})),
        }
    }
    let report = AgyHome::new().integration().uninstall(&env()).unwrap();
    assert!(
        report.files.is_empty() && report.removed_events.is_empty(),
        "never installed: {report:?}"
    );
}

#[test]
fn agent_files_in_the_plugin_survive_reinstall_and_leave_with_uninstall() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    let agent = home.plugin.join("agents/rimz-antigravity-000000000000.md");
    std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
    std::fs::write(&agent, "---\nname: rimz-antigravity-000000000000\n---\n").unwrap();
    assert!(managed.installed(&env()));
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .is_empty()
    );
    managed.install(&env(), Default::default()).unwrap();
    assert!(agent.exists());
    managed.uninstall(&env()).unwrap();
    assert!(!home.plugin.exists());
}

#[test]
fn reinstall_after_the_statusline_key_is_deleted_drops_the_stale_record() {
    let home = AgyHome::new();
    let managed = home.integration();
    write_json(
        &home.paths.settings,
        &json!({"statusLine": {"type": "command", "command": "user-statusline"}}),
    );
    managed.install(&env(), Default::default()).unwrap();
    assert!(home.paths.state.exists());
    write_json(&home.paths.settings, &json!({"theme": "dark"}));
    let preview = managed.preview(&env(), Default::default()).unwrap();
    let record = preview
        .files
        .iter()
        .find(|file| file.path == home.paths.state)
        .expect("the record's removal is previewed");
    assert!(record.existed && record.candidate.is_empty());
    let report = managed.install(&env(), Default::default()).unwrap();
    assert!(!home.paths.state.exists());
    assert!(
        report
            .files
            .iter()
            .any(|file| file.path == home.paths.state && file.existed),
        "the receipt lists the removed record"
    );
    assert_eq!(managed.wrapped_status_line_command(&env()), None);
    managed.uninstall(&env()).unwrap();
    assert_eq!(read_json(&home.paths.settings), json!({"theme": "dark"}));
}

#[test]
fn a_failed_record_write_leaves_the_global_handlers_the_only_hook_set() {
    let home = AgyHome::new();
    write_json(
        &home.paths.hooks,
        &json!({"rimz": legacy_global_rimz_hook()}),
    );
    write_json(
        &home.paths.settings,
        &json!({"statusLine": {"type": "command", "command": "user-statusline"}}),
    );
    std::fs::create_dir_all(&home.paths.state).unwrap();
    let before = home.snapshot();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap_err();
    assert!(
        !home.plugin.exists(),
        "a plugin beside the global handlers fires twice"
    );
    assert_eq!(home.snapshot(), before);
}

#[test]
fn a_settings_file_install_leaves_alone_previews_without_a_diff() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    let agy_formatted = serde_json::to_string(&read_json(&home.paths.settings)).unwrap();
    std::fs::write(&home.paths.settings, &agy_formatted).unwrap();
    let preview = managed.preview(&env(), Default::default()).unwrap();
    let settings = preview
        .files
        .iter()
        .find(|file| file.path == home.paths.settings)
        .expect("settings.json is previewed");
    assert_eq!(settings.original.as_deref(), Some(agy_formatted.as_str()));
    assert_eq!(settings.candidate, agy_formatted);
    managed.install(&env(), Default::default()).unwrap();
    assert_eq!(
        std::fs::read_to_string(&home.paths.settings).unwrap(),
        agy_formatted
    );
}

#[test]
fn a_bom_led_settings_file_reads_installed_and_a_rewrite_drops_the_bom() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    let written = std::fs::read_to_string(&home.paths.settings).unwrap();
    std::fs::write(&home.paths.settings, format!("\u{feff}{written}")).unwrap();
    assert!(managed.installed(&env()));
    assert!(managed.managed_artifacts_present(&env()));
    assert!(
        managed
            .outdated_files(&env(), Default::default())
            .is_empty()
    );

    write_json(&home.paths.settings, &json!({"colorScheme": "tokyo night"}));
    let unowned = std::fs::read_to_string(&home.paths.settings).unwrap();
    std::fs::write(&home.paths.settings, format!("\u{feff}{unowned}")).unwrap();
    assert!(!managed.installed(&env()));
    managed.install(&env(), Default::default()).unwrap();
    let rewritten = std::fs::read_to_string(&home.paths.settings).unwrap();
    assert!(!rewritten.starts_with('\u{feff}'), "{rewritten:?}");
    assert_eq!(
        read_json(&home.paths.settings)["colorScheme"],
        "tokyo night"
    );
    assert!(managed.installed(&env()));

    std::fs::write(&home.paths.settings, "\u{feff}{\"statusLine\": ").unwrap();
    assert!(!managed.installed(&env()));
    let error = managed
        .install(&env(), Default::default())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&home.paths.settings.display().to_string()),
        "{error}"
    );
}

#[test]
fn outdated_files_name_each_drifted_file() {
    let home = AgyHome::new();
    let managed = home.integration();
    let outdated = || managed.outdated_files(&env(), Default::default());
    assert!(outdated().is_empty());
    managed.install(&env(), Default::default()).unwrap();
    assert!(outdated().is_empty());
    let canonical = std::fs::read(home.plugin_hooks()).unwrap();
    let mut drift = read_json(&home.plugin_hooks());
    drift["rimz"]["Stop"][0]["timeout"] = json!(999);
    write_json(&home.plugin_hooks(), &drift);
    assert_eq!(outdated(), std::slice::from_ref(&home.plugin_hooks()));
    assert!(managed.installed(&env()));
    std::fs::write(home.plugin_hooks(), &canonical).unwrap();
    std::fs::remove_file(home.manifest()).unwrap();
    assert!(!managed.installed(&env()));
    assert_eq!(outdated(), [home.manifest()]);
    managed.install(&env(), Default::default()).unwrap();
    let mut settings = read_json(&home.paths.settings);
    settings["statusLine"]["_rimz_managed"] = json!(true);
    write_json(&home.paths.settings, &settings);
    assert_eq!(outdated(), std::slice::from_ref(&home.paths.settings));
    write_json(
        &home.paths.settings,
        &json!({"statusLine": {"type": "command", "command": "echo user"}}),
    );
    std::fs::write(&home.paths.hooks, "not json").unwrap();
    assert!(outdated().is_empty());
}

#[test]
fn plugin_installed_accepts_version_skew_and_refuses_incomplete_or_foreign_plugins() {
    type Setup = (&'static str, fn(&AgyHome), bool, &'static [&'static str]);
    let cases: &[Setup] = &[
        (
            "newer mcp entry with extra description and reordered keys",
            |home| {
                std::fs::write(
                    home.mcp_config(),
                    r#"{"mcpServers":{"tools":{"description":"RimZ tools","args":["mcp","serve","--launch-env"],"timeoutSeconds":600,"command":"rimz"}}}"#,
                )
                .unwrap();
            },
            true,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json with JSONC comment and trailing comma",
            |home| {
                std::fs::write(
                    home.mcp_config(),
                    "// RimZ server\n{\"mcpServers\":{\"tools\":{\"command\":\"rimz\",\"args\":[\"mcp\",\"serve\",\"--launch-env\",],},}}\n",
                )
                .unwrap();
            },
            true,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json with sibling server behind owned manifest",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {
                        "tools": {
                            "command": "rimz",
                            "args": ["mcp", "serve", "--launch-env"],
                        },
                        "mine": {"command": "my-server"},
                    }}),
                );
            },
            true,
            &["mcp_config.json"],
        ),
        (
            "pre-timeout mcp entry",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"tools": {
                        "command": "rimz",
                        "args": ["mcp", "serve", "--launch-env"],
                    }}}),
                );
            },
            true,
            &["mcp_config.json"],
        ),
        (
            "newer manifest with bumped version, extra key, and reordered keys",
            |home| {
                std::fs::write(
                    home.manifest(),
                    r#"{"author":"RimZ","extra":true,"version":"2.0.0","name":"rimz"}"#,
                )
                .unwrap();
            },
            true,
            &["plugin.json"],
        ),
        (
            "hooks with changed matcher, timeout, extra event, extra handler, and reordered keys",
            |home| {
                std::fs::write(
                    home.plugin_hooks(),
                    r#"{"rimz":{"Stop":[{"timeout":999,"command":"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event Stop","type":"command"},{"type":"command","command":"user-stop"}],"SessionStart":[{"type":"command","command":"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event SessionStart"}],"PostInvocation":[{"command":"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PostInvocation","type":"command"}],"PostToolUse":[{"hooks":[{"command":"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PostToolUse:edit","type":"command"}],"matcher":"^(write_file)$"}],"PreInvocation":[{"command":"RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PreInvocation","type":"command"}]}}"#,
                )
                .unwrap();
            },
            true,
            &["hooks.json"],
        ),
        (
            "hooks with leading UTF-8 BOM",
            |home| {
                let canonical = std::fs::read_to_string(home.plugin_hooks()).unwrap();
                std::fs::write(home.plugin_hooks(), format!("\u{feff}{canonical}")).unwrap();
            },
            true,
            &["hooks.json"],
        ),
        (
            "hooks.json with JSONC comment",
            |home| {
                let canonical = std::fs::read_to_string(home.plugin_hooks()).unwrap();
                std::fs::write(home.plugin_hooks(), format!("// comment\n{canonical}")).unwrap();
            },
            false,
            &["hooks.json"],
        ),
        (
            "hooks.json with trailing comma",
            |home| {
                let canonical = std::fs::read_to_string(home.plugin_hooks()).unwrap();
                let last_brace = canonical.rfind('}').unwrap();
                let mut trailing = canonical.clone();
                trailing.insert(last_brace, ',');
                std::fs::write(home.plugin_hooks(), trailing).unwrap();
            },
            false,
            &["hooks.json"],
        ),
        (
            "hooks.json with rimz hook object disabled",
            |home| {
                let mut hooks = read_json(&home.plugin_hooks());
                hooks["rimz"]["enabled"] = json!(false);
                write_json(&home.plugin_hooks(), &hooks);
            },
            false,
            &["hooks.json"],
        ),
        (
            "hooks missing Stop event",
            |home| {
                let mut hooks = read_json(&home.plugin_hooks());
                hooks["rimz"].as_object_mut().unwrap().remove("Stop");
                write_json(&home.plugin_hooks(), &hooks);
            },
            false,
            &["hooks.json"],
        ),
        (
            "hooks with Stop holding only a foreign handler",
            |home| {
                let mut hooks = read_json(&home.plugin_hooks());
                hooks["rimz"]["Stop"] = json!([{"type": "command", "command": "user-stop"}]);
                write_json(&home.plugin_hooks(), &hooks);
            },
            false,
            &["hooks.json"],
        ),
        (
            "hooks with PostToolUse missing owned handler",
            |home| {
                let mut hooks = read_json(&home.plugin_hooks());
                hooks["rimz"]["PostToolUse"] = json!([{"matcher": ".*", "hooks": []}]);
                write_json(&home.plugin_hooks(), &hooks);
            },
            false,
            &["hooks.json"],
        ),
        (
            "hooks with marker outside handler position",
            |home| {
                let mut hooks = read_json(&home.plugin_hooks());
                hooks["rimz"]["Stop"] = json!([{
                    "type": "command",
                    "command": "user-stop",
                    "meta": {"command": "rimz hooks feed --source antigravity --event Stop"},
                }]);
                write_json(&home.plugin_hooks(), &hooks);
            },
            false,
            &["hooks.json"],
        ),
        (
            "missing mcp_config.json",
            |home| std::fs::remove_file(home.mcp_config()).unwrap(),
            false,
            &["mcp_config.json"],
        ),
        (
            "empty mcp_config.json",
            |home| std::fs::write(home.mcp_config(), "").unwrap(),
            false,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json with wrong command",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"tools": {
                        "command": "other",
                        "args": ["mcp", "serve", "--launch-env"],
                    }}}),
                );
            },
            false,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json missing --launch-env arg",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"tools": {
                        "command": "rimz",
                        "args": ["mcp", "serve"],
                    }}}),
                );
            },
            false,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json with extra arg",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"tools": {
                        "command": "rimz",
                        "args": ["mcp", "serve", "--launch-env", "--extra"],
                    }}}),
                );
            },
            false,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json under wrong server key",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"other": {
                        "command": "rimz",
                        "args": ["mcp", "serve", "--launch-env"],
                    }}}),
                );
            },
            false,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json with tools server disabled",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"tools": {
                        "command": "rimz",
                        "args": ["mcp", "serve", "--launch-env"],
                        "disabled": true,
                    }}}),
                );
            },
            false,
            &["mcp_config.json"],
        ),
        (
            "mcp_config.json with tools server enabled false",
            |home| {
                write_json(
                    &home.mcp_config(),
                    &json!({"mcpServers": {"tools": {
                        "command": "rimz",
                        "args": ["mcp", "serve", "--launch-env"],
                        "enabled": false,
                    }}}),
                );
            },
            false,
            &["mcp_config.json"],
        ),
        (
            "foreign manifest",
            |home| {
                write_json(
                    &home.manifest(),
                    &json!({"name": "rimz", "author": "someone else"}),
                );
            },
            false,
            &[],
        ),
        (
            "missing manifest",
            |home| std::fs::remove_file(home.manifest()).unwrap(),
            false,
            &["plugin.json"],
        ),
        (
            "symlinked mcp_config.json",
            |home| {
                let target = home.plugin.with_file_name("elsewhere-mcp.json");
                std::fs::copy(home.mcp_config(), &target).unwrap();
                std::fs::remove_file(home.mcp_config()).unwrap();
                std::os::unix::fs::symlink(&target, home.mcp_config()).unwrap();
            },
            false,
            &[],
        ),
    ];

    let mut actual = Vec::with_capacity(cases.len());
    let mut expected = Vec::with_capacity(cases.len());
    for &(label, mutate, expect_installed, expect_outdated) in cases {
        let home = AgyHome::new();
        let managed = home.integration();
        let definition =
            crate::agents::AgentDefinition::new(Box::leak(Box::new(ScratchAgy { managed })));
        managed.install(&env(), Default::default()).unwrap();
        mutate(&home);
        let installed = managed.installed(&env());
        let preflight_ok = match crate::agents::preflight_hooks(
            &definition,
            &env(),
            crate::agents::TurnLifecycleNeed::Required,
        ) {
            Ok(()) => true,
            Err(crate::agents::HookPreflightErr::HooksMissing) => false,
            Err(other) => panic!("{label}: unexpected preflight error {other:?}"),
        };
        let outdated: Vec<String> = managed
            .outdated_files(&env(), Default::default())
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        actual.push((label, installed, preflight_ok, outdated));
        expected.push((
            label,
            expect_installed,
            expect_installed,
            expect_outdated
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn a_plugin_lacking_rimz_mcp_config_is_missing_while_skewed_entries_stay_installed() {
    let pre_timeout = serde_json::to_string_pretty(&json!({"mcpServers": {"tools": {
        "command": "rimz",
        "args": ["mcp", "serve", "--launch-env"],
    }}}))
    .unwrap();
    let newer_entry = serde_json::to_string_pretty(&json!({"mcpServers": {"tools": {
        "command": "rimz",
        "args": ["mcp", "serve", "--launch-env"],
        "timeoutSeconds": 600,
        "description": "RimZ tools",
    }}}))
    .unwrap();
    for (stale, expect_installed) in [
        (None, false),
        (Some(""), false),
        (Some(r#"{"mcpServers": {}}"#), false),
        (Some(pre_timeout.as_str()), true),
        (Some(newer_entry.as_str()), true),
    ] {
        let home = AgyHome::new();
        let managed = home.integration();
        managed.install(&env(), Default::default()).unwrap();
        let canonical = std::fs::read(home.mcp_config()).unwrap();
        match stale {
            None => std::fs::remove_file(home.mcp_config()).unwrap(),
            Some(bytes) => std::fs::write(home.mcp_config(), bytes).unwrap(),
        }
        assert_eq!(managed.installed(&env()), expect_installed, "{stale:?}");
        assert!(managed.managed_artifacts_present(&env()), "{stale:?}");
        assert_eq!(
            managed.outdated_files(&env(), Default::default()),
            [home.mcp_config()],
            "{stale:?}"
        );
        let state = managed.shipped_mcp_server(&env()).unwrap().state;
        let expected = match stale {
            None => crate::agents::ShippedMcpState::Missing,
            Some(_) => crate::agents::ShippedMcpState::Drifted,
        };
        assert_eq!(state, expected, "{stale:?}");
        managed.install(&env(), Default::default()).unwrap();
        assert_eq!(std::fs::read(home.mcp_config()).unwrap(), canonical);
        assert!(managed.installed(&env()), "{stale:?}");
        assert_eq!(
            managed.shipped_mcp_server(&env()).unwrap().state,
            crate::agents::ShippedMcpState::Current,
            "{stale:?}"
        );
    }

    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    let shipped = managed.shipped_mcp_server(&env()).unwrap();
    assert_eq!(
        (shipped.name, shipped.config, shipped.state),
        (
            "rimz_tools",
            home.mcp_config(),
            crate::agents::ShippedMcpState::Current
        )
    );
    write_json(
        &home.config,
        &json!({"plugins": {"rimz": {"enabled": false}}}),
    );
    assert!(matches!(
        managed.shipped_mcp_server(&env()).unwrap().state,
        crate::agents::ShippedMcpState::Disabled { fix, .. } if fix == "agy plugin enable rimz"
    ));

    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    std::fs::remove_file(home.manifest()).unwrap();
    std::fs::remove_file(&home.paths.settings).unwrap();
    assert!(!managed.installed(&env()));
    assert!(managed.managed_artifacts_present(&env()));
    assert_eq!(
        managed.outdated_files(&env(), Default::default()),
        [home.manifest()]
    );
    managed.install(&env(), Default::default()).unwrap();
    assert!(managed.installed(&env()));

    let disabled_entry = serde_json::to_string_pretty(&json!({"mcpServers": {"tools": {
        "command": "rimz",
        "args": ["mcp", "serve", "--launch-env"],
        "disabled": true,
    }}}))
    .unwrap();
    for skewed in [
        pre_timeout.as_str(),
        newer_entry.as_str(),
        disabled_entry.as_str(),
    ] {
        let home = AgyHome::new();
        let managed = home.integration();
        managed.install(&env(), Default::default()).unwrap();
        let canonical = std::fs::read(home.mcp_config()).unwrap();
        std::fs::remove_file(home.manifest()).unwrap();
        std::fs::remove_file(&home.paths.settings).unwrap();
        std::fs::write(home.mcp_config(), skewed).unwrap();
        assert!(!managed.installed(&env()), "{skewed}");
        managed.preview(&env(), Default::default()).unwrap();
        assert!(managed.managed_artifacts_present(&env()), "{skewed}");
        assert_eq!(
            managed.outdated_files(&env(), Default::default()),
            [home.mcp_config(), home.manifest()],
            "{skewed}"
        );
        assert_eq!(
            managed.shipped_mcp_server(&env()).unwrap().state,
            crate::agents::ShippedMcpState::Drifted,
            "{skewed}"
        );
        managed.install(&env(), Default::default()).unwrap();
        assert!(managed.installed(&env()), "{skewed}");
        assert_eq!(std::fs::read(home.mcp_config()).unwrap(), canonical);
        assert_eq!(
            managed.shipped_mcp_server(&env()).unwrap().state,
            crate::agents::ShippedMcpState::Current,
            "{skewed}"
        );

        let home = AgyHome::new();
        let managed = home.integration();
        managed.install(&env(), Default::default()).unwrap();
        std::fs::remove_file(home.manifest()).unwrap();
        std::fs::remove_file(&home.paths.settings).unwrap();
        std::fs::write(home.mcp_config(), skewed).unwrap();
        managed.uninstall(&env()).unwrap();
        assert!(!home.plugin.exists(), "{skewed}");
        assert!(!managed.managed_artifacts_present(&env()), "{skewed}");
    }

    let foreign_mcp_cases = [
        r#"{"mcpServers": {}}"#,
        r#"{"mcpServers":{"tools":{"command":"rimz","args":["mcp","serve","--launch-env"]},"mine":{"command":"my-server"}}}"#,
        r#"{"mcpServers":{"tools":{"command":"rimz","args":["mcp","serve","--launch-env"]}},"extra":true}"#,
    ];
    for foreign in foreign_mcp_cases {
        let home = AgyHome::new();
        let managed = home.integration();
        managed.install(&env(), Default::default()).unwrap();
        std::fs::remove_file(home.manifest()).unwrap();
        std::fs::remove_file(&home.paths.settings).unwrap();
        std::fs::write(home.mcp_config(), foreign).unwrap();
        assert!(!managed.managed_artifacts_present(&env()), "{foreign}");
        assert!(
            managed
                .outdated_files(&env(), Default::default())
                .is_empty(),
            "{foreign}"
        );
        let preview_err = managed
            .preview(&env(), Default::default())
            .unwrap_err()
            .to_string();
        assert!(
            preview_err.contains("not a RimZ-owned agy plugin"),
            "{foreign}: {preview_err}"
        );
        let install_err = managed
            .install(&env(), Default::default())
            .unwrap_err()
            .to_string();
        assert!(
            install_err.contains("not a RimZ-owned agy plugin"),
            "{foreign}: {install_err}"
        );
        managed.uninstall(&env()).unwrap();
        assert!(home.plugin.exists(), "{foreign}");
        assert_eq!(std::fs::read_to_string(home.mcp_config()).unwrap(), foreign);
    }
}

#[test]
fn install_and_uninstall_strip_the_leftover_mcp_rule_and_keep_user_rules() {
    const RULE: &str = "mcp(rimz_tools/*)";
    let on = crate::agents::HookInstallOptions {
        allow_routine_rimz: true,
    };
    let off = crate::agents::HookInstallOptions {
        allow_routine_rimz: false,
    };

    for options in [on, off] {
        let home = AgyHome::new();
        let managed = home.integration();
        let permissions = || read_json(&home.paths.settings)["permissions"].clone();
        managed.install(&env(), options).unwrap();
        assert!(
            read_json(&home.paths.settings).get("permissions").is_none(),
            "fresh install adds no permissions ({options:?})"
        );
        assert!(managed.outdated_files(&env(), options).is_empty());

        write_json(
            &home.paths.settings,
            &json!({
                "theme": "dark",
                "statusLine": rimz_statusline(json!({"stack_with_default": true})),
                "permissions": {"allow": ["command(ls)", RULE], "deny": ["command(rm)"]}
            }),
        );
        assert!(
            managed.installed(&env()),
            "a leftover saved rule leaves hooks installed ({options:?})"
        );
        assert_eq!(
            managed.outdated_files(&env(), options),
            vec![home.paths.settings.clone()],
            "a leftover saved rule makes settings outdated ({options:?})"
        );
        let preview = managed.preview(&env(), options).unwrap();
        let settings = preview
            .files
            .iter()
            .find(|file| file.path == home.paths.settings)
            .unwrap();
        assert!(
            settings.original.as_deref().unwrap().contains(RULE)
                && !settings.candidate.contains(RULE)
                && settings.candidate.contains("command(ls)"),
            "preview shows removal while keeping user rules ({options:?}): {}",
            settings.candidate
        );
        managed.install(&env(), options).unwrap();
        assert_eq!(
            permissions(),
            json!({"allow": ["command(ls)"], "deny": ["command(rm)"]}),
            "{options:?}"
        );
        assert_eq!(read_json(&home.paths.settings)["theme"], "dark");
        assert!(managed.outdated_files(&env(), options).is_empty());
        let once = home.snapshot();
        managed.install(&env(), options).unwrap();
        assert_eq!(home.snapshot(), once, "reinstall is idempotent");

        for before in [
            json!({"theme": "dark"}),
            json!({"theme": "dark", "permissions": {"allow": [RULE]}}),
        ] {
            let home = AgyHome::new();
            let managed = home.integration();
            write_json(&home.paths.settings, &before);
            managed.install(&env(), options).unwrap();
            let mut installed = read_json(&home.paths.settings);
            installed.as_object_mut().unwrap().remove("statusLine");
            assert_eq!(installed, json!({"theme": "dark"}), "{options:?} {before}");
            assert!(managed.outdated_files(&env(), options).is_empty());
        }

        for wrong_shape in [
            json!({"theme": "dark", "permissions": false}),
            json!({"theme": "dark", "permissions": {"allow": "not-an-array"}}),
        ] {
            let home = AgyHome::new();
            let managed = home.integration();
            managed.install(&env(), options).unwrap();
            let mut settings = wrong_shape.clone();
            settings["statusLine"] = rimz_statusline(json!({"stack_with_default": true}));
            write_json(&home.paths.settings, &settings);
            assert!(
                managed.outdated_files(&env(), options).is_empty(),
                "wrong-shaped permissions is not flagged outdated: {wrong_shape}"
            );
            managed.install(&env(), options).unwrap();
            assert_eq!(
                read_json(&home.paths.settings)["permissions"],
                wrong_shape["permissions"],
                "wrong-shaped permissions is left as it is: {wrong_shape}"
            );
        }
    }

    let home = AgyHome::new();
    let managed = home.integration();
    write_json(
        &home.paths.settings,
        &json!({"theme": "dark", "permissions": {"allow": ["command(ls)", RULE], "deny": ["command(rm)"]}}),
    );
    managed.uninstall(&env()).unwrap();
    assert_eq!(
        read_json(&home.paths.settings),
        json!({"theme": "dark", "permissions": {"allow": ["command(ls)"], "deny": ["command(rm)"]}})
    );

    let home = AgyHome::new();
    let managed = home.integration();
    write_json(
        &home.paths.settings,
        &json!({"theme": "dark", "permissions": {"allow": [RULE]}}),
    );
    managed.uninstall(&env()).unwrap();
    assert_eq!(read_json(&home.paths.settings), json!({"theme": "dark"}));
}

#[test]
fn wiring_inputs_name_every_file_the_answers_read() {
    let home = AgyHome::new();
    let paths = home
        .integration()
        .wiring_input_paths(&ANTIGRAVITY_DESCRIPTOR, &env());
    for path in [
        home.plugin_hooks(),
        home.manifest(),
        home.paths.hooks.clone(),
        home.config.clone(),
        home.paths.settings.clone(),
        home.paths.state.clone(),
    ] {
        assert!(
            paths.contains(&path),
            "{} missing from {paths:?}",
            path.display()
        );
    }
}

#[test]
fn statusline_projects_model_account_and_context_usage() {
    let context = AntigravityAdapter
        .observe_context(
            "antigravity",
            &json_value(r#"{"conversation_id":"11111111-1111-4111-8111-111111111111","version":"1.1.2","model":{"id":"Gemini 3.5 Flash (Medium)","display_name":"Gemini 3.5 Flash (Medium)"},"plan_tier":"ultra","email":"user@example.com","tool_confirmation_pending":true,"context_window":{"total_input_tokens":88244,"context_window_size":1048576,"used_percentage":8.4156,"remaining_percentage":91.5844,"current_usage":{"input_tokens":63382,"output_tokens":346,"cache_creation_input_tokens":0,"cache_read_input_tokens":20857}},"future_field":{"ignored":true}}"#),
        )
        .unwrap()
        .context;
    assert_eq!(context.model_id.as_deref(), Some(FLASH));
    assert_eq!(context.model_display_name.as_deref(), Some(FLASH));
    assert_eq!(context.effort.as_deref(), Some("medium"));
    assert_eq!(context.agent_version.as_deref(), Some("1.1.2"));
    assert_eq!(
        context.settle.map(|settle| settle.outcome),
        Some(crate::agents::TurnSettleOutcome::NativeWait)
    );
    let account = context.account.unwrap();
    assert_eq!(
        (
            account.plan.as_deref(),
            account.account_id.as_deref(),
            account.metered
        ),
        (Some("ultra"), Some("user@example.com"), Some(true))
    );
    let tokens = context.tokens.unwrap();
    let reading = tokens.reading().unwrap();
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        reading,
        tokens.context_window_size,
    );
    assert_eq!(
        (
            tokens.context_window_size,
            fill.tokens(),
            fill.display_percent(),
            reading.call().and_then(|c| c.raw_cache_read()),
        ),
        (Some(1_048_576), Some(88_244), Some(8), Some(20_857))
    );
    assert!(
        AntigravityAdapter
            .observe_context(
                "antigravity",
                &json!({"conversation_id": SESSION_ID, "tool_confirmation_pending": false})
            )
            .unwrap()
            .context
            .settle
            .is_none()
    );

    let partial = AntigravityAdapter
        .observe_context(
            "antigravity",
            &json!({
                "conversation_id": SESSION_ID,
                "version": 123,
                "model": {"id": 99, "display_name": "Gemini 3.5 Flash (Medium)", "effort": false},
                "plan_tier": ["ultra"],
                "email": "user@example.com",
                "tool_confirmation_pending": "true",
                "task_count": "0",
                "agent_state": "idle",
                "context_window": {
                    "total_input_tokens": 25_000,
                    "context_window_size": "big",
                    "used_percentage": 25,
                    "remaining_percentage": false,
                    "current_usage": {"input_tokens": "bad", "output_tokens": 40}
                }
            }),
        )
        .unwrap();
    assert!(!partial.provider_at_rest);
    assert!(partial.context.settle.is_none());
    assert_eq!(partial.context.agent_version, None);
    assert_eq!(partial.context.model_id, None);
    assert_eq!(partial.context.model_display_name.as_deref(), Some(FLASH));
    assert_eq!(partial.context.effort.as_deref(), Some("medium"));
    let account = partial.context.account.unwrap();
    assert_eq!(
        (account.plan, account.account_id.as_deref()),
        (None, Some("user@example.com"))
    );
    let tokens = partial.context.tokens.unwrap();
    assert_eq!(
        (
            tokens.context_window_size,
            tokens.reading_tokens(),
            tokens.reading_percent(),
            tokens.reading_call(),
        ),
        (None, Some(25_000), None, None)
    );
    assert_eq!(
        tokens.reading(),
        Some(
            crate::agents::context::reading::ContextReading::occupancy_only(
                crate::agents::context::reading::Occupancy::tokens(25_000),
                crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                partial.context.observed_at,
            )
        )
    );
    let null_nested = AntigravityAdapter
        .observe_context(
            "antigravity",
            &json!({"conversation_id": SESSION_ID, "model": null, "context_window": "bad", "version": "1.5.14"}),
        )
        .unwrap();
    assert_eq!(null_nested.context.agent_version.as_deref(), Some("1.5.14"));
}

#[test]
fn statusline_reads_current_context_tokens_from_total_input_tokens() {
    let tokens_for = |context_window: Value| {
        AntigravityAdapter
            .observe_context(
                "antigravity",
                &json!({
                    "conversation_id": SESSION_ID,
                    "context_window": context_window,
                }),
            )
            .unwrap()
            .context
            .tokens
            .unwrap()
    };

    let idle = tokens_for(json!({
        "total_input_tokens": 14_383,
        "total_output_tokens": 14,
        "context_window_size": 1_048_576,
        "used_percentage": 1.3716697692871094_f64,
        "remaining_percentage": 98.62833023071289_f64,
        "current_usage": {
            "input_tokens": 2_052,
            "output_tokens": 14,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 8_075
        }
    }));
    assert_eq!(
        idle.reading().and_then(|r| r.occupancy_tokens()),
        Some(14_383)
    );

    let transient = tokens_for(json!({
        "total_input_tokens": 10_141,
        "total_output_tokens": 102,
        "context_window_size": 1_048_576,
        "used_percentage": 0.9768486022949219_f64,
        "remaining_percentage": 99.02315139770508_f64,
        "current_usage": null
    }));
    assert_eq!(
        transient.reading().and_then(|r| r.occupancy_tokens()),
        Some(10_141)
    );

    let fallback = tokens_for(json!({
        "context_window_size": 1_048_576,
        "used_percentage": 2.8125_f64,
        "current_usage": {
            "input_tokens": 2_052,
            "output_tokens": 14,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 8_075
        }
    }));
    assert_eq!(
        fallback.reading_shape(),
        Some(crate::agents::context::reading::ReadingShapeMarker::Call)
    );
    assert_eq!(
        fallback.reading().and_then(|r| r.occupancy_tokens()),
        Some(10_127)
    );

    let resume_window_zero = tokens_for(json!({
        "total_input_tokens": 15_368,
        "context_window_size": 0,
        "used_percentage": 0.0
    }));
    let resume_reading = resume_window_zero.reading().unwrap();
    let resume_fill = crate::agents::context::reading::ContextFill::from_reading(
        resume_reading,
        resume_window_zero.context_window_size,
    );
    assert_eq!(
        (
            resume_fill.tokens(),
            resume_fill.window(),
            resume_fill.exact_percent(),
            resume_fill.display_percent(),
        ),
        (Some(15_368), None, None, None)
    );
}

#[test]
fn statusline_agy_1_5_30_reads_total_input_tokens_not_compaction_ceiling_percentage() {
    let observed_at: Timestamp = "2026-12-13T20:41:25Z".parse().unwrap();
    let context = statusline_context(
        r#"{"version":"1.5.30","model":{"id":"Gemini 4 Neon (Medium)","effort":"medium"},"context_window":{"total_input_tokens":14400,"total_output_tokens":14,"context_window_size":1048576,"used_percentage":2.8125,"remaining_percentage":97.1875,"current_usage":{"input_tokens":10144,"output_tokens":14,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}"#,
        observed_at,
    );
    let tokens = context.tokens.unwrap();
    let reading = tokens.reading().unwrap();
    let fill = crate::agents::context::reading::ContextFill::from_reading(
        reading,
        tokens.context_window_size,
    );
    assert_eq!(
        (
            tokens.context_window_size,
            reading.occupancy_tokens(),
            fill.tokens(),
            fill.display_percent(),
            fill.exact_percent(),
            reading.call().and_then(|c| c.raw_fresh_input()),
            reading.call().and_then(|c| c.raw_output()),
        ),
        (
            Some(1_048_576),
            Some(14_400),
            Some(14_400),
            Some(1),
            Some(14_400_f64 / 1_048_576_f64 * 100.0),
            Some(10_144),
            Some(14),
        )
    );
}
#[test]
fn statusline_splits_reasoning_qualifiers_off_model_id_and_display_name() {
    for (display, model, effort, thinking) in [
        ("Gemini 3.5 Flash (Low)", FLASH, Some("low"), None),
        ("Gemini 3.5 Flash (Medium)", FLASH, Some("medium"), None),
        ("Gemini 3.1 Pro (High)", PRO, Some("high"), None),
        ("Gemini 3.1 Pro (Extra High)", PRO, Some("xhigh"), None),
        ("Gemini 3.1 Pro (XHigh)", PRO, Some("xhigh"), None),
        ("Gemini 3.1 Pro (Max)", PRO, Some("max"), None),
        ("Claude Sonnet 4.6 (Thinking)", SONNET, None, Some(true)),
        (
            "  Gemini 3.5 Flash (mEdIuM) \t",
            FLASH,
            Some("medium"),
            None,
        ),
        (TURBO, TURBO, None, None),
        (MALFORMED_MODEL, MALFORMED_MODEL, None, None),
    ] {
        let context = AntigravityAdapter
            .observe_context(
                "antigravity",
                &json!({"conversation_id": SESSION_ID, "model": {"id": display, "display_name": display}}),
            )
            .unwrap()
            .context;
        assert_eq!(
            (
                context.model_id.as_deref(),
                context.model_display_name.as_deref(),
                context.effort.as_deref(),
                context.thinking_enabled
            ),
            (Some(model), Some(model), effort, thinking)
        );
    }
    for (id, expected) in [
        ("Orchestrator (Neon)", "Orchestrator (Neon)"),
        ("  provider/model:id  ", "provider/model:id"),
    ] {
        let context = AntigravityAdapter
            .observe_context(
                "antigravity",
                &json!({"conversation_id": SESSION_ID, "model": {"id": id}}),
            )
            .unwrap()
            .context;
        assert_eq!(context.model_id.as_deref(), Some(expected));
    }
    for (id, model, effort, thinking) in [
        ("Gemini 3.1 Pro (High)", PRO, Some("high"), None),
        ("Claude Sonnet 4.6 (Thinking)", SONNET, None, Some(true)),
    ] {
        let context = AntigravityAdapter
            .observe_context(
                "antigravity",
                &json!({"conversation_id": SESSION_ID, "model": {"id": id}}),
            )
            .unwrap()
            .context;
        assert_eq!(
            (
                context.model_id.as_deref(),
                context.effort.as_deref(),
                context.thinking_enabled
            ),
            (Some(model), effort, thinking)
        );
    }
}
#[test]
fn statusline_native_model_effort_wins_over_label_qualifier() {
    for (model, effort) in [
        (
            json!({"id": "Gemini 3.8 Flash (Low)", "display_name": "Gemini 3.8 Flash (Low)", "effort": "low"}),
            Some("low"),
        ),
        (
            json!({"display_name": "Gemini 3.1 Pro (Low)", "effort": " HIGH "}),
            Some("high"),
        ),
        (
            json!({"display_name": "Gemini 3.1 Pro (Medium)", "effort": ""}),
            Some("medium"),
        ),
        (json!({"display_name": TURBO, "effort": "low"}), Some("low")),
    ] {
        let context = AntigravityAdapter
            .observe_context(
                "antigravity",
                &json!({"conversation_id": SESSION_ID, "model": model}),
            )
            .unwrap()
            .context;
        assert_eq!(context.effort.as_deref(), effort);
    }
}
#[test]
fn statusline_payloads_carry_no_cost_and_keep_the_turn_end_total() {
    let prices = PriceBook::from_litellm_json(
        r#"{"agy-priced":{"input_cost_per_token":1e-6,"output_cost_per_token":2e-6},"gemini-3.8-flash":{"input_cost_per_token":1e-6,"output_cost_per_token":2e-6}}"#,
    );
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "antigravity",
        SESSION_ID,
        crate::agents::AgentContext::new("antigravity", Timestamp::now()),
    );
    record.context.cost = Some(crate::agents::AgentCost {
        total_cost_usd: Some(0.42),
        ..crate::agents::AgentCost::default()
    });
    for id in ["agy-priced", "Gemini 3.8 Flash (Max)"] {
        let payload = json!({
            "conversation_id": SESSION_ID,
            "model": {"id": id, "display_name": id},
            "context_window": {"current_usage": {"input_tokens": 10, "output_tokens": 20}},
            "cost": {"total_usd": 0.07, "subagent_usd": 0.02, "estimated": true}
        });
        assert!(
            AntigravityAdapter
                .context_cost(&payload, &|| std::sync::Arc::new(prices.clone()))
                .is_none(),
            "{id}: the status line prices nothing"
        );
        let context = AntigravityAdapter
            .observe_context("antigravity", &payload)
            .unwrap()
            .context;
        assert!(context.cost.is_none());
        record.apply_context_refresh("antigravity", SESSION_ID, context, None, false);
        assert_eq!(
            record
                .context
                .cost
                .as_ref()
                .and_then(|cost| cost.total_cost_usd),
            Some(0.42),
            "{id}: a later payload keeps the turn-end session total"
        );
    }
}
#[test]
fn statusline_reports_rest_only_when_idle_with_no_background_work() {
    for (label, fields, at_rest) in [
        ("idle", json!({"agent_state": "idle"}), true),
        ("IDLE", json!({"agent_state": "IDLE"}), true),
        (
            "no tasks",
            json!({"agent_state": "idle", "task_count": 0}),
            true,
        ),
        (
            "a background task",
            json!({"agent_state": "idle", "task_count": 1}),
            false,
        ),
        ("working", json!({"agent_state": "working"}), false),
        ("an unknown state", json!({"agent_state": "resting"}), false),
        ("no state", json!({}), false),
        (
            "null task_count and confirmation",
            json!({"agent_state": "idle", "task_count": null, "tool_confirmation_pending": null}),
            true,
        ),
        (
            "mistyped task_count",
            json!({"agent_state": "idle", "task_count": "0"}),
            false,
        ),
        (
            "mistyped confirmation",
            json!({"agent_state": "idle", "tool_confirmation_pending": "false"}),
            false,
        ),
        (
            "mistyped non-rest fields",
            json!({"agent_state": "idle", "model": null, "context_window": 7, "version": []}),
            true,
        ),
        (
            "a pending confirmation",
            json!({"agent_state": "idle", "tool_confirmation_pending": true}),
            false,
        ),
    ] {
        let mut payload = fields;
        payload["conversation_id"] = json!(SESSION_ID);
        let observation = AntigravityAdapter
            .observe_context("antigravity", &payload)
            .unwrap();
        assert_eq!(observation.provider_at_rest, at_rest, "{label}");
        let settle = observation.context.settle.map(|settle| settle.outcome);
        let expected = (label == "a pending confirmation")
            .then_some(crate::agents::TurnSettleOutcome::NativeWait);
        assert_eq!(
            settle, expected,
            "{label}: the adapter builds no rest settle"
        );
    }
}

#[test]
fn a_rest_frame_decodes_to_a_rest_report_routed_to_its_conversation() {
    let payload = json!({"conversation_id": SESSION_ID, "agent_state": "idle", "quota": {}});
    let rest = hook_output(
        &AntigravityAdapter,
        crate::agents::PROVIDER_REST_EVENT,
        &payload,
    );
    assert!(rest.reports_provider_rest());
    assert!(
        rest.lifecycle().is_none(),
        "the hook transaction decides the signal"
    );
    assert_eq!(
        rest.event_agent_id()
            .map(crate::ids::AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    assert_eq!(rest.reply(), &crate::agents::HookReply::Silent);
    assert!(!hook_output(&AntigravityAdapter, "Stop", &payload).reports_provider_rest());
}

#[test]
fn statusline_reports_permission_pending_for_confirmation_edges() {
    let captured_pending = json!({
        "cwd": "/workspace/sample",
        "session_id": SESSION_ID,
        "conversation_id": SESSION_ID,
        "model": {"id": "Gemini 4 Neon (Low)", "display_name": "Gemini 4 Neon (Low)", "effort": "low"},
        "version": "1.5.27",
        "agent_state": "tool_use",
        "cycle_mode": "auto",
        "sandbox": {"enabled": false},
        "plan_tier": "Google AI Ultra",
        "tool_confirmation_pending": true,
        "terminal_width": 140
    });
    let obs = AntigravityAdapter
        .observe_context("antigravity", &captured_pending)
        .unwrap();
    assert_eq!(obs.provider_permission_pending, Some(true));
    assert!(!obs.provider_at_rest);
    assert_eq!(
        obs.context.settle.map(|settle| settle.outcome),
        Some(crate::agents::TurnSettleOutcome::NativeWait)
    );

    for (label, fields, expected) in [
        ("absent", json!({"agent_state": "working"}), Some(false)),
        (
            "false",
            json!({"agent_state": "working", "tool_confirmation_pending": false}),
            Some(false),
        ),
        (
            "null",
            json!({"agent_state": "working", "tool_confirmation_pending": null}),
            Some(false),
        ),
        (
            "string true ignored",
            json!({"agent_state": "tool_use", "tool_confirmation_pending": "true"}),
            Some(false),
        ),
        (
            "relayed subagent running without pending flag",
            json!({
                "agent_state": "idle",
                "cycle_mode": "auto",
                "subagents": [{"id": "child-1", "status": "running"}]
            }),
            Some(false),
        ),
        (
            "bool true",
            json!({"agent_state": "tool_use", "tool_confirmation_pending": true}),
            Some(true),
        ),
    ] {
        let mut payload = fields;
        payload["conversation_id"] = json!(SESSION_ID);
        let observation = AntigravityAdapter
            .observe_context("antigravity", &payload)
            .unwrap();
        assert_eq!(observation.provider_permission_pending, expected, "{label}");
    }
}

#[test]
fn permission_ask_frame_decodes_open_close_and_cycle_mode_auto_proof() {
    use crate::agents::{
        AgentHookClass, AskKind, HookReply, LifecycleSignal, PROVIDER_PERMISSION_ASK_EVENT,
        PermissionMode,
    };

    let open_auto = json!({
        "conversation_id": SESSION_ID,
        "agent_state": "tool_use",
        "cycle_mode": "auto",
        "tool_confirmation_pending": true,
    });
    let decoded = hook_output(
        &AntigravityAdapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        &open_auto,
    );
    assert_eq!(decoded.class(), AgentHookClass::AwaitingUser);
    assert_eq!(decoded.ask_kind(), Some(AskKind::Permission));
    assert_eq!(decoded.reply(), &HookReply::Silent);
    assert_eq!(
        decoded
            .event_agent_id()
            .map(crate::ids::AgentSessionId::as_str),
        Some(SESSION_ID)
    );
    let obs = decoded.lifecycle().expect("open lifecycle");
    assert_eq!(
        obs.signal,
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: None,
            extra_questions: 0,
            native_key: None,
            granted_mode: Some(PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    for (label, cycle_mode) in [
        ("missing", None),
        ("null", Some(serde_json::Value::Null)),
        ("accept-edits", Some(json!("accept-edits"))),
        ("plan", Some(json!("plan"))),
        ("default", Some(json!("default"))),
        ("empty", Some(json!(""))),
        ("uppercase Auto", Some(json!("Auto"))),
        ("padded auto", Some(json!(" auto "))),
        ("non-string", Some(json!(true))),
    ] {
        let mut payload = json!({
            "conversation_id": SESSION_ID,
            "agent_state": "tool_use",
            "tool_confirmation_pending": true,
        });
        if let Some(value) = cycle_mode {
            payload["cycle_mode"] = value;
        }
        let decoded = hook_output(&AntigravityAdapter, PROVIDER_PERMISSION_ASK_EVENT, &payload);
        assert_eq!(decoded.class(), AgentHookClass::AwaitingUser, "{label}");
        assert_eq!(decoded.ask_kind(), Some(AskKind::Permission), "{label}");
        assert_eq!(
            decoded.lifecycle().unwrap().signal,
            LifecycleSignal::AwaitingInput {
                kind: AskKind::Permission,
                ask_id: None,
                detail: None,
                extra_questions: 0,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            "{label}: non-auto cycle_mode must leave granted_mode None"
        );
    }

    for (label, fields) in [
        ("absent", json!({"agent_state": "working"})),
        (
            "false",
            json!({"agent_state": "working", "tool_confirmation_pending": false}),
        ),
        (
            "null",
            json!({"agent_state": "working", "tool_confirmation_pending": null}),
        ),
    ] {
        let mut payload = fields;
        payload["conversation_id"] = json!(SESSION_ID);
        let decoded = hook_output(&AntigravityAdapter, PROVIDER_PERMISSION_ASK_EVENT, &payload);
        assert_eq!(decoded.class(), AgentHookClass::Lifecycle, "{label}");
        assert_eq!(decoded.ask_kind(), None, "{label}");
        assert_eq!(decoded.reply(), &HookReply::Silent, "{label}");
        assert_eq!(
            decoded.lifecycle().unwrap().signal,
            LifecycleSignal::AskResolved { native_key: None },
            "{label}"
        );
    }

    let missing_id = json!({"tool_confirmation_pending": true, "cycle_mode": "auto"});
    let unknown = hook_output(
        &AntigravityAdapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        &missing_id,
    );
    assert_eq!(unknown.class(), AgentHookClass::Unknown);
    assert!(unknown.lifecycle().is_none());
}

fn step_planner_row(step: u64, calls: usize) -> String {
    let tool_calls: Vec<_> = (0..calls)
        .map(|index| json!({"name": format!("tool_{index}"), "args": {}}))
        .collect();
    json!({
        "step_index": step,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": "2026-12-12T00:00:05Z",
        "tool_calls": tool_calls,
    })
    .to_string()
}

fn step_generic_row(step: u64, status: &str, content: &str) -> String {
    json!({
        "step_index": step,
        "source": "MODEL",
        "type": "GENERIC",
        "status": status,
        "created_at": "2026-12-12T00:00:06Z",
        "content": content,
    })
    .to_string()
}

fn step_user_input_row(step: u64) -> String {
    json!({
        "step_index": step,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": "2026-12-12T00:00:07Z",
        "content": "next turn",
    })
    .to_string()
}

#[test]
fn permission_ask_key_rule_table() {
    use crate::agents::{AskKind, LifecycleSignal, PROVIDER_PERMISSION_ASK_EVENT, PermissionMode};

    let checkpoint = |step: u64| {
        json!({
            "step_index": step,
            "source": "SYSTEM",
            "type": "CHECKPOINT",
            "status": "DONE",
            "created_at": "2026-12-12T00:00:07Z",
        })
        .to_string()
    };
    let large_padding = "x".repeat(70 * 1024);

    let cases: [(&str, String, Option<String>); 9] = [
        (
            "single pending call",
            format!("{}\n", step_planner_row(1, 1)),
            Some(format!("{SESSION_ID}:step:2")),
        ),
        (
            "rewind reused step ignores pre-planner row",
            format!(
                "{}\n{}\n{}\n{}\n",
                step_planner_row(1, 1),
                step_generic_row(2, "DONE", "pre-rewind"),
                step_user_input_row(0),
                step_planner_row(1, 1),
            ),
            Some(format!("{SESSION_ID}:step:2")),
        ),
        (
            "generic running row skips to next call index",
            format!(
                "{}\n{}\n",
                step_planner_row(523, 2),
                step_generic_row(524, "RUNNING", "bg")
            ),
            Some(format!("{SESSION_ID}:step:525")),
        ),
        (
            "user input after planner yields no key",
            format!("{}\n{}\n", step_planner_row(1, 2), step_user_input_row(2)),
            None,
        ),
        (
            "checkpoint after planner yields no key",
            format!("{}\n{}\n", step_planner_row(1, 2), checkpoint(2)),
            None,
        ),
        (
            "empty tool calls yields no key",
            format!("{}\n", step_planner_row(1, 0)),
            None,
        ),
        (
            "all calls have rows yields no key",
            format!(
                "{}\n{}\n{}\n",
                step_planner_row(1, 2),
                step_generic_row(2, "DONE", "a"),
                step_generic_row(3, "DONE", "b"),
            ),
            None,
        ),
        (
            "planner behind 64 KiB tail falls back to whole file",
            format!(
                "{}\n{}\n",
                step_planner_row(523, 2),
                step_generic_row(524, "DONE", &large_padding),
            ),
            Some(format!("{SESSION_ID}:step:525")),
        ),
        (
            "torn suffix yields no key",
            format!(
                "{}\n{{\"step_index\":2,\"source\":\"MODEL\"",
                step_planner_row(1, 1)
            ),
            None,
        ),
    ];

    let open_payload = json!({
        "conversation_id": SESSION_ID,
        "agent_state": "tool_use",
        "cycle_mode": "auto",
        "tool_confirmation_pending": true,
        "transcript_path": "/nonexistent/.gemini/antigravity/brain/wrong/transcript.jsonl",
    });
    let close_payload = json!({
        "conversation_id": SESSION_ID,
        "agent_state": "working",
        "tool_confirmation_pending": false,
    });

    for (label, body, expected_key) in cases {
        let dir = tempfile::tempdir().unwrap();
        let agy_home = dir.path().join(".gemini/antigravity-cli");
        write_transcript_named(&agy_home, SESSION_ID, "transcript_full.jsonl", &body);
        let env = BTreeMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
        let decoded = AntigravityAdapter
            .decode_hook(PROVIDER_PERMISSION_ASK_EVENT, &open_payload, &env)
            .unwrap();
        assert_eq!(
            decoded.lifecycle().unwrap().signal,
            LifecycleSignal::AwaitingInput {
                kind: AskKind::Permission,
                ask_id: None,
                detail: None,
                extra_questions: 0,
                native_key: expected_key,
                granted_mode: Some(PermissionMode::Auto),
                permission_tool: None,
                plan_excerpt: None,
            },
            "{label}"
        );
        let closed = AntigravityAdapter
            .decode_hook(PROVIDER_PERMISSION_ASK_EVENT, &close_payload, &env)
            .unwrap();
        assert_eq!(
            closed.lifecycle().unwrap().signal,
            LifecycleSignal::AskResolved { native_key: None },
            "{label}: close stays keyless"
        );
    }

    let keyed_post = hook_signal(
        &AntigravityAdapter,
        "PostToolUse:mutating",
        &with(&hook_payload(), [("stepIdx", json!(9))]),
    );
    assert_eq!(
        keyed_post,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Mutating,
            name: None,
            native_key: Some(format!("{SESSION_ID}:step:9")),
            turn_id: None,
        }
    );
    let keyless_post = hook_signal(&AntigravityAdapter, "PostToolUse:mutating", &hook_payload());
    assert_eq!(
        keyless_post,
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Mutating,
            name: None,
            native_key: None,
            turn_id: None,
        }
    );
    let blank_conv_post = hook_output(
        &AntigravityAdapter,
        "PostToolUse:mutating",
        &json!({
            "conversationId": "   ",
            "stepIdx": 9,
            "toolCall": {"name": "run_command"},
        }),
    );
    assert!(blank_conv_post.lifecycle().is_none());
}

#[test]
fn tool_call_resolved_proves_step_or_newer_planner_and_reads_mounted_home() {
    let large_padding = "y".repeat(70 * 1024);
    let key_2 = format!("{SESSION_ID}:step:2");
    let key_525 = format!("{SESSION_ID}:step:525");

    let cases: [(&str, String, &str, bool); 10] = [
        (
            "unresolved with no row after issuing planner",
            format!("{}\n", step_planner_row(1, 1)),
            &key_2,
            false,
        ),
        (
            "resolved by DONE row at keyed step",
            format!(
                "{}\n{}\n",
                step_planner_row(1, 1),
                step_generic_row(2, "DONE", "ok")
            ),
            &key_2,
            true,
        ),
        (
            "resolved by RUNNING row at keyed step",
            format!(
                "{}\n{}\n",
                step_planner_row(1, 1),
                step_generic_row(2, "RUNNING", "bg")
            ),
            &key_2,
            true,
        ),
        (
            "pre-rewind row before latest issuing planner does not resolve",
            format!(
                "{}\n{}\n{}\n{}\n",
                step_planner_row(1, 1),
                step_generic_row(2, "DONE", "before rewind"),
                step_user_input_row(0),
                step_planner_row(1, 1),
            ),
            &key_2,
            false,
        ),
        (
            "resolved by newer planner row after issuing planner",
            format!("{}\n{}\n", step_planner_row(1, 1), step_planner_row(3, 0)),
            &key_2,
            true,
        ),
        (
            "tail without issuing planner but with newer planner resolves",
            format!(
                "{}\n{}\n{}\n",
                step_planner_row(1, 1),
                step_generic_row(99, "DONE", &large_padding),
                step_planner_row(100, 0),
            ),
            &key_2,
            true,
        ),
        (
            "tail without any planner falls back to whole file and sees unresolved",
            format!(
                "{}\n{}\n",
                step_planner_row(523, 2),
                step_generic_row(524, "DONE", &large_padding),
            ),
            &key_525,
            false,
        ),
        (
            "tail without any planner falls back to whole file and sees resolved step",
            format!(
                "{}\n{}\n{}\n",
                step_planner_row(523, 2),
                step_generic_row(525, "DONE", "done"),
                step_generic_row(524, "DONE", &large_padding),
            ),
            &key_525,
            true,
        ),
        (
            "step never issued in whole file returns false",
            format!("{}\n", step_planner_row(1, 1)),
            &key_525,
            false,
        ),
        (
            "torn suffix returns false",
            format!(
                "{}\n{}\n{{\"step_index\":3",
                step_planner_row(1, 1),
                step_generic_row(2, "DONE", "ok"),
            ),
            &key_2,
            false,
        ),
    ];

    for (label, body, key, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let agy_home = dir.path().join(".gemini/antigravity-cli");
        write_transcript_named(&agy_home, SESSION_ID, "transcript_full.jsonl", &body);
        let env = BTreeMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
        assert_eq!(
            AntigravityAdapter.tool_call_resolved(&json!({}), key, &env),
            expected,
            "{label}"
        );
    }

    let decoy_home = tempfile::tempdir().unwrap();
    let mounted_account = tempfile::tempdir().unwrap();
    write_transcript_named(
        mounted_account.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &format!(
            "{}\n{}\n",
            step_planner_row(1, 1),
            step_generic_row(2, "DONE", "mounted")
        ),
    );
    let mounted_env = BTreeMap::from([
        ("HOME".to_owned(), decoy_home.path().display().to_string()),
        (
            session::HOME_ENV.to_owned(),
            mounted_account.path().display().to_string(),
        ),
    ]);
    assert!(
        AntigravityAdapter.tool_call_resolved(&json!({}), &key_2, &mounted_env),
        "mounted account must resolve transcript via RIMZ_ANTIGRAVITY_HOME without payload"
    );

    for foreign_key in ["toolu_01ABC", "sess:step:x", "../escape:step:2"] {
        assert!(
            !AntigravityAdapter.tool_call_resolved(&json!({}), foreign_key, &mounted_env),
            "foreign or malformed key {foreign_key:?} must return false"
        );
    }
    assert!(
        !AntigravityAdapter.tool_call_resolved(&json!({}), &key_2, &BTreeMap::new()),
        "empty login_env with no home must return false"
    );
}

#[test]
fn permission_ask_requires_tool_use_and_no_active_subagent_on_agy_1_5_28_frames() {
    use crate::agents::{
        AgentHookClass, AskKind, LifecycleSignal, PROVIDER_PERMISSION_ASK_EVENT, PermissionMode,
        TurnSettleOutcome,
    };

    let root_card = json!({
        "cwd": "/workspace/sample",
        "session_id": SESSION_ID,
        "conversation_id": SESSION_ID,
        "model": {"id": "Gemini 4 Neon (Low)", "display_name": "Gemini 4 Neon (Low)", "effort": "low"},
        "version": "1.5.28",
        "agent_state": "tool_use",
        "cycle_mode": "auto",
        "sandbox": {"enabled": false},
        "plan_tier": "Google AI Ultra",
        "tool_confirmation_pending": true,
        "terminal_width": 55,
    });
    let root_obs = AntigravityAdapter
        .observe_context("antigravity", &root_card)
        .unwrap();
    assert_eq!(root_obs.provider_permission_pending, Some(true));
    assert!(!root_obs.provider_at_rest);
    assert_eq!(
        root_obs.context.settle.map(|settle| settle.outcome),
        Some(TurnSettleOutcome::NativeWait)
    );
    let root_decoded = hook_output(
        &AntigravityAdapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        &root_card,
    );
    assert_eq!(root_decoded.class(), AgentHookClass::AwaitingUser);
    assert_eq!(root_decoded.ask_kind(), Some(AskKind::Permission));
    assert_eq!(
        root_decoded.lifecycle().unwrap().signal,
        LifecycleSignal::AwaitingInput {
            kind: AskKind::Permission,
            ask_id: None,
            detail: None,
            extra_questions: 0,
            native_key: None,
            granted_mode: Some(PermissionMode::Auto),
            permission_tool: None,
            plan_excerpt: None,
        }
    );

    for status in ["completed", "COMPLETED"] {
        let mut after_subagent = root_card.clone();
        after_subagent["subagents"] = json!([{
            "name": "self",
            "role": "run command",
            "model": "Gemini 4 Neon (Low)",
            "status": status,
        }]);
        let obs = AntigravityAdapter
            .observe_context("antigravity", &after_subagent)
            .unwrap();
        assert_eq!(obs.provider_permission_pending, Some(true), "{status}");
        let decoded = hook_output(
            &AntigravityAdapter,
            PROVIDER_PERMISSION_ASK_EVENT,
            &after_subagent,
        );
        assert_eq!(decoded.class(), AgentHookClass::AwaitingUser, "{status}");
        assert_eq!(decoded.ask_kind(), Some(AskKind::Permission), "{status}");
    }

    let relay_open = json!({
        "cwd": "/workspace/sample",
        "session_id": SESSION_ID,
        "conversation_id": SESSION_ID,
        "model": {"id": "Gemini 4 Neon (Low)", "display_name": "Gemini 4 Neon (Low)", "effort": "low"},
        "version": "1.5.28",
        "agent_state": "idle",
        "cycle_mode": "auto",
        "sandbox": {"enabled": false},
        "subagents": [{
            "name": "self",
            "role": "run command",
            "model": "Gemini 4 Neon (Low)",
            "status": "waiting",
        }],
        "plan_tier": "Google AI Ultra",
        "tool_confirmation_pending": true,
        "terminal_width": 55,
    });
    let relay_obs = AntigravityAdapter
        .observe_context("antigravity", &relay_open)
        .unwrap();
    assert_eq!(relay_obs.provider_permission_pending, Some(false));
    assert!(!relay_obs.provider_at_rest);
    assert_eq!(
        relay_obs.context.settle.map(|settle| settle.outcome),
        Some(TurnSettleOutcome::NativeWait)
    );
    let relay_decoded = hook_output(
        &AntigravityAdapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        &relay_open,
    );
    assert_eq!(relay_decoded.class(), AgentHookClass::Lifecycle);
    assert_eq!(relay_decoded.ask_kind(), None);
    assert_eq!(
        relay_decoded.lifecycle().unwrap().signal,
        LifecycleSignal::AskResolved { native_key: None }
    );

    for (label, payload) in [
        (
            "root card while subagent running",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
                "subagents": [{"name": "self", "role": "worker", "status": "running"}],
            }),
        ),
        (
            "root card while subagent waiting",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
                "subagents": [{"name": "self", "role": "worker", "status": "waiting"}],
            }),
        ),
        (
            "root card with completed and running subagents",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
                "subagents": [{"status": "completed"}, {"status": "running"}],
            }),
        ),
        (
            "root card with unknown subagent status",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
                "subagents": [{"status": "pending"}],
            }),
        ),
        (
            "root card with missing subagent status",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
                "subagents": [{}],
            }),
        ),
        (
            "root card with non-array subagents",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
                "subagents": "unexpected",
            }),
        ),
        (
            "pending flag under idle without subagents",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "idle",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
        ),
        (
            "pending flag under working without subagents",
            json!({
                "conversation_id": SESSION_ID,
                "agent_state": "working",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
        ),
        (
            "pending flag with missing agent_state",
            json!({
                "conversation_id": SESSION_ID,
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
        ),
    ] {
        let obs = AntigravityAdapter
            .observe_context("antigravity", &payload)
            .unwrap();
        assert_eq!(obs.provider_permission_pending, Some(false), "{label}");
        assert_eq!(
            obs.context.settle.map(|settle| settle.outcome),
            Some(TurnSettleOutcome::NativeWait),
            "{label}: display-only NativeWait settle still records"
        );
        let decoded = hook_output(&AntigravityAdapter, PROVIDER_PERMISSION_ASK_EVENT, &payload);
        assert_eq!(decoded.class(), AgentHookClass::Lifecycle, "{label}");
        assert_eq!(decoded.ask_kind(), None, "{label}");
        assert_eq!(
            decoded.lifecycle().unwrap().signal,
            LifecycleSignal::AskResolved { native_key: None },
            "{label}"
        );
    }
}

#[test]
fn antigravity_permission_answer_offer_presses_one_without_enter_and_leaves_others_to_pane() {
    use crate::agents::{
        AnswerErr, AnswerRequest, AnswerStep, AskKind, PermissionDecision, PlanDecision,
    };

    let def = crate::agents::definition_by_kind("antigravity").unwrap();
    let actions = def.answer_actions();
    assert!(actions.supports(AskKind::Permission));
    assert!(!actions.supports(AskKind::PlanApproval));
    assert!(!actions.supports(AskKind::Question));
    assert_eq!(
        actions.pane_actions(AskKind::Permission),
        Some("deny and persistent grants")
    );
    let options = actions.options(AskKind::Permission);
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].label, "allow");
    assert_eq!(options[0].caution, None);
    assert_eq!(
        actions.permission_decision("allow"),
        Some(PermissionDecision::Allow)
    );
    assert_eq!(actions.permission_decision("deny"), None);

    assert_eq!(
        def.plan_answer(&AnswerRequest::Permission(PermissionDecision::Allow)),
        Ok(vec![AnswerStep::Text("1".to_owned())]),
        "once-allow must send bare `1` with no Enter"
    );
    assert!(matches!(
        def.plan_answer(&AnswerRequest::PlanApproval(PlanDecision::Approve)),
        Err(AnswerErr::Unsupported { .. })
    ));
}

#[test]
fn only_a_native_childs_first_invocation_reports_a_subagent_opener() {
    let invocation = |event: &str, invocation: u64, steps: Option<u64>, input: Option<&str>| {
        let mut payload = json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": "/tmp/transcript_full.jsonl",
            "invocationNum": invocation,
        });
        if let Some(steps) = steps {
            payload["initialNumSteps"] = json!(steps);
        }
        if let Some(input) = input {
            payload["lastUserInput"] = json!(input);
        }
        hook_output(&AntigravityAdapter, event, &payload).opens_native_subagent()
    };
    let cases = [
        (
            "child first opener",
            invocation("PreInvocation", 0, Some(0), Some("")),
        ),
        (
            "fresh launch opener",
            invocation("PreInvocation", 0, Some(1), Some("Call invoke_subagent")),
        ),
        (
            "follow-up turn opener",
            invocation("PreInvocation", 0, Some(6), Some("continue")),
        ),
        (
            "bare /compact opener",
            invocation("PreInvocation", 0, Some(8), Some("/compact")),
        ),
        (
            "child opener after a background task",
            invocation("PreInvocation", 0, Some(4), Some("")),
        ),
        (
            "child later invocation",
            invocation("PreInvocation", 1, Some(0), Some("")),
        ),
        (
            "child first PostInvocation",
            invocation("PostInvocation", 0, Some(0), Some("")),
        ),
        (
            "opener without lastUserInput",
            invocation("PreInvocation", 0, Some(0), None),
        ),
        (
            "opener without initialNumSteps",
            invocation("PreInvocation", 0, None, Some("")),
        ),
    ];
    assert_eq!(
        cases,
        [
            ("child first opener", true),
            ("fresh launch opener", false),
            ("follow-up turn opener", false),
            ("bare /compact opener", false),
            ("child opener after a background task", false),
            ("child later invocation", false),
            ("child first PostInvocation", false),
            ("opener without lastUserInput", false),
            ("opener without initialNumSteps", false),
        ]
    );
}

#[test]
fn child_first_pre_invocation_without_conversation_id_reports_subagent_opener() {
    let output = hook_output(
        &AntigravityAdapter,
        "PreInvocation",
        &json!({
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": "/tmp/transcript_full.jsonl",
            "invocationNum": 0,
            "initialNumSteps": 0,
            "lastUserInput": "",
        }),
    );
    assert!(output.opens_native_subagent());
    assert!(output.lifecycle().is_none());
}

#[test]
fn statusline_reports_rest_scope_without_reading_transcript() {
    use crate::agents::hook_types::ProviderRest;

    let cases = [
        ("idle", json!({"agent_state": "idle"})),
        (
            "null subagents",
            json!({"agent_state": "idle", "subagents": null}),
        ),
        (
            "empty subagents",
            json!({"agent_state": "idle", "subagents": []}),
        ),
        (
            "completed subagent",
            json!({
                "agent_state": "idle",
                "subagents": [{"name": "self", "role": "worker", "status": "completed"}]
            }),
        ),
        (
            "uppercase completed subagent",
            json!({"agent_state": "idle", "subagents": [{"status": "COMPLETED"}]}),
        ),
        (
            "completed and running subagents",
            json!({
                "agent_state": "idle",
                "subagents": [{"status": "completed"}, {"status": "running"}]
            }),
        ),
        (
            "running subagent",
            json!({
                "agent_state": "idle",
                "subagents": [{"name": "self", "role": "worker", "status": "running"}]
            }),
        ),
        (
            "unknown subagent status",
            json!({"agent_state": "idle", "subagents": [{"status": "pending"}]}),
        ),
        (
            "missing subagent status",
            json!({"agent_state": "idle", "subagents": [{}]}),
        ),
        (
            "non-array subagents",
            json!({"agent_state": "idle", "subagents": "unexpected"}),
        ),
        (
            "background task present",
            json!({"agent_state": "idle", "task_count": 1}),
        ),
        ("working", json!({"agent_state": "working"})),
        (
            "pending confirmation",
            json!({"agent_state": "idle", "tool_confirmation_pending": true}),
        ),
        (
            "mistyped task_count",
            json!({"agent_state": "idle", "task_count": "0"}),
        ),
        (
            "mistyped confirmation",
            json!({"agent_state": "idle", "tool_confirmation_pending": "true"}),
        ),
        (
            "mistyped model beside idle",
            json!({"agent_state": "idle", "model": null, "context_window": "bad", "workspacePaths": 42}),
        ),
    ];
    let observed: Vec<_> = cases
        .into_iter()
        .map(|(label, mut payload)| {
            payload["conversation_id"] = json!(SESSION_ID);
            let context = AntigravityAdapter
                .observe_context("antigravity", &payload)
                .unwrap();
            let decoded = AntigravityAdapter
                .decode_hook(
                    crate::agents::PROVIDER_REST_EVENT,
                    &payload,
                    &BTreeMap::new(),
                )
                .unwrap();
            assert_eq!(
                decoded.context_agent_id().map(AgentSessionId::as_str),
                Some(SESSION_ID),
                "{label}"
            );
            (label, context.provider_at_rest, decoded.provider_rest())
        })
        .collect();
    assert_eq!(
        observed,
        vec![
            ("idle", true, Some(ProviderRest::Complete)),
            ("null subagents", true, Some(ProviderRest::Complete)),
            ("empty subagents", true, Some(ProviderRest::Complete)),
            ("completed subagent", true, Some(ProviderRest::Complete)),
            (
                "uppercase completed subagent",
                true,
                Some(ProviderRest::Complete)
            ),
            (
                "completed and running subagents",
                true,
                Some(ProviderRest::Foreground)
            ),
            ("running subagent", true, Some(ProviderRest::Foreground)),
            (
                "unknown subagent status",
                true,
                Some(ProviderRest::Foreground)
            ),
            (
                "missing subagent status",
                true,
                Some(ProviderRest::Foreground)
            ),
            ("non-array subagents", true, Some(ProviderRest::Foreground)),
            ("background task present", false, None),
            ("working", false, None),
            ("pending confirmation", false, None),
            ("mistyped task_count", false, None),
            ("mistyped confirmation", false, None),
            (
                "mistyped model beside idle",
                true,
                Some(ProviderRest::Complete)
            ),
        ]
    );

    let dir = tempfile::tempdir().unwrap();
    let transcript = dir
        .path()
        .join(".gemini/antigravity-cli/brain")
        .join(SESSION_ID)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        format!(
            "{}\n{}\n",
            user_record(0, AT_09, "run sleep"),
            record(
                1,
                "MODEL",
                "PLANNER_RESPONSE",
                "DONE",
                AT_10,
                "parked reply"
            ),
        ),
    )
    .unwrap();
    let login_env =
        BTreeMap::from([("HOME".to_owned(), dir.path().to_string_lossy().into_owned())]);
    let complete_payload = json!({
        "conversation_id": SESSION_ID,
        "agent_state": "idle",
        "transcript_path": "/nonexistent/.gemini/antigravity/brain/wrong/transcript.jsonl",
        "subagents": [{"name": "self", "status": "completed"}],
    });
    let complete = AntigravityAdapter
        .decode_hook(
            crate::agents::PROVIDER_REST_EVENT,
            &complete_payload,
            &login_env,
        )
        .unwrap();
    let running_payload = json!({
        "conversation_id": SESSION_ID,
        "agent_state": "idle",
        "subagents": [{"name": "self", "status": "running"}],
    });
    let running = AntigravityAdapter
        .decode_hook(
            crate::agents::PROVIDER_REST_EVENT,
            &running_payload,
            &login_env,
        )
        .unwrap();
    let missing_home = tempfile::tempdir().unwrap();
    let missing_env = BTreeMap::from([(
        "HOME".to_owned(),
        missing_home.path().to_string_lossy().into_owned(),
    )]);
    let unreadable = AntigravityAdapter
        .decode_hook(
            crate::agents::PROVIDER_REST_EVENT,
            &complete_payload,
            &missing_env,
        )
        .unwrap();
    assert_eq!(
        [
            (complete.provider_rest(), complete.final_message()),
            (running.provider_rest(), running.final_message()),
            (unreadable.provider_rest(), unreadable.final_message()),
        ],
        [
            (Some(ProviderRest::Complete), None),
            (Some(ProviderRest::Foreground), None),
            (Some(ProviderRest::Complete), None),
        ]
    );
}

fn statusline_context(
    source: &str,
    observed_at: Timestamp,
) -> crate::agents::context::AgentContext {
    let value: Value = serde_json::from_str(source).unwrap();
    statusline::StatuslinePayload::from_value(&value)
        .unwrap()
        .into_context("antigravity", observed_at)
}
#[test]
fn statusline_quota_yields_only_the_gemini_windows() {
    let observed_at: Timestamp = "2026-11-19T19:42:27Z".parse().unwrap();
    let context = statusline_context(
        include_str!("tests/fixtures/statusline_full.json"),
        observed_at,
    );
    let windows: Vec<_> = context
        .rate_limits
        .expect("the gemini buckets are a reading")
        .windows
        .into_iter()
        .map(|window| {
            (
                window.duration_mins,
                window.used_percentage,
                window.resets_at.map(|at| at.to_string()),
                window.observed_at,
                window.source,
                window.scope,
            )
        })
        .collect();
    let best_effort = crate::agents::context::WindowSource::BestEffort;
    assert_eq!(
        windows,
        [
            (
                Some(300),
                Some(2),
                Some("2026-11-19T23:12:50Z".to_owned()),
                Some(observed_at),
                best_effort,
                None
            ),
            (
                Some(10_080),
                Some(2),
                Some("2026-11-26T08:37:04Z".to_owned()),
                Some(observed_at),
                best_effort,
                None
            ),
        ]
    );
    let account = context.account.unwrap();
    assert_eq!(
        (account.plan.as_deref(), account.account_id.as_deref()),
        (Some("Google AI Ultra"), Some("user@example.com"))
    );

    let initializing = statusline_context(
        include_str!("tests/fixtures/statusline_initializing.json"),
        observed_at,
    );
    assert!(initializing.rate_limits.is_none(), "no quota is no reading");
    assert_eq!(initializing.account.unwrap().plan, None);

    let only_third_party = statusline_context(
        r#"{"quota":{"3p-5h":{"remaining_fraction":0,"reset_time":"2026-11-20T00:42:16Z"},"3p-weekly":{"remaining_fraction":"bad"}}}"#,
        observed_at,
    );
    assert!(only_third_party.rate_limits.is_none());
}

#[test]
fn a_statusline_quota_that_is_no_map_keeps_the_rest_of_the_reading() {
    let observed_at: Timestamp = "2026-11-19T19:42:27Z".parse().unwrap();
    let context = statusline_context(
        r#"{"quota":"unavailable","plan_tier":"Google AI Ultra","model":{"id":"gemini-4"}}"#,
        observed_at,
    );
    assert!(context.rate_limits.is_none());
    assert_eq!(context.model_id.as_deref(), Some("gemini-4"));
    assert_eq!(
        context.account.unwrap().plan.as_deref(),
        Some("Google AI Ultra")
    );
}

#[test]
fn statusline_zero_input_current_usage_does_not_become_a_measured_call() {
    let observed_at: Timestamp = "2026-11-19T19:42:27Z".parse().unwrap();
    let zero_only = statusline_context(
        r#"{"context_window":{"current_usage":{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":50}}}"#,
        observed_at,
    );
    assert_eq!(
        zero_only
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading()),
        None
    );

    let with_total_input = statusline_context(
        r#"{"context_window":{"total_input_tokens":14383,"current_usage":{"input_tokens":0,"output_tokens":50}}}"#,
        observed_at,
    );
    let reading = with_total_input
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.reading())
        .expect("total_input_tokens occupancy reading");
    assert_eq!(reading.occupancy_tokens(), Some(14_383));
    assert_eq!(reading.call(), None);

    let with_pct_only = statusline_context(
        r#"{"context_window":{"used_percentage":14.0,"current_usage":{"input_tokens":0,"output_tokens":50}}}"#,
        observed_at,
    );
    assert_eq!(
        with_pct_only
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.reading()),
        None
    );
}

#[test]
fn an_expired_gemini_bucket_drops_only_its_own_window() {
    let observed_at: Timestamp = "2026-11-19T19:42:27Z".parse().unwrap();
    let context = statusline_context(
        r#"{"quota":{
            "gemini-5h":{"remaining_fraction":0,"reset_time":"2026-11-19T19:42:00Z"},
            "gemini-weekly":{"remaining_fraction":0.5,"reset_time":"2026-11-26T08:37:04Z"}
        }}"#,
        observed_at,
    );
    let windows: Vec<_> = context
        .rate_limits
        .expect("the weekly bucket is a reading")
        .windows
        .into_iter()
        .map(|window| (window.duration_mins, window.used_percentage))
        .collect();
    assert_eq!(windows, [(Some(300), None), (Some(10_080), Some(50))]);
}
mod spend_rows {
    use super::*;
    use crate::agents::spending::SpendParse;

    const NEON: &str = r#"{"gemini-4-neon":{"input_cost_per_token":3e-6,"output_cost_per_token":1.5e-5,"cache_read_input_token_cost":1.5e-7}}"#;
    const OTHER: &str = "22222222-2222-4222-8222-222222222222";

    fn token_row(step: u64, model: &str, input: u64, cache_read: u64, output: u64) -> String {
        json!({"step_index": step, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "status": "DONE", "created_at": AT_10, "content": "answer", "model": model,
            "input_tokens": input, "cache_read_tokens": cache_read, "output_tokens": output})
        .to_string()
    }

    fn parse(path: &Path, book: &str) -> SpendParse {
        AntigravityAdapter.parse_spend(path, None, &PriceBook::from_litellm_json(book))
    }

    fn neon_cost(input: u64, cache_read: u64, output: u64) -> f64 {
        input as f64 * 3e-6 + cache_read as f64 * 1.5e-7 + output as f64 * 1.5e-5
    }

    #[test]
    fn token_rows_become_one_entry_each_keyed_by_conversation_and_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(dir.path(), SESSION_ID);
        let parsed = parse(&path, NEON);
        let summary: Vec<_> = parsed
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.message_id.as_deref().map(str::to_owned),
                    entry.thread_id.as_deref().map(str::to_owned),
                    entry.model.as_deref().map(str::to_owned),
                    (
                        entry.input,
                        entry.cache_read,
                        entry.output,
                        entry.cache_write,
                    ),
                )
            })
            .collect();
        let step2_offset = std::fs::read_to_string(&path)
            .unwrap()
            .find("{\"step_index\":2")
            .unwrap();
        assert_eq!(
            summary,
            [(
                Some(format!("{SESSION_ID}:2:{step2_offset}")),
                Some(SESSION_ID.to_owned()),
                Some("gemini-4-neon".to_owned()),
                (1200, 300, 34, 0),
            )]
        );
        assert!((parsed.entries[0].cost_usd - neon_cost(1200, 300, 34)).abs() < 1e-12);
        assert!(parsed.unknown_models.is_empty());
    }

    #[test]
    fn identical_first_steps_of_two_conversations_stay_two_entries() {
        let dir = tempfile::tempdir().unwrap();
        let row = token_row(1, "gemini-4-neon-high", 100, 0, 10);
        let ids: Vec<_> = [SESSION_ID, OTHER]
            .into_iter()
            .flat_map(|id| {
                let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", &row);
                parse(&path, NEON).entries
            })
            .map(|entry| entry.message_id.as_deref().map(str::to_owned))
            .collect();
        assert_eq!(
            ids,
            [
                Some(format!("{SESSION_ID}:1:0")),
                Some(format!("{OTHER}:1:0"))
            ]
        );
    }

    #[test]
    fn rewound_reused_step_indices_count_identically_in_history_and_live_fold() {
        use crate::agents::RefreshTrigger;
        use crate::agents::spending::session_entries;

        let rows = [
            token_row(1, "gemini-4-neon-high", 1000, 0, 100),
            token_row(3, "gemini-4-neon-high", 2000, 500, 200),
            token_row(3, "gemini-4-neon-high", 3000, 400, 150),
            token_row(1, "gemini-4-neon-high", 4000, 300, 120),
        ];
        let mut live = LiveCost::new();
        let path = live.write(&rows);
        let parsed = parse(&path, NEON);
        let history = session_entries(&parsed.entries, SESSION_ID);
        let history_usd: f64 = history.iter().map(|entry| entry.cost_usd).sum();
        let expected_usd = neon_cost(1000, 0, 100)
            + neon_cost(2000, 500, 200)
            + neon_cost(3000, 400, 150)
            + neon_cost(4000, 300, 120);

        let patch = live.refresh(RefreshTrigger::Tick).expect("live refresh");
        let live_usd = cost_of(&patch).expect("live cost");

        assert_eq!(history.len(), 4);
        assert!((history_usd - expected_usd).abs() < 1e-12);
        assert!((live_usd - expected_usd).abs() < 1e-12);
        assert!((history_usd - live_usd).abs() < 1e-12);
    }

    #[test]
    fn a_base_name_priced_only_by_a_related_key_gets_no_dollars() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(dir.path(), SESSION_ID);
        let parsed = parse(
            &path,
            r#"{"gemini-4":{"input_cost_per_token":1e-6,"output_cost_per_token":2e-6}}"#,
        );
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].cost_usd, 0.0);
        assert_eq!(parsed.entries[0].input, 1200);
        assert_eq!(
            parsed.unknown_models.keys().collect::<Vec<_>>(),
            ["gemini-4-neon"]
        );
        let raw = parse(
            &path,
            r#"{"gemini-4-neon-high":{"input_cost_per_token":1e-6,"output_cost_per_token":2e-6,"cache_read_input_token_cost":1e-7},"gemini-4-neon":{"input_cost_per_token":3e-6,"output_cost_per_token":1.5e-5}}"#,
        );
        let raw_cost = 1200.0 * 1e-6 + 300.0 * 1e-7 + 34.0 * 2e-6;
        assert!(
            (raw.entries[0].cost_usd - raw_cost).abs() < 1e-12,
            "the raw slug first"
        );
    }

    #[test]
    fn a_checkpoint_counts_under_the_latest_named_model_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let checkpoint = |step| {
            json!({"step_index": step, "source": "SYSTEM", "type": "CHECKPOINT",
                "status": "DONE", "created_at": AT_11, "content": "summary",
                "input_tokens": 40, "cache_read_tokens": 500, "output_tokens": 7})
            .to_string()
        };
        let body = [
            checkpoint(1),
            token_row(2, "gemini-3-flash-low", 100, 0, 10),
            token_row(3, "gemini-4-neon-xhigh", 100, 0, 10),
            checkpoint(4),
        ]
        .join("\n");
        let path = write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &body);
        let parsed = parse(&path, NEON);
        let checkpoints: Vec<_> = parsed
            .entries
            .iter()
            .filter(|entry| entry.input == 40)
            .collect();
        assert_eq!(
            checkpoints
                .iter()
                .map(|entry| entry.model.as_deref())
                .collect::<Vec<_>>(),
            [None, Some("gemini-4-neon")]
        );
        assert_eq!(
            checkpoints[0].cost_usd, 0.0,
            "a leading checkpoint has no model to price"
        );
        assert!((checkpoints[1].cost_usd - neon_cost(40, 500, 7)).abs() < 1e-12);
        assert_eq!(
            parsed.unknown_models.keys().collect::<Vec<_>>(),
            ["gemini-3-flash"]
        );
    }

    #[test]
    fn session_cost_sums_the_conversation_rows() {
        let dir = tempfile::tempdir().unwrap();
        let body = [
            token_row(1, "gemini-4-neon-high", 100, 0, 10),
            token_row(3, "gemini-4-neon-high", 50, 100, 5),
            json!({"step_index": 4, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": AT_11, "content": "next"})
            .to_string(),
        ]
        .join("\n");
        let path = write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &body);
        let cost = crate::agents::spending::session_cost_usd(
            crate::agents::definition_by_kind("antigravity").unwrap(),
            SESSION_ID,
            &path,
            &PriceBook::from_litellm_json(NEON),
        )
        .and_then(|cost| cost.total_cost_usd)
        .unwrap();
        assert!((cost - (neon_cost(100, 0, 10) + neon_cost(50, 100, 5))).abs() < 1e-12);
    }

    struct LiveCost {
        dir: tempfile::TempDir,
        env: std::collections::BTreeMap<String, String>,
        pricing: PathBuf,
        prior: Option<crate::agents::LocalContextRefresh>,
        hint: Option<PathBuf>,
    }

    impl LiveCost {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env = std::collections::BTreeMap::from([(
                "HOME".to_owned(),
                dir.path().display().to_string(),
            )]);
            let pricing = dir.path().join("pricing.sqlite");
            crate::agents::pricing::testkit::seed_cache_at(&pricing, NEON);
            Self {
                dir,
                env,
                pricing,
                prior: None,
                hint: None,
            }
        }

        fn write(&self, rows: &[String]) -> PathBuf {
            self.write_named("transcript_full.jsonl", rows)
        }

        fn write_named(&self, basename: &str, rows: &[String]) -> PathBuf {
            let home = self.dir.path().join(".gemini/antigravity-cli");
            write_transcript_named(&home, SESSION_ID, basename, &rows.join("\n"))
        }

        fn refresh(
            &mut self,
            trigger: crate::agents::RefreshTrigger<'_>,
        ) -> Option<crate::agents::LocalContextRefresh> {
            let fold = self
                .prior
                .as_ref()
                .and_then(|prior| match &prior.spend_fold {
                    crate::agents::FieldPatch::Set(fold) => Some(fold.clone()),
                    _ => None,
                });
            let ctx = crate::agents::LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: None,
                login_env: &self.env,
                agent_id: SESSION_ID,
                model_hint: None,
                prior_session_name: None,
                prior_model_display_name: None,
                current_transcript_path: self.hint.as_deref().and_then(Path::to_str),
                prior_transcript_path: self
                    .prior
                    .as_ref()
                    .and_then(|prior| prior.transcript_path.as_deref()),
                prior_transcript_stat: self
                    .prior
                    .as_ref()
                    .and_then(|prior| prior.transcript_stat.as_ref()),
                prior_spend_fold: fold.as_ref(),
                prior_model_context_limits_key: None,
                shared_pricing_cache_path: &self.pricing,
            };
            let refresh = AntigravityAdapter.local_context_refresh(trigger, &ctx);
            if let Some(refresh) = &refresh {
                let mut stored = refresh.clone();
                if stored.spend_fold == crate::agents::FieldPatch::Keep {
                    stored.spend_fold = self
                        .prior
                        .as_ref()
                        .map_or(crate::agents::FieldPatch::Keep, |prior| {
                            prior.spend_fold.clone()
                        });
                }
                self.prior = Some(stored);
            }
            refresh
        }
    }

    fn cost_of(refresh: &crate::agents::LocalContextRefresh) -> Option<f64> {
        match &refresh.context.cost {
            crate::agents::FieldPatch::Set(cost) => cost.total_cost_usd,
            _ => None,
        }
    }

    #[test]
    fn live_cost_prices_the_transcript_as_it_grows_on_every_trigger() {
        use crate::agents::RefreshTrigger;
        let mut live = LiveCost::new();
        let first = token_row(1, "gemini-4-neon-high", 100, 0, 10);
        let path = live.write(std::slice::from_ref(&first));
        let refresh = live.refresh(RefreshTrigger::Tick).expect("priced");
        assert_eq!(
            refresh.context,
            crate::agents::LocalContextPatch {
                model_id: crate::agents::FieldPatch::Set("gemini-4-neon".to_owned()),
                model_display_name: crate::agents::FieldPatch::Clear,
                effort: crate::agents::FieldPatch::Set("high".to_owned()),
                cost: crate::agents::FieldPatch::Set(crate::agents::AgentCost {
                    total_cost_usd: Some(neon_cost(100, 0, 10)),
                    ..crate::agents::AgentCost::default()
                }),
                model_yields_to_rich: true,
                ..crate::agents::LocalContextPatch::default()
            },
            "the patch carries model, effort and cost: session totals come from the fold"
        );
        assert_eq!(
            refresh.transcript_path.as_deref(),
            Some(path.to_str().unwrap())
        );
        assert!(refresh.transcript_stat.is_some());

        let second = token_row(3, "gemini-4-neon-high", 50, 100, 5);
        live.write(&[first.clone(), second.clone()]);
        let refresh = live.refresh(RefreshTrigger::Watch).expect("grown");
        let two = neon_cost(100, 0, 10) + neon_cost(50, 100, 5);
        assert!((cost_of(&refresh).unwrap() - two).abs() < 1e-12);

        let third = token_row(5, "gemini-4-neon-high", 10, 0, 1);
        live.write(&[first, second, third]);
        let refresh = live
            .refresh(RefreshTrigger::Hook("PostToolUse"))
            .expect("grown");
        let three = two + neon_cost(10, 0, 1);
        assert!((cost_of(&refresh).unwrap() - three).abs() < 1e-12);
        let turn_end = crate::agents::spending::session_cost_usd(
            crate::agents::definition_by_kind("antigravity").unwrap(),
            SESSION_ID,
            &path,
            &PriceBook::from_litellm_json(NEON),
        )
        .and_then(|cost| cost.total_cost_usd)
        .unwrap();
        assert!(
            (turn_end - three).abs() < 1e-12,
            "the turn-end total agrees with the live fold"
        );
    }

    #[test]
    fn live_refresh_derives_session_totals_and_cache_hit_that_survive_statusline_push() {
        let mut live = LiveCost::new();
        let home = live.dir.path().join(".gemini/antigravity-cli");
        write_transcript(&home, SESSION_ID);

        let refresh = live
            .refresh(crate::agents::RefreshTrigger::Tick)
            .expect("fixture transcript refreshes");
        let ts = Timestamp::from_second(1_700_000_000).unwrap();
        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "antigravity",
            SESSION_ID,
            crate::agents::AgentContext::new("antigravity", ts),
        );
        record.apply_local_refresh(AntigravityAdapter.spec(), refresh, ts);

        let expected = crate::agents::AgentSessionUsage {
            input_tokens: Some(1_200),
            output_tokens: Some(34),
            cache_creation_input_tokens: Some(0),
            cache_read_input_tokens: Some(300),
            thinking_tokens: None,
        };
        let derived = record
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.session_usage.as_ref());
        assert_eq!(derived, Some(&expected));
        assert_eq!(
            derived.and_then(crate::agents::AgentSessionUsage::cache_hit_percent),
            Some(20)
        );

        let mut payload: Value =
            serde_json::from_str(include_str!("tests/fixtures/statusline_full.json")).unwrap();
        payload["conversation_id"] = json!(SESSION_ID);
        let statusline = AntigravityAdapter
            .observe_context("antigravity", &payload)
            .expect("statusline payload decodes")
            .context;
        assert_eq!(
            statusline
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.session_usage.as_ref()),
            None,
            "statusline payload carries no session totals of its own"
        );
        record.apply_context_refresh("antigravity", SESSION_ID, statusline, None, false);

        let after_push = record
            .context
            .tokens
            .as_ref()
            .expect("statusline tokens survive alongside derived session totals");
        assert_eq!(after_push.context_window_size, Some(1_048_576));
        assert_eq!(after_push.session_usage.as_ref(), Some(&expected));
        assert_eq!(
            after_push
                .session_usage
                .as_ref()
                .and_then(crate::agents::AgentSessionUsage::cache_hit_percent),
            Some(20)
        );
    }

    #[test]
    fn live_refresh_patches_model_only_from_fresh_response_rows() {
        use crate::agents::{FieldPatch, RefreshTrigger};

        let mut live = LiveCost::new();
        live.pricing = live.dir.path().join("missing-pricing.sqlite");

        let user0 = json!({
            "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": AT_09, "content": "hi"
        })
        .to_string();
        let resp1 = json!({
            "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "status": "DONE", "created_at": AT_10, "model": "gemini-4-hydrogen-high",
            "input_tokens": 10636, "cache_read_tokens": 0, "output_tokens": 250,
            "content": "ok"
        })
        .to_string();
        let mut rows = vec![user0, resp1];
        live.write(&rows);
        let first = live.refresh(RefreshTrigger::Tick).expect("first pass");
        assert_eq!(
            (
                &first.context.model_id,
                &first.context.model_display_name,
                &first.context.effort,
                first.context.model_yields_to_rich,
            ),
            (
                &FieldPatch::Set("gemini-4-hydrogen".to_owned()),
                &FieldPatch::Clear,
                &FieldPatch::Set("high".to_owned()),
                true,
            ),
            "first read from byte 0 patches model and effort from the fresh response"
        );

        rows.push(
            json!({
                "step_index": 2, "source": "MODEL", "type": "GENERIC",
                "status": "DONE", "created_at": AT_11
            })
            .to_string(),
        );
        live.write(&rows);
        let follower = live.refresh(RefreshTrigger::Watch).expect("follower pass");
        assert_eq!(
            (
                &follower.context.model_id,
                &follower.context.model_display_name,
                &follower.context.effort,
            ),
            (&FieldPatch::Keep, &FieldPatch::Keep, &FieldPatch::Keep),
            "re-emitting a pending timing row keeps model fields untouched"
        );

        rows.push(
            json!({
                "step_index": 3, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": AT_12, "content": "next"
            })
            .to_string(),
        );
        live.write(&rows);
        let user_only = live.refresh(RefreshTrigger::Watch).expect("user pass");
        assert_eq!(
            (
                &user_only.context.model_id,
                &user_only.context.model_display_name,
                &user_only.context.effort,
            ),
            (&FieldPatch::Keep, &FieldPatch::Keep, &FieldPatch::Keep),
            "non-response growth keeps model fields untouched"
        );

        rows.push(
            json!({
                "step_index": 4, "source": "SYSTEM", "type": "CHECKPOINT",
                "status": "DONE", "created_at": "2026-07-13T23:23:13Z", "content": "summary",
                "input_tokens": 40, "cache_read_tokens": 500, "output_tokens": 7
            })
            .to_string(),
        );
        live.write(&rows);
        let checkpoint = live
            .refresh(RefreshTrigger::Watch)
            .expect("checkpoint pass");
        assert_eq!(
            (
                &checkpoint.context.model_id,
                &checkpoint.context.model_display_name,
                &checkpoint.context.effort,
            ),
            (&FieldPatch::Keep, &FieldPatch::Keep, &FieldPatch::Keep),
            "checkpoint borrowing carried last_model keeps model fields untouched"
        );

        rows.push(token_row(5, "gemini-4-neon-xhigh", 100, 0, 10));
        rows.push(token_row(6, "gemini-pro-orchestrator-neon", 100, 0, 10));
        rows.push(token_row(7, "   ", 100, 0, 10));
        live.write(&rows);
        let unsuffixed = live
            .refresh(RefreshTrigger::Watch)
            .expect("unsuffixed pass");
        assert_eq!(
            (
                &unsuffixed.context.model_id,
                &unsuffixed.context.model_display_name,
                &unsuffixed.context.effort,
                unsuffixed.context.model_yields_to_rich,
            ),
            (
                &FieldPatch::Set("gemini-pro-orchestrator-neon".to_owned()),
                &FieldPatch::Clear,
                &FieldPatch::Clear,
                true,
            ),
            "last non-empty response wins and an unsuffixed model clears effort"
        );
    }

    #[test]
    fn an_unchanged_transcript_costs_a_stat_and_no_price_book() {
        let mut live = LiveCost::new();
        live.write(&[token_row(1, "gemini-4-neon-high", 100, 0, 10)]);
        live.refresh(crate::agents::RefreshTrigger::Tick)
            .expect("priced");
        let loads = crate::agents::pricing::testkit::book_loads();
        crate::agents::pricing::testkit::reset_cached_book();
        assert_eq!(
            live.refresh(crate::agents::RefreshTrigger::Watch),
            None,
            "an unchanged stat writes no sidecar"
        );
        assert_eq!(crate::agents::pricing::testkit::book_loads(), loads);
    }

    #[test]
    fn a_refresh_that_reads_no_new_bytes_writes_nothing_and_loads_no_price_book() {
        let mut live = LiveCost::new();
        live.write(&[token_row(1, "gemini-4-neon-high", 100, 0, 10)]);
        live.refresh(crate::agents::RefreshTrigger::Tick)
            .expect("priced");
        let stored = live.prior.clone().unwrap();
        let changed = crate::agents::TranscriptStat {
            len: stored.transcript_stat.unwrap().len + 1,
            ..stored.transcript_stat.unwrap()
        };
        for prior_stat in [None, Some(changed)] {
            live.prior = Some(crate::agents::LocalContextRefresh {
                transcript_stat: prior_stat,
                ..stored.clone()
            });
            crate::agents::pricing::testkit::reset_cached_book();
            let loads = crate::agents::pricing::testkit::book_loads();
            assert_eq!(
                live.refresh(crate::agents::RefreshTrigger::Hook("PostToolUse")),
                None,
                "past the stat gate with nothing new: {prior_stat:?}"
            );
            assert_eq!(crate::agents::pricing::testkit::book_loads(), loads);
        }
    }

    #[test]
    fn a_hint_naming_the_compact_transcript_still_prices_the_full_one() {
        let mut live = LiveCost::new();
        let full = live.write(&[token_row(1, "gemini-4-neon-high", 100, 0, 10)]);
        live.hint = Some(live.write_named(
            "transcript.jsonl",
            &[token_row(1, "gemini-4-neon-high", 900, 0, 90)],
        ));
        let refresh = live
            .refresh(crate::agents::RefreshTrigger::Hook("PostToolUse"))
            .expect("priced");
        assert_eq!(
            refresh.transcript_path.as_deref(),
            Some(full.to_str().unwrap())
        );
        assert!((cost_of(&refresh).unwrap() - neon_cost(100, 0, 10)).abs() < 1e-12);
    }

    #[test]
    fn a_shrunk_transcript_never_lowers_the_live_cost() {
        use crate::agents::RefreshTrigger;
        let mut live = LiveCost::new();
        let rows = [
            token_row(1, "gemini-4-neon-high", 100, 0, 10),
            token_row(3, "gemini-4-neon-high", 50, 100, 5),
        ];
        let path = live.write(&rows);
        let old_len = std::fs::metadata(&path).unwrap().len();
        let shown = cost_of(&live.refresh(RefreshTrigger::Tick).unwrap()).unwrap();

        live.write(&rows[..1]);
        let refresh = live
            .refresh(RefreshTrigger::Watch)
            .expect("a new stat lands");
        assert!(
            (cost_of(&refresh).unwrap() - shown).abs() < 1e-12,
            "the spent figure stands"
        );
        assert_eq!(
            refresh.transcript_path.as_deref(),
            Some(path.to_str().unwrap())
        );
        assert_eq!(
            refresh.transcript_stat,
            crate::agents::TranscriptStat::from_path(&path)
        );
        let crate::agents::FieldPatch::Set(fold) = &refresh.spend_fold else {
            panic!("the fresh fold is stored: {:?}", refresh.spend_fold);
        };
        assert_eq!(fold.cursor.offset, std::fs::metadata(&path).unwrap().len());

        let below = token_row(5, "gemini-4-neon-high", 10, 0, 1);
        live.write(&[rows[0].clone(), below.clone()]);
        assert!(std::fs::metadata(&path).unwrap().len() < old_len);
        let refresh = live.refresh(RefreshTrigger::Watch).expect("grown");
        let with_below = shown + neon_cost(10, 0, 1);
        assert!((cost_of(&refresh).unwrap() - with_below).abs() < 1e-12);

        let past = [
            token_row(7, "gemini-4-neon-high", 70, 0, 7),
            token_row(9, "gemini-4-neon-high", 70, 0, 7),
        ];
        live.write(&[rows[0].clone(), below, past[0].clone(), past[1].clone()]);
        assert!(std::fs::metadata(&path).unwrap().len() > old_len);
        let refresh = live.refresh(RefreshTrigger::Watch).expect("grown");
        let with_past = with_below + 2.0 * neon_cost(70, 0, 7);
        assert!((cost_of(&refresh).unwrap() - with_past).abs() < 1e-12);
    }

    #[test]
    fn a_shrunk_unpriced_transcript_keeps_its_token_counters() {
        use crate::agents::RefreshTrigger;
        let counters = |refresh: &crate::agents::LocalContextRefresh| {
            let crate::agents::FieldPatch::Set(fold) = &refresh.spend_fold else {
                panic!("the fold is stored: {:?}", refresh.spend_fold);
            };
            (fold.input, fold.cache_read, fold.output)
        };
        let mut live = LiveCost::new();
        let rows = [
            token_row(1, "unpriced-model", 100, 0, 10),
            token_row(3, "unpriced-model", 50, 100, 5),
        ];
        live.write(&rows);
        let refresh = live.refresh(RefreshTrigger::Tick).expect("counted");
        assert_eq!(cost_of(&refresh), None);
        assert_eq!(counters(&refresh), (150, 100, 15));

        live.write(&rows[..1]);
        let refresh = live
            .refresh(RefreshTrigger::Watch)
            .expect("a new stat lands");
        assert_eq!(
            counters(&refresh),
            (150, 100, 15),
            "the counted tokens stand"
        );

        live.write(&[rows[0].clone(), token_row(5, "unpriced-model", 10, 0, 1)]);
        let refresh = live.refresh(RefreshTrigger::Watch).expect("grown");
        assert_eq!(counters(&refresh), (160, 100, 16));
    }

    #[test]
    fn rows_folded_before_the_table_knows_the_model_reprice_on_growth() {
        use crate::agents::RefreshTrigger;
        let mut live = LiveCost::new();
        crate::agents::pricing::testkit::seed_cache_at(
            &live.pricing,
            r#"{"other-model":{"input_cost_per_token":1e-6,"output_cost_per_token":1e-6}}"#,
        );
        let first = token_row(1, "gemini-4-neon-high", 100, 0, 10);
        live.write(std::slice::from_ref(&first));
        let before = live.refresh(RefreshTrigger::Tick).expect("counted");
        assert_eq!(cost_of(&before), None);

        crate::agents::pricing::testkit::seed_cache_at(&live.pricing, NEON);
        let second = token_row(3, "gemini-4-neon-high", 100, 0, 10);
        live.write(&[first, second]);
        let after = live.refresh(RefreshTrigger::Tick).expect("grown");
        let got = cost_of(&after);
        let want = 2.0 * neon_cost(100, 0, 10);
        assert!(
            (got.unwrap_or(0.0) - want).abs() < 1e-12,
            "got {got:?}, want {want}"
        );

        crate::agents::pricing::testkit::reset_cached_book();
        let loads = crate::agents::pricing::testkit::book_loads();
        assert_eq!(
            live.refresh(RefreshTrigger::Tick),
            None,
            "healed fold returns to the stat-gated path"
        );
        assert_eq!(
            crate::agents::pricing::testkit::book_loads(),
            loads,
            "healed fold loads no price book on an unchanged transcript"
        );
    }

    #[test]
    fn unchanged_unpriced_transcript_heals_when_the_table_learns_the_model() {
        use crate::agents::RefreshTrigger;
        let mut live = LiveCost::new();
        crate::agents::pricing::testkit::seed_cache_at(
            &live.pricing,
            r#"{"other-model":{"input_cost_per_token":1e-6,"output_cost_per_token":1e-6}}"#,
        );
        live.write(&[token_row(1, "gemini-4-neon-high", 100, 0, 10)]);
        let before = live.refresh(RefreshTrigger::Tick).expect("counted");
        assert_eq!(cost_of(&before), None);

        crate::agents::pricing::testkit::seed_cache_at(&live.pricing, NEON);
        let healed = live
            .refresh(RefreshTrigger::Tick)
            .expect("unchanged unpriced transcript heals on book change");
        let want = neon_cost(100, 0, 10);
        assert!(
            (cost_of(&healed).unwrap_or(0.0) - want).abs() < 1e-12,
            "got {:?}, want {want}",
            cost_of(&healed)
        );
        crate::agents::pricing::testkit::reset_cached_book();
        let loads = crate::agents::pricing::testkit::book_loads();
        assert_eq!(live.refresh(RefreshTrigger::Tick), None);
        assert_eq!(crate::agents::pricing::testkit::book_loads(), loads);

        let mut fallback = LiveCost::new();
        std::fs::remove_file(&fallback.pricing).unwrap();
        crate::agents::pricing::testkit::reset_cached_book();
        fallback.write(&[token_row(1, "gemini-9-future-high", 100, 0, 10)]);
        let initial = fallback.refresh(RefreshTrigger::Tick).expect("counted");
        assert_eq!(cost_of(&initial), None);
        assert_eq!(
            fallback.refresh(RefreshTrigger::Tick),
            None,
            "unchanged fallback snapshot writes nothing"
        );
        crate::agents::pricing::testkit::seed_cache_at(
            &fallback.pricing,
            r#"{"gemini-9-future":{"input_cost_per_token":3e-6,"output_cost_per_token":1.5e-5}}"#,
        );
        let healed = fallback
            .refresh(RefreshTrigger::Tick)
            .expect("first seeded table heals a snapshot-fallback unpriced fold");
        assert!(
            (cost_of(&healed).unwrap_or(0.0) - want).abs() < 1e-12,
            "got {:?}, want {want}",
            cost_of(&healed)
        );
    }

    #[test]
    fn unchanged_unpriced_transcript_writes_nothing_under_unchanged_book() {
        use crate::agents::RefreshTrigger;
        let mut live = LiveCost::new();
        let other = r#"{"other-model":{"input_cost_per_token":1e-6,"output_cost_per_token":1e-6}}"#;
        crate::agents::pricing::testkit::seed_cache_at(&live.pricing, other);
        live.write(&[token_row(1, "gemini-9-future-high", 100, 0, 10)]);

        let t1 = Timestamp::from_second(1_700_000_000).unwrap();
        let t2 = Timestamp::from_second(1_700_000_060).unwrap();
        let mut record = crate::agents::context::record::AgentContextRecord::new(
            "antigravity",
            SESSION_ID,
            crate::agents::AgentContext::new("antigravity", t1),
        );
        let tick_at = |live: &mut LiveCost,
                       record: &mut crate::agents::context::record::AgentContextRecord,
                       at: Timestamp| {
            let refresh = live.refresh(RefreshTrigger::Tick);
            if let Some(refresh) = &refresh {
                record.apply_local_refresh(AntigravityAdapter.spec(), refresh.clone(), at);
            }
            refresh
        };
        let first = tick_at(&mut live, &mut record, t1).expect("counted");
        assert_eq!(cost_of(&first), None);

        for step in 1..=2 {
            let at = Timestamp::from_second(t1.as_second() + step * 10).unwrap();
            let refresh = tick_at(&mut live, &mut record, at);
            assert_eq!(
                record.context.observed_at, t1,
                "tick {step} under unchanged book must not advance observed_at"
            );
            assert_eq!(refresh, None);
        }

        crate::agents::pricing::testkit::seed_cache_at(&live.pricing, other);
        let replayed =
            tick_at(&mut live, &mut record, t2).expect("new book fingerprint replays once");
        assert_eq!(cost_of(&replayed), None);
        assert_eq!(record.context.observed_at, t2);

        for step in 1..=2 {
            let at = Timestamp::from_second(t2.as_second() + step * 10).unwrap();
            let refresh = tick_at(&mut live, &mut record, at);
            assert_eq!(
                record.context.observed_at, t2,
                "tick {step} under rebuilt book without model must not advance observed_at"
            );
            assert_eq!(refresh, None);
        }
    }

    #[test]
    fn unreadable_transcript_during_reprice_returns_none_and_keeps_marked_fold() {
        use crate::agents::RefreshTrigger;
        let mut live = LiveCost::new();
        let other = r#"{"other-model":{"input_cost_per_token":1e-6,"output_cost_per_token":1e-6}}"#;
        crate::agents::pricing::testkit::seed_cache_at(&live.pricing, other);
        let row = token_row(1, "gemini-4-neon-high", 100, 0, 10);
        let path = live.write(std::slice::from_ref(&row));
        let first = live.refresh(RefreshTrigger::Tick).expect("counted");
        assert_eq!(cost_of(&first), None);

        crate::agents::pricing::testkit::seed_cache_at(&live.pricing, NEON);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            live.refresh(RefreshTrigger::Tick),
            None,
            "unreadable transcript during reprice returns None"
        );

        std::fs::remove_dir(&path).unwrap();
        live.write(std::slice::from_ref(&row));
        let healed = live
            .refresh(RefreshTrigger::Tick)
            .expect("preserved marked fold still heals once transcript is readable");
        let want = neon_cost(100, 0, 10);
        assert!(
            (cost_of(&healed).unwrap_or(0.0) - want).abs() < 1e-12,
            "got {:?}, want {want}",
            cost_of(&healed)
        );
    }

    #[test]
    fn spend_sources_are_the_full_transcripts_under_the_login_home() {
        let dir = tempfile::tempdir().unwrap();
        let provider_home = dir.path().join(".gemini/antigravity-cli");
        let full = write_transcript(&provider_home, SESSION_ID);
        write_transcript_named(&provider_home, OTHER, "transcript.jsonl", "");
        let env = std::collections::BTreeMap::from([(
            "HOME".to_owned(),
            dir.path().display().to_string(),
        )]);
        let files: Vec<_> = AntigravityAdapter
            .spending_sources(&env)
            .iter()
            .flat_map(crate::agents::spending::SpendingSource::complete_files)
            .collect();
        assert_eq!(files, [full]);
    }

    fn timed_model_row(step: u64, at: &str, output: u64) -> String {
        json!({
            "step_index": step,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": at,
            "content": "answer",
            "model": "gemini-4-neon-high",
            "input_tokens": 100,
            "cache_read_tokens": 0,
            "output_tokens": output,
            "tool_calls": [{"name": "run_command", "args": {}}]
        })
        .to_string()
    }

    fn generic_row(step: u64, status: &str, at: &str) -> String {
        json!({
            "step_index": step,
            "source": "MODEL",
            "type": "GENERIC",
            "status": status,
            "created_at": at,
            "content": "tool output"
        })
        .to_string()
    }

    #[test]
    fn response_timing_times_only_model_rows_followed_by_a_generic_row() {
        use crate::agents::spending::response_timing;

        const AT_15: &str = "2026-07-13T23:23:15Z";
        const AT_19: &str = "2026-07-13T23:23:19Z";
        const AT_OVER_MAX: &str = "2026-07-13T23:28:11Z";

        let dir = tempfile::tempdir().unwrap();
        let book = PriceBook::from_litellm_json(NEON);
        let checkpoint = |step, at| {
            json!({
                "step_index": step,
                "source": "SYSTEM",
                "type": "CHECKPOINT",
                "status": "DONE",
                "created_at": at,
                "input_tokens": 100,
                "output_tokens": 250
            })
            .to_string()
        };
        let cases = [
            (
                "done generic follower",
                vec![
                    timed_model_row(1, AT_10, 250),
                    generic_row(2, "DONE", AT_15),
                ],
                vec![response_timing(250, 5_000)],
            ),
            (
                "running generic follower",
                vec![
                    timed_model_row(1, AT_10, 300),
                    generic_row(2, "RUNNING", AT_12),
                ],
                vec![response_timing(300, 2_000)],
            ),
            (
                "no follower",
                vec![timed_model_row(1, AT_10, 250)],
                vec![None],
            ),
            (
                "user input follower",
                vec![
                    timed_model_row(1, AT_10, 250),
                    user_record(2, AT_15, "next"),
                ],
                vec![None],
            ),
            (
                "system message follower",
                vec![
                    timed_model_row(1, AT_10, 250),
                    record(2, "SYSTEM", "SYSTEM_MESSAGE", "DONE", AT_15, "notice").to_string(),
                ],
                vec![None],
            ),
            (
                "checkpoint follower stays priced and untimed",
                vec![timed_model_row(1, AT_10, 250), checkpoint(2, AT_15)],
                vec![None, None],
            ),
            (
                "model row follower leaves first untimed and times second",
                vec![
                    timed_model_row(1, AT_10, 250),
                    timed_model_row(2, AT_15, 200),
                    generic_row(3, "DONE", AT_19),
                ],
                vec![None, response_timing(200, 4_000)],
            ),
            (
                "invoke_subagent follower stays untimed",
                vec![
                    timed_model_row(1, AT_10, 250),
                    record(2, "MODEL", "INVOKE_SUBAGENT", "DONE", AT_15, "{}").to_string(),
                ],
                vec![None],
            ),
            (
                "non-model generic follower stays untimed",
                vec![
                    timed_model_row(1, AT_10, 250),
                    record(2, "SYSTEM", "GENERIC", "DONE", AT_15, "other").to_string(),
                ],
                vec![None],
            ),
            (
                "later generic past another row stays untimed",
                vec![
                    timed_model_row(1, AT_10, 250),
                    user_record(2, AT_12, "interleaved"),
                    generic_row(3, "DONE", AT_15),
                ],
                vec![None],
            ),
            (
                "checkpoint start row stays untimed",
                vec![checkpoint(1, AT_10), generic_row(2, "DONE", AT_15)],
                vec![None],
            ),
            (
                "zero second gap fails shared floor",
                vec![
                    timed_model_row(1, AT_10, 250),
                    generic_row(2, "DONE", AT_10),
                ],
                vec![None],
            ),
            (
                "under 100 output tokens stays untimed",
                vec![timed_model_row(1, AT_10, 99), generic_row(2, "DONE", AT_15)],
                vec![None],
            ),
            (
                "exact 100 output tokens and 1s gap is timed",
                vec![
                    timed_model_row(1, AT_10, 100),
                    generic_row(2, "DONE", AT_11),
                ],
                vec![response_timing(100, 1_000)],
            ),
            (
                "gap over 300s ceiling stays untimed",
                vec![
                    timed_model_row(1, AT_10, 250),
                    generic_row(2, "DONE", AT_OVER_MAX),
                ],
                vec![None],
            ),
            (
                "negative clock skew gap stays untimed",
                vec![
                    timed_model_row(1, AT_10, 250),
                    generic_row(2, "DONE", AT_09),
                ],
                vec![None],
            ),
            (
                "quoted generic text in user content does not time",
                vec![
                    timed_model_row(1, AT_10, 250),
                    user_record(2, AT_15, r#"source "MODEL" type "GENERIC""#),
                ],
                vec![None],
            ),
        ];

        let mut actual = Vec::with_capacity(cases.len());
        let mut expected = Vec::with_capacity(cases.len());
        for (label, rows, want) in cases {
            let body = format!("{}\n", rows.join("\n"));
            let path =
                write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &body);
            let got: Vec<_> = AntigravityAdapter
                .parse_spend(&path, None, &book)
                .entries
                .into_iter()
                .map(|entry| entry.timing)
                .collect();
            actual.push((label, got));
            expected.push((label, want));
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn resumed_parse_matches_cold_parse_at_every_line_boundary() {
        use crate::agents::spending::{response_timing, session_entries};

        const AT_15: &str = "2026-07-13T23:23:15Z";
        const AT_16: &str = "2026-07-13T23:23:16Z";
        const AT_19: &str = "2026-07-13T23:23:19Z";
        const AT_20: &str = "2026-07-13T23:23:20Z";
        const AT_21: &str = "2026-07-13T23:23:21Z";
        const AT_25: &str = "2026-07-13T23:23:25Z";
        const AT_26: &str = "2026-07-13T23:23:26Z";
        const AT_27: &str = "2026-07-13T23:23:27Z";

        let dir = tempfile::tempdir().unwrap();
        let book = PriceBook::from_litellm_json(NEON);
        let lines = [
            user_record(0, AT_09, "start"),
            timed_model_row(1, AT_10, 400),
            generic_row(2, "DONE", AT_15),
            timed_model_row(3, AT_16, 250),
            generic_row(4, "RUNNING", AT_19),
            record(5, "SYSTEM", "SYSTEM_MESSAGE", "DONE", AT_20, "bg done").to_string(),
            timed_model_row(6, AT_21, 80),
            generic_row(7, "DONE", AT_25),
            json!({
                "step_index": 8,
                "source": "SYSTEM",
                "type": "CHECKPOINT",
                "status": "DONE",
                "created_at": AT_26,
                "input_tokens": 50,
                "output_tokens": 200
            })
            .to_string(),
            timed_model_row(9, AT_27, 300),
        ];
        let full_body = format!("{}\n", lines.join("\n"));
        let full_path =
            write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &full_body);
        let cold = AntigravityAdapter.parse_spend(&full_path, None, &book);
        let cold_timings: Vec<_> = cold.entries.iter().map(|entry| entry.timing).collect();
        assert_eq!(
            cold_timings,
            [
                response_timing(400, 5_000),
                response_timing(250, 3_000),
                None,
                None,
                None,
            ]
        );
        assert_eq!(
            cold.entries[3].model.as_deref(),
            Some("gemini-4-neon"),
            "the checkpoint counts under the model row before it"
        );

        for split in 1..lines.len() {
            for trailing_newline in [true, false] {
                let prefix = if trailing_newline {
                    format!("{}\n", lines[..split].join("\n"))
                } else {
                    lines[..split].join("\n")
                };
                let path = write_transcript_named(
                    dir.path(),
                    SESSION_ID,
                    "transcript_full.jsonl",
                    &prefix,
                );
                let first = AntigravityAdapter.parse_spend(&path, None, &book);
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                if !trailing_newline {
                    file.write_all(b"\n").unwrap();
                }
                for line in &lines[split..] {
                    writeln!(file, "{line}").unwrap();
                }
                let resumed = AntigravityAdapter.parse_spend(&path, Some(&first.cursor), &book);
                assert_eq!(
                    resumed.cursor, cold.cursor,
                    "cursor mismatch at split {split} (newline={trailing_newline})"
                );
                if split == 7 {
                    assert!(
                        resumed.entries.iter().all(|entry| !entry
                            .message_id
                            .as_deref()
                            .is_some_and(|id| id.starts_with(&format!("{SESSION_ID}:6:")))),
                        "untimed row must not re-emit at split {split} (newline={trailing_newline})"
                    );
                }
                if split == 2 {
                    assert_eq!(
                        resumed.entries.first().and_then(|entry| entry.timing),
                        response_timing(400, 5_000),
                        "timed re-emit expected at split {split} (newline={trailing_newline})"
                    );
                }
                let mut combined = first.entries;
                combined.extend(resumed.entries);
                let mut deduped: Vec<_> = session_entries(&combined, SESSION_ID)
                    .into_iter()
                    .cloned()
                    .collect();
                deduped.sort_by_key(|entry| entry.ts_secs);
                assert_eq!(
                    deduped, cold.entries,
                    "deduped entries mismatch at split {split} (newline={trailing_newline})"
                );
                let combined_usd: f64 = deduped.iter().map(|entry| entry.cost_usd).sum();
                let cold_usd: f64 = cold.entries.iter().map(|entry| entry.cost_usd).sum();
                assert!(
                    (combined_usd - cold_usd).abs() < 1e-12,
                    "cost mismatch at split {split} (newline={trailing_newline})"
                );
            }
        }
    }

    #[test]
    fn live_cost_shows_trailing_model_row_at_once_and_counts_it_once_after_follower() {
        use crate::agents::RefreshTrigger;
        use crate::agents::spending::response_timing;

        const AT_15: &str = "2026-07-13T23:23:15Z";
        const AT_20: &str = "2026-07-13T23:23:20Z";
        const AT_24: &str = "2026-07-13T23:23:24Z";

        let mut live = LiveCost::new();
        let row1 = timed_model_row(1, AT_10, 200);
        let path = live.write(std::slice::from_ref(&row1));
        let first = live.refresh(RefreshTrigger::Tick).expect("priced at once");
        let first_usd = neon_cost(100, 0, 200);
        assert!((cost_of(&first).unwrap() - first_usd).abs() < 1e-12);
        let crate::agents::FieldPatch::Set(fold1) = &first.spend_fold else {
            panic!("first fold stored: {:?}", first.spend_fold);
        };

        let follower1 = generic_row(2, "DONE", AT_15);
        live.write(&[row1.clone(), follower1.clone()]);
        let resumed = AntigravityAdapter.parse_spend(
            &path,
            Some(&fold1.cursor),
            &PriceBook::from_litellm_json(NEON),
        );
        assert_eq!(resumed.entries.len(), 1);
        assert_eq!(resumed.entries[0].timing, response_timing(200, 5_000));

        let after_follower = live.refresh(RefreshTrigger::Watch).expect("grown");
        assert!(
            (cost_of(&after_follower).unwrap() - first_usd).abs() < 1e-12,
            "re-emitted timed row must not double-count live cost"
        );
        let crate::agents::FieldPatch::Set(fold2) = &after_follower.spend_fold else {
            panic!("second fold stored: {:?}", after_follower.spend_fold);
        };
        assert_eq!((fold2.input, fold2.output), (100, 200));

        let row3 = timed_model_row(3, AT_20, 150);
        live.write(&[row1.clone(), follower1.clone(), row3.clone()]);
        let with_row3 = live.refresh(RefreshTrigger::Watch).expect("row3 priced");
        let two_usd = first_usd + neon_cost(100, 0, 150);
        assert!((cost_of(&with_row3).unwrap() - two_usd).abs() < 1e-12);

        let follower3 = generic_row(4, "RUNNING", AT_24);
        let row5 = timed_model_row(5, AT_24, 120);
        live.write(&[row1, follower1, row3, follower3, row5]);
        let with_row5 = live.refresh(RefreshTrigger::Watch).expect("row5 priced");
        let three_usd = two_usd + neon_cost(100, 0, 120);
        assert!(
            (cost_of(&with_row5).unwrap() - three_usd).abs() < 1e-12,
            "batched follower + next model row counts each once"
        );
    }

    #[test]
    fn resuming_legacy_message_key_fold_with_pending_follower_counts_response_once() {
        use crate::agents::RefreshTrigger;

        const AT_15: &str = "2026-07-13T23:23:15Z";
        const AT_20: &str = "2026-07-13T23:23:20Z";

        let mut live = LiveCost::new();
        let row1 = timed_model_row(1, AT_10, 200);
        live.write(std::slice::from_ref(&row1));
        let first = live.refresh(RefreshTrigger::Tick).expect("priced at once");
        let first_usd = neon_cost(100, 0, 200);
        assert!((cost_of(&first).unwrap() - first_usd).abs() < 1e-12);

        let crate::agents::FieldPatch::Set(fold1) = &first.spend_fold else {
            panic!("first fold stored: {:?}", first.spend_fold);
        };
        let mut legacy_json = serde_json::to_value(fold1).unwrap();
        let legacy_key = format!("{SESSION_ID}:1");
        legacy_json["last_requests"][0]["key"][0] = json!(legacy_key);
        legacy_json["last_requests"][0]["group"]["Message"] = json!(legacy_key);
        let legacy_fold: crate::agents::LocalSpendFold =
            serde_json::from_value(legacy_json).unwrap();
        live.prior.as_mut().unwrap().spend_fold = crate::agents::FieldPatch::Set(legacy_fold);

        let follower1 = generic_row(2, "DONE", AT_15);
        live.write(&[row1.clone(), follower1.clone()]);
        let after_follower = live.refresh(RefreshTrigger::Watch).expect("grown");
        assert!(
            (cost_of(&after_follower).unwrap() - first_usd).abs() < 1e-12,
            "upgraded fold with legacy key must count response once, got {:?}",
            cost_of(&after_follower)
        );
        let crate::agents::FieldPatch::Set(fold2) = &after_follower.spend_fold else {
            panic!("second fold stored: {:?}", after_follower.spend_fold);
        };
        assert_eq!((fold2.input, fold2.output), (100, 200));

        let row3 = timed_model_row(3, AT_20, 150);
        live.write(&[row1, follower1, row3]);
        let with_row3 = live.refresh(RefreshTrigger::Watch).expect("row3 priced");
        let two_usd = first_usd + neon_cost(100, 0, 150);
        assert!(
            (cost_of(&with_row3).unwrap() - two_usd).abs() < 1e-12,
            "subsequent turn after replay counts cleanly, got {:?}",
            cost_of(&with_row3)
        );
    }

    #[test]
    fn truncated_or_rewritten_file_with_pending_cursor_parses_without_panic_or_wrong_timing() {
        const AT_15: &str = "2026-07-13T23:23:15Z";

        let dir = tempfile::tempdir().unwrap();
        let book = PriceBook::from_litellm_json(NEON);
        let prefix = format!(
            "{}\n{}\n",
            user_record(0, AT_09, "prompt"),
            timed_model_row(1, AT_10, 250)
        );
        let path = write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &prefix);
        let first = AntigravityAdapter.parse_spend(&path, None, &book);
        assert!(
            first.cursor.state_as::<serde_json::Value>()["pending_start"].is_u64(),
            "trailing model row must record pending start in cursor state"
        );
        let cursor = first.cursor;

        for truncated in ["", "{\"short\":1}\n"] {
            std::fs::write(&path, truncated).unwrap();
            let parsed = AntigravityAdapter.parse_spend(&path, Some(&cursor), &book);
            assert!(parsed.entries.is_empty(), "truncated {truncated:?}");
        }

        std::fs::write(&path, &prefix[..prefix.len() - 20]).unwrap();
        let mid_truncated = AntigravityAdapter.parse_spend(&path, Some(&cursor), &book);
        assert!(mid_truncated.entries.is_empty());

        let mut rewritten = format!("{}\n", user_record(0, AT_09, "prompt"));
        let pad_len = (cursor.offset as usize).saturating_sub(rewritten.len());
        let non_model = user_record(1, AT_10, &"x".repeat(pad_len));
        rewritten.push_str(&non_model);
        rewritten.push('\n');
        rewritten.push_str(&generic_row(2, "DONE", AT_15));
        rewritten.push('\n');
        std::fs::write(&path, &rewritten).unwrap();
        let after_non_model = AntigravityAdapter.parse_spend(&path, Some(&cursor), &book);
        assert!(
            after_non_model
                .entries
                .iter()
                .all(|entry| entry.timing.is_none()),
            "rewritten non-model prefix must not produce timing"
        );

        let valid_body = format!(
            "{}\n{}\n",
            timed_model_row(1, AT_10, 250),
            generic_row(2, "DONE", AT_15)
        );
        std::fs::write(&path, &valid_body).unwrap();
        let bad_cursor =
            crate::agents::spending::SpendCursor::with_state(0, &json!({"pending_start": 999_999}));
        let from_bad = AntigravityAdapter.parse_spend(&path, Some(&bad_cursor), &book);
        assert_eq!(from_bad.entries.len(), 1);
    }
}
#[test]
fn visible_transcript_contract_exposes_only_normalized_messages() {
    let messages = AntigravityAdapter
        .parse_transcript_messages(include_str!("tests/fixtures/transcript_full.jsonl"));
    assert_eq!(
        messages
            .iter()
            .map(|message| (message.role, message.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (TranscriptRole::User, "ping"),
            (TranscriptRole::Assistant, "pong")
        ]
    );
    assert!(
        messages
            .iter()
            .all(|message| !message.text.contains("checkpoint"))
    );
    let wrapped = "  <USER_REQUEST>\nrefine the card\nwithout metadata\n</USER_REQUEST>\n<ADDITIONAL_METADATA>{\"secret\":true}</ADDITIONAL_METADATA>  ";
    let lines = [
        user_record(0, AT_09, wrapped),
        user_record(1, AT_10, "<USER_REQUEST>missing close"),
        user_record(2, AT_11, "<USER_REQUEST> </USER_REQUEST>"),
        user_record(3, AT_12, "  legacy prompt  "),
    ]
    .join("\n");
    assert_eq!(
        session::messages(&lines)
            .into_iter()
            .map(|message| message.text)
            .collect::<Vec<_>>(),
        ["refine the card\nwithout metadata", "legacy prompt"]
    );
    let compacted = [
        user_record(0, AT_09, "<USER_REQUEST>\n/compact\n</USER_REQUEST>"),
        record(
            1,
            "SYSTEM",
            "CHECKPOINT",
            "DONE",
            AT_10,
            "# Resuming from a compaction",
        )
        .to_string(),
        user_record(
            2,
            AT_11,
            "<USER_REQUEST>\n/compact keep the notes\n</USER_REQUEST>",
        ),
    ]
    .join("\n");
    assert_eq!(
        session::messages(&compacted)
            .into_iter()
            .map(|message| message.text)
            .collect::<Vec<_>>(),
        ["keep the notes"]
    );
    assert!(
        AntigravityAdapter
            .parse_transcript_messages(concat!(
                "not-json\n{}\n",
                r#"{"step_index":4,"source":"MODEL","type":"PLANNER_THOUGHT","status":"DONE","created_at":"2026-07-13T23:23:13Z","content":"hidden"}"#,
                "\n",
                r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"IN_PROGRESS","created_at":"2026-07-13T23:23:14Z","content":"partial"}"#,
            ))
            .is_empty()
    );
    let dir = tempfile::tempdir().unwrap();
    let path = write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", "");
    for (content, expected) in [
        (wrapped, Some("refine the card\nwithout metadata")),
        ("<USER_REQUEST>missing close", None),
        ("<USER_REQUEST> </USER_REQUEST><SETTINGS />", None),
        ("  legacy prompt  ", Some("legacy prompt")),
    ] {
        std::fs::write(&path, user_record(0, AT_09, content)).unwrap();
        assert_eq!(
            session::latest_prompt_under(dir.path(), &path, SESSION_ID).as_deref(),
            expected
        );
    }
}

#[test]
fn final_assistant_uses_tail_then_full_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let assistant = r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-13T23:23:09Z","content":"tail answer"}"#;
    let padding = format!(
        "{{\"step_index\":2,\"source\":\"SYSTEM\",\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"created_at\":\"2026-07-13T23:23:10Z\",\"content\":{}}}",
        serde_json::to_string(&"x".repeat(70_000)).unwrap()
    );
    std::fs::write(&path, format!("{padding}\n{assistant}\n")).unwrap();
    assert_eq!(
        session::last_assistant_message(&path).as_deref(),
        Some("tail answer")
    );
    std::fs::write(&path, format!("{assistant}\n{padding}\n")).unwrap();
    assert_eq!(
        session::last_assistant_message(&path).as_deref(),
        Some("tail answer")
    );
}

#[test]
fn final_assistant_is_bounded_to_the_latest_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let old = record(1, "MODEL", "PLANNER_RESPONSE", "DONE", AT_10, "old answer");
    let padding = record(
        4,
        "SYSTEM",
        "CHECKPOINT",
        "DONE",
        AT_12,
        &"x".repeat(70_000),
    );
    for prompt in ["second", "<USER_REQUEST>missing close"] {
        for suffix in [String::new(), format!("{padding}\n")] {
            let lines = format!(
                "{}\n{old}\n{}\n{suffix}",
                user_record(0, AT_09, "first"),
                user_record(2, AT_11, prompt)
            );
            std::fs::write(&path, lines).unwrap();
            assert_eq!(session::last_assistant_message(&path), None);
        }
    }
}

#[test]
fn final_assistant_survives_bare_compact_but_clears_on_compact_with_message() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let fixture = include_str!("tests/fixtures/compaction/parked-transcript.jsonl");
    let through_compact: String = fixture
        .lines()
        .take(6)
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&path, &through_compact).unwrap();
    assert_eq!(
        session::last_assistant_message(&path).as_deref(),
        Some("STARTED"),
        "a bare /compact row must not clear the parked turn's reply"
    );

    let with_compact_prompt = format!(
        "{through_compact}{}\n",
        user_record(
            6,
            AT_12,
            "<USER_REQUEST>\n/compact focus on tests\n</USER_REQUEST>"
        )
    );
    std::fs::write(&path, with_compact_prompt).unwrap();
    assert_eq!(session::last_assistant_message(&path), None);

    std::fs::write(&path, fixture).unwrap();
    assert_eq!(
        session::last_assistant_message(&path).as_deref(),
        Some("SLEPT")
    );

    let steered_bg = include_str!("tests/fixtures/compaction/steered-bg-continue-transcript.jsonl");
    let through_parked: String = steered_bg
        .lines()
        .take(22)
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&path, &through_parked).unwrap();
    assert_eq!(
        session::last_assistant_message(&path).as_deref(),
        Some("DONE_FG")
    );
    let rest_reply = session::messages(&through_parked)
        .into_iter()
        .rev()
        .take_while(|message| message.role != TranscriptRole::User)
        .find(|message| message.role == TranscriptRole::Assistant)
        .map(|message| message.text);
    assert_eq!(rest_reply.as_deref(), Some("DONE_FG"));
}

#[test]
fn final_assistant_does_not_reuse_an_answer_after_error() {
    let dir = tempfile::tempdir().unwrap();
    let error = record(
        3,
        "MODEL",
        "PLANNER_RESPONSE",
        "ERROR",
        AT_12,
        "error details",
    );
    let lines = format!(
        "{}\n{}\n{}\n{error}\n",
        user_record(0, AT_09, "first"),
        planner_record(1, AT_10, None),
        user_record(2, AT_11, "second")
    );
    let path = write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &lines);
    assert_eq!(session::last_assistant_message(&path), None);
    assert_eq!(session::messages(&lines).len(), 3);
}

#[test]
fn planner_error_projects_failed_and_idle() {
    let dir = tempfile::tempdir().unwrap();
    let error = record(
        3,
        "MODEL",
        "PLANNER_RESPONSE",
        "ERROR",
        AT_12,
        "error details",
    );
    let lines = format!(
        "{}\n{}\n{}\n{error}\n",
        user_record(0, AT_09, "first"),
        planner_record(1, AT_10, None),
        user_record(2, AT_11, "second")
    );
    write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &lines);
    let observation =
        session::discover_under(dir.path(), Path::new("/workspace/project")).remove(0);
    let state = local_state(&observation);
    assert_eq!(
        (state.status, state.phase),
        (AgentStatus::Failed, TurnPhase::Idle)
    );
    assert_eq!(observation.last_activity, AT_12.parse().unwrap());
    assert_eq!(observation.first_event_at, Some(AT_09.parse().unwrap()));
    assert!(state.native_prompt_detail.is_none() && state.waiting_since.is_none());
}

#[test]
fn planner_error_recovery_and_tool_error_keep_existing_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Path::new("/workspace/project");
    let error = record(
        1,
        "MODEL",
        "PLANNER_RESPONSE",
        "ERROR",
        AT_10,
        "error details",
    );
    let answer = record(
        2,
        "MODEL",
        "PLANNER_RESPONSE",
        "DONE",
        AT_11,
        "retry answer",
    );
    let state = state_after(
        dir.path(),
        workspace,
        vec![error.to_string(), answer.to_string()],
    );
    assert_eq!(
        (state.status, state.phase),
        (AgentStatus::Success, TurnPhase::Idle)
    );
    let path = dir
        .path()
        .join("brain")
        .join(SESSION_ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    assert_eq!(
        session::last_assistant_message(&path).as_deref(),
        Some("retry answer")
    );
    let tool_error = record(1, "MODEL", "RUN_COMMAND", "ERROR", AT_10, "tool failed");
    let state = state_after(dir.path(), workspace, vec![tool_error.to_string()]);
    assert_eq!(
        (state.status, state.phase),
        (AgentStatus::Running, TurnPhase::Reasoning)
    );
}

#[test]
fn a_pending_tool_call_reads_running_and_its_native_prompt_reads_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Path::new("/workspace/project");
    let command = json_value(r#"[{"name":"run_command","args":{"CommandLine":"cargo test"}}]"#);
    let local = state_after(
        dir.path(),
        workspace,
        vec![planner_record(1, AT_10, Some(command))],
    );
    assert_eq!(
        (local.status, local.phase),
        (AgentStatus::Running, TurnPhase::Reasoning),
        "a requested tool with no later row keeps the turn open"
    );
    let mut agent = crate::testkit::agent_state("antigravity", SESSION_ID, AT_10.parse().unwrap());
    (agent.status, agent.phase) = (local.status, local.phase);
    let now = AT_12.parse().unwrap();
    assert_eq!(agent.effective_status(now), AgentStatus::Running);
    agent.context = Some(statusline_context(
        &json!({"conversation_id": SESSION_ID, "tool_confirmation_pending": true}).to_string(),
        AT_11.parse().unwrap(),
    ));
    assert_eq!(
        agent.effective_status(now),
        AgentStatus::Waiting,
        "a later native permission prompt raises the card"
    );
}

#[test]
fn a_running_background_task_parks_the_turn_until_its_completion_wakes_the_planner() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Path::new("/workspace/project");
    let task = format!("{SESSION_ID}/task-10");
    let started = record(
        2,
        "MODEL",
        "GENERIC",
        "RUNNING",
        AT_10,
        &format!(
            "Created At: {AT_10}\nTool is running as a background task with task id: {task}\n\
             Task Description: sleep 30 && echo SLEPT\n"
        ),
    )
    .to_string();
    let ended = |id: &str, outcome: &str| {
        record(
            4,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            AT_12,
            &format!(
                "<SYSTEM_MESSAGE>\n[Message] timestamp={AT_12} sender={id} \
                 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{id}\" {outcome}:\n\
                 Command exited with code 0.\n</SYSTEM_MESSAGE>"
            ),
        )
        .to_string()
    };
    let reminder = record(
        5,
        "SYSTEM",
        "SYSTEM_MESSAGE",
        "DONE",
        AT_12,
        "<SYSTEM_MESSAGE>\nReminder: work efficiently.\n</SYSTEM_MESSAGE>",
    )
    .to_string();
    let command = json_value(r#"[{"name":"run_command","args":{"CommandLine":"sleep 30"}}]"#);
    let parked = vec![
        planner_record(1, AT_10, Some(command)),
        started,
        planner_record(3, AT_11, None),
    ];
    let phase = |ending: Vec<String>| {
        let local = state_after(dir.path(), workspace, ending);
        (local.status, local.phase)
    };
    assert_eq!(
        phase(parked.clone()),
        (AgentStatus::Running, TurnPhase::Parked),
        "the foreground reply does not end a turn whose task still runs"
    );
    let other = format!("{SESSION_ID}/task-99");
    let mut ending = parked.clone();
    ending.extend([
        ended(&other, "finished with result"),
        planner_record(6, AT_12, None),
    ]);
    assert_eq!(
        phase(ending),
        (AgentStatus::Running, TurnPhase::Parked),
        "another task's completion leaves this one running"
    );
    let mut ending = parked.clone();
    ending.extend([
        ended(&task, "finished with result"),
        reminder,
        planner_record(6, AT_12, None),
    ]);
    assert_eq!(
        phase(ending),
        (AgentStatus::Success, TurnPhase::Idle),
        "the planner row the completion wakes is the turn's result"
    );
    let mut ending = parked.clone();
    ending.extend([
        ended(&task, "failed with error"),
        planner_record(6, AT_12, None),
    ]);
    assert_eq!(
        phase(ending),
        (AgentStatus::Success, TurnPhase::Idle),
        "a task that ends any other way ends too"
    );
    let mut ending = parked.clone();
    ending.extend([
        user_record(6, AT_12, "next"),
        planner_record(7, AT_12, None),
    ]);
    assert_eq!(
        phase(ending),
        (AgentStatus::Running, TurnPhase::Parked),
        "a background task outlives a later user prompt and keeps its no-tool end parked"
    );
    let restart_notice = "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-07-13T23:23:12Z \
        sender=system priority=MESSAGE_PRIORITY_LOW content=[Notice] All your subagents and \
        background tasks have been stopped due to server restart. If you want a subagent to \
        continue working, it needs to be revived by sending a message.\n</SYSTEM_MESSAGE>";
    let mut quoted_restart = parked.clone();
    quoted_restart.extend([
        record(6, "MODEL", "GENERIC", "DONE", AT_12, restart_notice).to_string(),
        planner_record(7, AT_12, None),
    ]);
    assert_eq!(
        phase(quoted_restart),
        (AgentStatus::Running, TurnPhase::Parked),
        "quoted restart text in tool output does not clear running tasks"
    );
    let still_running_quoting_finish = format!(
        "<SYSTEM_MESSAGE>\n[Message] timestamp={AT_12} sender={task} \
         priority=MESSAGE_PRIORITY_HIGH content=Background command is still running after 300s: \
         echo 'content=Task id \"{task}\" finished with result:'\n</SYSTEM_MESSAGE>"
    );
    let still_running_quoting_restart = format!(
        "<SYSTEM_MESSAGE>\n[Message] timestamp={AT_12} sender={task} \
         priority=MESSAGE_PRIORITY_HIGH content=Background command is still running after 300s: \
         echo 'content=[Notice] All your subagents and background tasks have been stopped due to \
         server restart'\n</SYSTEM_MESSAGE>"
    );
    let mut still_running_quoted = parked.clone();
    still_running_quoted.extend([
        record(
            6,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            AT_12,
            &still_running_quoting_finish,
        )
        .to_string(),
        record(
            7,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            AT_12,
            &still_running_quoting_restart,
        )
        .to_string(),
        planner_record(8, AT_12, None),
    ]);
    assert_eq!(
        phase(still_running_quoted),
        (AgentStatus::Running, TurnPhase::Parked),
        "a still-running SYSTEM_MESSAGE quoting finish or restart text ends no task"
    );
    let mut after_restart = parked;
    after_restart.extend([
        record(6, "SYSTEM", "SYSTEM_MESSAGE", "DONE", AT_12, restart_notice).to_string(),
        planner_record(7, AT_12, None),
    ]);
    assert_eq!(
        phase(after_restart),
        (AgentStatus::Success, TurnPhase::Idle),
        "the server-restart notice clears running background tasks"
    );
}

#[test]
fn background_shell_reports_follow_parked_stop_finish_kill_and_idle_repair() {
    use crate::agents::{BackgroundShell, BackgroundShellReport};

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let login_env = BTreeMap::from([(session::HOME_ENV.to_owned(), home.display().to_string())]);
    let conv = "0c100c27-850f-4226-b07a-72701c1f9d19";
    let task2 = format!("{conv}/task-2");
    let task4 = format!("{conv}/task-4");
    let t2_at = "2026-11-24T15:06:23Z";
    let t4_at = "2026-11-24T15:06:30Z";
    let start_row = |step: u64, at: &str, id: &str, cmd: &str| {
        record(
            step,
            "MODEL",
            "GENERIC",
            "RUNNING",
            at,
            &format!(
                "Created At: {at}\nTool is running as a background task with task id: {id}\n\
                 Task Description: {cmd}\n\
                 Task logs are available at: file://{}/brain/{conv}/.system_generated/tasks/task-{step}.log",
                home.display()
            ),
        )
        .to_string()
    };
    let finish_row = |step: u64, at: &str, id: &str, outcome: &str| {
        record(
            step,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            at,
            &format!(
                "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n\
                 <SYSTEM_MESSAGE>\n[Message] timestamp={at} sender={id} \
                 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{id}\" {outcome}:\n\
                 Command exited with code 0.\n</SYSTEM_MESSAGE>"
            ),
        )
        .to_string()
    };
    let decode = |event: &str, payload: &Value| {
        AntigravityAdapter
            .decode_hook(event, payload, &login_env)
            .unwrap()
            .lifecycle()
            .cloned()
            .unwrap()
            .background_shells
    };
    let write_rows = |rows: &[String]| {
        write_transcript_named(home, conv, "transcript_full.jsonl", &rows.join("\n"))
    };
    let stop_payload = |path: &Path, fully_idle: bool| {
        json!({
            "conversationId": conv,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": path.display().to_string(),
            "fullyIdle": fully_idle,
            "terminationReason": "NO_TOOL_CALL",
            "error": "",
        })
    };

    let mut rows = vec![
        user_record(0, "2026-11-24T15:06:12Z", "start two background tasks"),
        planner_record(
            1,
            "2026-11-24T15:06:12Z",
            Some(
                json!([{"name":"run_command","args":{"CommandLine":"sleep 240 && echo AAA","WaitMsBeforeAsync":500}}]),
            ),
        ),
        start_row(2, t2_at, &task2, "sleep 240 && echo AAA"),
        planner_record(
            3,
            "2026-11-24T15:06:26Z",
            Some(
                json!([{"name":"run_command","args":{"CommandLine":"sleep 900 && echo BBB","WaitMsBeforeAsync":500}}]),
            ),
        ),
        start_row(4, t4_at, &task4, "sleep 900 && echo BBB"),
        planner_record(5, "2026-11-24T15:06:32Z", None),
    ];
    let path = write_rows(&rows);
    let expected_two = vec![
        BackgroundShell {
            id: task2.clone(),
            command: Some("sleep 240 && echo AAA".to_owned()),
            description: None,
            started_at: t2_at.parse().unwrap(),
        },
        BackgroundShell {
            id: task4.clone(),
            command: Some("sleep 900 && echo BBB".to_owned()),
            description: None,
            started_at: t4_at.parse().unwrap(),
        },
    ];
    assert_eq!(
        decode("Stop", &stop_payload(&path, false)),
        Some(BackgroundShellReport::Snapshot {
            shells: expected_two.clone(),
        }),
        "parked Stop snapshots both running commands with id, command, and row created_at"
    );

    rows.extend([
        user_record(6, "2026-11-24T15:08:43Z", "Reply only OK"),
        planner_record(7, "2026-11-24T15:08:43Z", None),
    ]);
    write_rows(&rows);
    assert_eq!(
        decode("Stop", &stop_payload(&path, false)),
        Some(BackgroundShellReport::Snapshot {
            shells: expected_two,
        }),
        "a later turn's parked Stop keeps commands started in an earlier turn"
    );

    let kill_payload = json!({
        "conversationId": conv,
        "workspacePaths": ["/workspace/project"],
        "transcriptPath": path.display().to_string(),
        "stepIdx": 10,
        "error": "",
        "toolCall": {
            "name": "manage_task",
            "args": { "Action": "kill", "TaskId": task4 }
        }
    });
    assert_eq!(
        decode("PostToolUse:observed", &kill_payload),
        Some(BackgroundShellReport::Finished {
            ids: vec![task4.clone()],
        }),
        "manage_task kill reports Finished for its TaskId"
    );

    rows.push(finish_row(
        11,
        "2026-11-24T15:09:13Z",
        &task4,
        "was canceled with result",
    ));
    write_rows(&rows);
    assert_eq!(
        decode("Stop", &stop_payload(&path, false)),
        Some(BackgroundShellReport::Snapshot {
            shells: vec![BackgroundShell {
                id: task2.clone(),
                command: Some("sleep 240 && echo AAA".to_owned()),
                description: None,
                started_at: t2_at.parse().unwrap(),
            }],
        })
    );

    let quoted = format!(
        "Tool is running as a background task with task id: {conv}/task-99\n\
         Task Description: echo fake\n\
         Task id \"{task2}\" finished with result:\n\
         [Notice] All your subagents and background tasks have been stopped due to server restart."
    );
    let still_running = format!(
        "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-24T15:09:30Z sender={task2} \
         priority=MESSAGE_PRIORITY_HIGH content=Background command is still running after 300s: \
         echo 'Task id \"{task2}\" finished with result:' && echo '[Notice] All your subagents and \
         background tasks have been stopped due to server restart'\n</SYSTEM_MESSAGE>"
    );
    rows.extend([
        record(
            12,
            "MODEL",
            "GENERIC",
            "DONE",
            "2026-11-24T15:09:20Z",
            &quoted,
        )
        .to_string(),
        record(
            13,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            "2026-11-24T15:09:30Z",
            &still_running,
        )
        .to_string(),
    ]);
    write_rows(&rows);
    assert_eq!(
        decode("Stop", &stop_payload(&path, false)),
        Some(BackgroundShellReport::Snapshot {
            shells: vec![BackgroundShell {
                id: task2.clone(),
                command: Some("sleep 240 && echo AAA".to_owned()),
                description: None,
                started_at: t2_at.parse().unwrap(),
            }],
        }),
        "quoted start/finish/restart text in DONE output and still-running notices are not task rows"
    );

    let mut padded = rows.clone();
    let filler = "x".repeat(8_000);
    for idx in 0..10 {
        padded.push(
            record(
                20 + idx,
                "MODEL",
                "GENERIC",
                "DONE",
                "2026-11-24T15:09:40Z",
                &filler,
            )
            .to_string(),
        );
    }
    let padded_path = write_rows(&padded);
    assert!(
        std::fs::metadata(&padded_path).unwrap().len() > 65_536,
        "fixture must exceed the 64 KiB tail"
    );
    assert_eq!(
        decode("Stop", &stop_payload(&padded_path, false)),
        Some(BackgroundShellReport::Snapshot {
            shells: vec![BackgroundShell {
                id: task2.clone(),
                command: Some("sleep 240 && echo AAA".to_owned()),
                description: None,
                started_at: t2_at.parse().unwrap(),
            }],
        }),
        "start rows beyond 64 KiB stay listed via whole-file read"
    );

    let finish_hook = json!({
        "conversationId": conv,
        "workspacePaths": ["/workspace/project"],
        "transcriptPath": path.display().to_string(),
        "stepIdx": 2,
        "error": "",
        "toolCall": {
            "name": "run_command",
            "id": "call_1",
            "args": { "CommandLine": "sleep 240 && echo AAA", "WaitMsBeforeAsync": 500 }
        }
    });
    assert_eq!(
        decode("PostToolUse:mutating", &finish_hook),
        Some(BackgroundShellReport::Finished {
            ids: vec![task2.clone()],
        }),
        "run_command PostToolUse reports Finished for <conv>/task-<stepIdx>"
    );
    assert_eq!(
        decode(
            "PostToolUse:mutating",
            &with(&finish_hook, [("error", json!("exit 1"))]),
        ),
        Some(BackgroundShellReport::Finished {
            ids: vec![task2.clone()],
        }),
        "an errored run_command still finished"
    );

    assert_eq!(
        decode("Stop", &stop_payload(&padded_path, true)),
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() }),
        "fullyIdle: true repairs a missed finish from the payload alone"
    );
    assert_eq!(
        decode("Stop", &stop_payload(Path::new("/tmp/missing.jsonl"), true)),
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() }),
        "fullyIdle: true does not depend on reading the transcript"
    );

    let subagent_only = vec![
        user_record(0, AT_09, "spawn a child"),
        planner_record(
            1,
            AT_10,
            Some(
                json!([{"name":"invoke_subagent","args":{"Subagents":[{"Prompt":"work","Role":"helper","TypeName":"general"}]}}]),
            ),
        ),
        planner_record(2, AT_11, None),
    ];
    let sub_path = write_rows(&subagent_only);
    assert_eq!(
        decode("Stop", &stop_payload(&sub_path, false)),
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() }),
        "a Stop parked on a native subagent alone lists no background shell"
    );

    rows.push(
        record(
            14,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            "2026-11-24T15:10:00Z",
            "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-24T15:10:00Z sender=system \
             content=[Notice] All your subagents and background tasks have been stopped due to server restart.\n</SYSTEM_MESSAGE>",
        )
        .to_string(),
    );
    write_rows(&rows);
    assert_eq!(
        decode("Stop", &stop_payload(&path, false)),
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() }),
        "a server-restart notice clears earlier start rows from the Stop snapshot"
    );
}

#[test]
fn background_shell_reports_handle_edges_guards_and_queued_post_tool_use() {
    use crate::agents::{BackgroundShell, BackgroundShellReport};

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("account");
    let view_home = dir.path().join("view_home");
    let login_env = BTreeMap::from([
        ("HOME".to_owned(), view_home.display().to_string()),
        (session::HOME_ENV.to_owned(), home.display().to_string()),
    ]);
    let decode = |event: &str, payload: &Value| {
        AntigravityAdapter
            .decode_hook(event, payload, &login_env)
            .expect("hook decode must not fail")
            .lifecycle()
            .cloned()
    };

    let outside = dir.path().join("outside/transcript_full.jsonl");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    let start_line = record(
        2,
        "MODEL",
        "GENERIC",
        "RUNNING",
        AT_10,
        &format!(
            "Created At: {AT_10}\nTool is running as a background task with task id: {SESSION_ID}/task-2\n\
             Task Description: sleep 60\n"
        ),
    )
    .to_string();
    std::fs::write(&outside, &start_line).unwrap();

    let symlink_path = home
        .join("brain")
        .join(CHILD_ALPHA)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(symlink_path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &symlink_path).unwrap();

    let missing_path = home
        .join("brain")
        .join(SESSION_ID)
        .join(".system_generated/logs/transcript_full.jsonl");

    for (label, session_id, transcript) in [
        ("missing", SESSION_ID, missing_path.as_path()),
        ("outside guard", SESSION_ID, outside.as_path()),
        ("symlink", CHILD_ALPHA, symlink_path.as_path()),
    ] {
        let obs = decode(
            "Stop",
            &json!({
                "conversationId": session_id,
                "workspacePaths": ["/workspace/project"],
                "transcriptPath": transcript.display().to_string(),
                "fullyIdle": false,
                "terminationReason": "NO_TOOL_CALL",
            }),
        )
        .unwrap();
        assert_eq!(obs.background_shells, None, "{label} reports nothing");
    }

    let no_desc_bad_time = record(
        3,
        "MODEL",
        "GENERIC",
        "RUNNING",
        "not-a-timestamp",
        &format!(
            "Tool is running as a background task with task id: {SESSION_ID}/task-3\n\
             Task logs are available at: file:///tmp/task-3.log"
        ),
    )
    .to_string();
    write_transcript_named(
        &home,
        SESSION_ID,
        "transcript_full.jsonl",
        &[start_line.clone(), no_desc_bad_time].join("\n"),
    );
    let mounted_transcript = view_home
        .join(".gemini/antigravity-cli/brain")
        .join(SESSION_ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    let before = Timestamp::now();
    let failed_stop = decode(
        "Stop",
        &json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": mounted_transcript.display().to_string(),
            "fullyIdle": false,
            "terminationReason": "ERROR",
            "error": "boom",
        }),
    )
    .unwrap();
    let after = Timestamp::now();
    assert_eq!(
        failed_stop.signal,
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }
    );
    let Some(BackgroundShellReport::Snapshot { shells }) = failed_stop.background_shells else {
        panic!("failed Stop with fullyIdle: false must still snapshot running commands");
    };
    assert_eq!(shells.len(), 2);
    assert_eq!(
        shells[0],
        BackgroundShell {
            id: format!("{SESSION_ID}/task-2"),
            command: Some("sleep 60".to_owned()),
            description: None,
            started_at: AT_10.parse().unwrap(),
        }
    );
    assert_eq!(shells[1].id, format!("{SESSION_ID}/task-3"));
    assert_eq!(shells[1].command, None);
    assert_eq!(shells[1].description, None);
    assert!(
        shells[1].started_at >= before && shells[1].started_at <= after,
        "unparseable created_at falls back to hook time: {:?}",
        shells[1].started_at
    );

    let mut lossy_bytes = format!("{start_line}\n").into_bytes();
    let filler = "x".repeat(8_000);
    for idx in 0..10 {
        lossy_bytes.extend_from_slice(
            record(20 + idx, "MODEL", "GENERIC", "DONE", AT_11, &filler)
                .to_string()
                .as_bytes(),
        );
        lossy_bytes.push(b'\n');
    }
    lossy_bytes.extend_from_slice(b"{\"step_index\":31,\"content\":\"\xff\xfe\"}\n");
    let lossy_path = home
        .join("brain")
        .join(SESSION_ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::write(&lossy_path, &lossy_bytes).unwrap();
    assert!(
        std::fs::metadata(&lossy_path).unwrap().len() > 65_536,
        "lossy fixture must exceed 64 KiB"
    );
    assert_eq!(
        decode(
            "Stop",
            &json!({
                "conversationId": SESSION_ID,
                "workspacePaths": ["/workspace/project"],
                "transcriptPath": mounted_transcript.display().to_string(),
                "fullyIdle": false,
                "terminationReason": "NO_TOOL_CALL",
            }),
        )
        .unwrap()
        .background_shells,
        Some(BackgroundShellReport::Snapshot {
            shells: vec![BackgroundShell {
                id: format!("{SESSION_ID}/task-2"),
                command: Some("sleep 60".to_owned()),
                description: None,
                started_at: AT_10.parse().unwrap(),
            }],
        }),
        "lossy whole-file read tolerates invalid UTF-8 bytes in a >64 KiB transcript"
    );

    let failed_idle = decode(
        "Stop",
        &json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": mounted_transcript.display().to_string(),
            "fullyIdle": true,
            "terminationReason": "ERROR",
        }),
    )
    .unwrap();
    assert_eq!(
        failed_idle.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() })
    );

    let failed_no_idle = decode(
        "Stop",
        &json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": mounted_transcript.display().to_string(),
            "terminationReason": "ERROR",
            "error": "boom",
        }),
    )
    .unwrap();
    assert_eq!(
        failed_no_idle.signal,
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }
    );
    assert_eq!(
        failed_no_idle.background_shells,
        Some(BackgroundShellReport::Snapshot {
            shells: vec![BackgroundShell {
                id: format!("{SESSION_ID}/task-2"),
                command: Some("sleep 60".to_owned()),
                description: None,
                started_at: AT_10.parse().unwrap(),
            }],
        }),
        "failed Stop without fullyIdle must snapshot running commands from the transcript"
    );

    for fully_idle in [Some(true), Some(false), None] {
        let mut payload = json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": mounted_transcript.display().to_string(),
            "terminationReason": "TERMINAL_CUSTOM_HOOK",
            "lastUserInput": "/compact",
        });
        if let Some(idle) = fully_idle {
            payload["fullyIdle"] = json!(idle);
        }
        let compact = decode("Stop", &payload).unwrap();
        assert!(matches!(
            compact.signal,
            LifecycleSignal::CompactionEnded { .. }
        ));
        assert_eq!(
            compact.background_shells, None,
            "bare /compact Stop reports no shells (fullyIdle={fully_idle:?})"
        );
    }

    let continuation_parked = decode(
        "Stop",
        &json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": mounted_transcript.display().to_string(),
            "fullyIdle": false,
            "terminationReason": "NO_TOOL_CALL",
            "lastUserInput": "/compact",
        }),
    )
    .unwrap();
    assert_eq!(
        continuation_parked.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        }
    );
    assert_eq!(
        continuation_parked.background_shells,
        Some(BackgroundShellReport::Snapshot {
            shells: vec![BackgroundShell {
                id: format!("{SESSION_ID}/task-2"),
                command: Some("sleep 60".to_owned()),
                description: None,
                started_at: AT_10.parse().unwrap(),
            }],
        }),
        "post-compaction continuation Stop with fullyIdle: false carries running shells"
    );
    let continuation_idle = decode(
        "Stop",
        &json!({
            "conversationId": SESSION_ID,
            "workspacePaths": ["/workspace/project"],
            "transcriptPath": mounted_transcript.display().to_string(),
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "lastUserInput": "/compact",
        }),
    )
    .unwrap();
    assert_eq!(
        continuation_idle.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }
    );
    assert_eq!(
        continuation_idle.background_shells,
        Some(BackgroundShellReport::Snapshot { shells: Vec::new() }),
        "post-compaction continuation Stop with fullyIdle: true carries an empty snapshot"
    );

    for (label, event, payload) in [
        (
            "run_command without stepIdx",
            "PostToolUse:mutating",
            json!({"conversationId": SESSION_ID, "toolCall": {"name": "run_command"}}),
        ),
        (
            "manage_task list",
            "PostToolUse:observed",
            json!({"conversationId": SESSION_ID, "toolCall": {"name": "manage_task", "args": {"Action": "list"}}}),
        ),
        (
            "manage_task kill without TaskId",
            "PostToolUse:observed",
            json!({"conversationId": SESSION_ID, "toolCall": {"name": "manage_task", "args": {"Action": "kill"}}}),
        ),
        (
            "manage_task kill blank TaskId",
            "PostToolUse:observed",
            json!({"conversationId": SESSION_ID, "toolCall": {"name": "manage_task", "args": {"Action": "kill", "TaskId": "   "}}}),
        ),
        (
            "manage_task kill non-string TaskId",
            "PostToolUse:observed",
            json!({"conversationId": SESSION_ID, "toolCall": {"name": "manage_task", "args": {"Action": "kill", "TaskId": 42}}}),
        ),
        (
            "manage_task kill failed",
            "PostToolUse:observed",
            json!({"conversationId": SESSION_ID, "error": "not found", "toolCall": {"name": "manage_task", "args": {"Action": "kill", "TaskId": "conv/task-2"}}}),
        ),
        (
            "read_file with stepIdx",
            "PostToolUse:observed",
            json!({"conversationId": SESSION_ID, "stepIdx": 2, "toolCall": {"name": "read_file"}}),
        ),
    ] {
        let obs = decode(event, &payload).unwrap();
        assert_eq!(obs.background_shells, None, "{label}");
    }

    for (event, payload, expected_id) in [
        (
            "PostToolUse:mutating",
            json!({
                "conversationId": SESSION_ID,
                "stepIdx": 7,
                "error": "",
                "toolCall": {"name": "run_command", "args": {"CommandLine": "sleep 30"}}
            }),
            format!("{SESSION_ID}/task-7"),
        ),
        (
            "PostToolUse:observed",
            json!({
                "conversationId": SESSION_ID,
                "stepIdx": 10,
                "error": "",
                "toolCall": {"name": "manage_task", "args": {"Action": "kill", "TaskId": format!("{SESSION_ID}/task-9")}}
            }),
            format!("{SESSION_ID}/task-9"),
        ),
    ] {
        let queued = AntigravityAdapter
            .queued_hook_payload(event, &payload)
            .unwrap_or_else(|| payload.clone());
        let round_tripped: Value =
            serde_json::from_str(&serde_json::to_string(&queued).unwrap()).unwrap();
        assert_eq!(
            decode(event, &round_tripped).unwrap().background_shells,
            Some(BackgroundShellReport::Finished {
                ids: vec![expected_id],
            }),
            "queued {event} preserves shell report"
        );
    }
}

#[test]
fn bare_compact_user_row_leaves_transcript_fold_state_and_activity_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Path::new("/workspace/project");
    let fold_lines = |lines: &[String]| {
        write_transcript_named(
            dir.path(),
            SESSION_ID,
            "transcript_full.jsonl",
            &lines.join("\n"),
        );
        session::discover_under(dir.path(), workspace).remove(0)
    };
    let checkpoint = record(5, "SYSTEM", "CHECKPOINT", "DONE", AT_12, "summary").to_string();

    let rested = vec![
        user_record(0, AT_09, "start"),
        planner_record(1, AT_10, None),
    ];
    let rested_obs = fold_lines(&rested);
    let rested_state = local_state(&rested_obs);
    assert_eq!(
        (rested_state.status, rested_state.phase),
        (AgentStatus::Success, TurnPhase::Idle)
    );
    for (label, compact_content) in [
        ("wrapped", "<USER_REQUEST>\n/compact\n</USER_REQUEST>"),
        ("unwrapped", "/compact"),
    ] {
        let mut with_compact = rested.clone();
        with_compact.push(user_record(2, AT_12, compact_content));
        with_compact.push(checkpoint.clone());
        let after = fold_lines(&with_compact);
        assert_eq!(
            local_state(&after),
            rested_state,
            "{label} /compact at rest must keep status, phase, and latest prompt"
        );
        assert_eq!(
            after.last_activity, rested_obs.last_activity,
            "{label} /compact at rest must not advance last_activity"
        );
    }

    let captured: Vec<String> = include_str!("tests/fixtures/compaction/parked-transcript.jsonl")
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    let before_compact = fold_lines(&captured[..4]);
    let after_compact = fold_lines(&captured[..6]);
    assert_eq!(
        (
            local_state(&before_compact).status,
            local_state(&before_compact).phase
        ),
        (AgentStatus::Running, TurnPhase::Parked)
    );
    assert_eq!(
        local_state(&after_compact),
        local_state(&before_compact),
        "bare /compact on a parked turn must keep Parked state and latest prompt"
    );
    assert_eq!(
        after_compact.last_activity, before_compact.last_activity,
        "bare /compact on a parked turn must not advance last_activity"
    );

    let mut with_instruction = rested;
    with_instruction.push(user_record(2, AT_12, "/compact focus on tests"));
    let instructed = fold_lines(&with_instruction);
    assert_eq!(
        (
            local_state(&instructed).status,
            local_state(&instructed).phase
        ),
        (AgentStatus::Running, TurnPhase::Reasoning)
    );
    assert_eq!(
        local_state(&instructed).latest_prompt.as_deref(),
        Some("focus on tests")
    );
}

#[test]
fn transcript_questions_project_and_clear_native_waits() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Path::new("/workspace/project");
    let array_questions = json_value(
        r#"[{"name":"ask_question","args":{"questions":[{"question":"  First choice?  ","options":["a","b"]},{"question":"Second choice?","options":[]}]}}]"#,
    );
    let encoded_questions = json_value(
        r#"[{"name":"ask_question","args":{"questions":"[{\"question\":\"Replacement?\",\"options\":[\"yes\",\"no\"]}]"}}]"#,
    );
    let ask_again =
        json_value(r#"[{"name":"ask_question","args":{"questions":[{"question":"One more?"}]}}]"#);
    let waiting = |detail, at| {
        (
            AgentStatus::Waiting,
            TurnPhase::Idle,
            Some(detail),
            Some(at),
        )
    };
    for (ending, expected) in [
        (
            vec![planner_record(1, AT_10, Some(array_questions))],
            waiting("First choice?", AT_10),
        ),
        (
            vec![planner_record(1, AT_11, Some(encoded_questions))],
            waiting("Replacement?", AT_11),
        ),
        (
            vec![
                planner_record(1, AT_10, Some(ask_again.clone())),
                planner_record(2, AT_11, None),
            ],
            (AgentStatus::Success, TurnPhase::Idle, None, None),
        ),
        (
            vec![
                planner_record(1, AT_10, Some(ask_again)),
                user_record(2, AT_11, "continue"),
            ],
            (AgentStatus::Running, TurnPhase::Reasoning, None, None),
        ),
    ] {
        let state = state_after(dir.path(), workspace, ending);
        assert_eq!(
            (
                state.status,
                state.phase,
                state.native_prompt_detail.as_deref(),
                state.waiting_since
            ),
            (
                expected.0,
                expected.1,
                expected.2,
                expected.3.map(|at| at.parse().unwrap())
            )
        );
    }
    for (calls, expected) in [
        (r#""not-an-array""#, (AgentStatus::Success, TurnPhase::Idle)),
        (
            r#"[{"name":"ask_question","args":{"questions":"not-json"}}]"#,
            (AgentStatus::Running, TurnPhase::Reasoning),
        ),
        (
            r#"[{"name":"ask_question","args":{"questions":[]}}]"#,
            (AgentStatus::Running, TurnPhase::Reasoning),
        ),
        (
            r#"[{"name":"another_tool","args":{"questions":[{"question":"ignored"}]}}]"#,
            (AgentStatus::Running, TurnPhase::Reasoning),
        ),
    ] {
        let ending = vec![planner_record(1, AT_10, Some(json_value(calls)))];
        let state = state_after(dir.path(), workspace, ending);
        assert_eq!((state.status, state.phase), expected, "{calls}");
        assert!(state.native_prompt_detail.is_none() && state.waiting_since.is_none());
    }
}

#[test]
fn invoke_subagent_results_pair_ordered_child_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let parent = write_subagent_fixture(
        dir.path(),
        SESSION_ID,
        include_str!("tests/fixtures/subagents_two_children.jsonl"),
    );
    for child in [CHILD_ALPHA, CHILD_BETA] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }

    let alpha = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        CHILD_ALPHA,
        &workspace,
    )
    .unwrap();
    let beta = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        CHILD_BETA,
        &workspace,
    )
    .unwrap();
    let alpha_prompt = format!(
        "Read the security policy in {}/SECURITY.md and provide a concise summary of the reporting process.",
        workspace.display()
    );
    let beta_prompt = format!(
        "Search {}/AGENTS.md for references to nextest and summarize the testing requirements related to it.",
        workspace.display()
    );
    let spawned = spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace);
    assert_eq!(
        spawned
            .iter()
            .map(|child| (
                child.child_agent_id.as_str(),
                child.agent_name.as_deref(),
                child.role.as_deref(),
                child.prompt.as_deref(),
                child.finished,
            ))
            .collect::<Vec<_>>(),
        [
            (
                CHILD_ALPHA,
                Some("summary_agent"),
                Some("Security Document Summarizer"),
                Some(alpha_prompt.as_str()),
                true,
            ),
            (
                CHILD_BETA,
                Some("research"),
                Some("Codebase Researcher"),
                Some(beta_prompt.as_str()),
                true,
            ),
        ]
    );
    assert_eq!(
        (
            alpha.agent_name.as_deref(),
            alpha.role.as_deref(),
            alpha.prompt.as_deref()
        ),
        (
            Some("summary_agent"),
            Some("Security Document Summarizer"),
            Some(alpha_prompt.as_str())
        )
    );
    assert_eq!(
        (
            beta.agent_name.as_deref(),
            beta.role.as_deref(),
            beta.prompt.as_deref()
        ),
        (
            Some("research"),
            Some("Codebase Researcher"),
            Some(beta_prompt.as_str())
        )
    );
}

#[test]
fn nested_child_relation_uses_its_immediate_parent_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let parent = write_subagent_fixture(
        dir.path(),
        CHILD_ALPHA,
        include_str!("tests/fixtures/subagent_nested_child.jsonl"),
    );
    write_transcript_named(
        dir.path(),
        NESTED_CHILD,
        "transcript.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );

    let nested = correlate_subagent_with_home(
        dir.path(),
        &parent,
        CHILD_ALPHA,
        &workspace,
        NESTED_CHILD,
        &workspace,
    )
    .unwrap();
    assert_eq!(nested.agent_name.as_deref(), Some("explore"));
    assert_eq!(nested.role.as_deref(), Some("Nested researcher"));
    assert_eq!(nested.prompt.as_deref(), Some("Trace the nested call."));
    let spawned = spawned_subagents_with_home(dir.path(), &parent, CHILD_ALPHA, &workspace);
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].child_agent_id.as_str(), NESTED_CHILD);
    assert_eq!(spawned[0].agent_name.as_deref(), Some("explore"));
    assert_eq!(spawned[0].role.as_deref(), Some("Nested researcher"));
    assert_eq!(spawned[0].prompt.as_deref(), Some("Trace the nested call."));
}

#[test]
fn subagent_correlation_rejects_unsafe_identity_uri_and_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let other_workspace = dir.path().join("other-workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&other_workspace).unwrap();
    let fixture = include_str!("tests/fixtures/subagents_two_children.jsonl");
    let parent = write_subagent_fixture(dir.path(), SESSION_ID, fixture);
    for child in [CHILD_ALPHA, CHILD_BETA] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }
    let correlate = |path: &Path, parent_id: &str, child_workspace: &Path| {
        correlate_subagent_with_home(
            dir.path(),
            path,
            parent_id,
            &workspace,
            CHILD_ALPHA,
            child_workspace,
        )
    };
    assert!(correlate(&parent, CHILD_ALPHA, &workspace).is_none());
    assert!(correlate(&parent, SESSION_ID, &other_workspace).is_none());

    let escaped = rewrite_subagent_result(fixture, |content| {
        content.replace(
            &format!("brain/{CHILD_ALPHA}/.system_generated/logs/transcript.jsonl"),
            &format!("brain/{CHILD_BETA}/.system_generated/logs/transcript.jsonl"),
        )
    });
    let escaped_parent = write_subagent_fixture(dir.path(), SESSION_ID, &escaped);
    assert!(correlate(&escaped_parent, SESSION_ID, &workspace).is_none());
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &escaped_parent,
            SESSION_ID,
            &workspace,
            CHILD_BETA,
            &workspace,
        )
        .is_some()
    );

    let remote = rewrite_subagent_result(fixture, |content| {
        content.replacen("__HOME_URI__", "https://example.invalid", 1)
    });
    let remote_parent = write_subagent_fixture(dir.path(), SESSION_ID, &remote);
    assert!(correlate(&remote_parent, SESSION_ID, &workspace).is_none());
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &remote_parent,
            SESSION_ID,
            &workspace,
            CHILD_BETA,
            &workspace,
        )
        .is_some()
    );

    let remote_workspace = fixture.replace("__WORKSPACE_URI__", "https://example.invalid");
    let remote_workspace_parent = write_subagent_fixture(dir.path(), SESSION_ID, &remote_workspace);
    assert!(correlate(&remote_workspace_parent, SESSION_ID, &workspace).is_none());

    let relative_workspace = fixture.replacen(
        "\"TypeName\":\"summary_agent\"}",
        "\"TypeName\":\"summary_agent\",\"Workspace\":\"relative\"}",
        1,
    );
    let relative_parent = write_subagent_fixture(dir.path(), SESSION_ID, &relative_workspace);
    assert!(correlate(&relative_parent, SESSION_ID, &workspace).is_none());
}

#[test]
fn subagent_correlation_keeps_inherit_sibling_of_branch_child() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    for child in [CHILD_ALPHA, CHILD_BETA] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }
    let fixture = include_str!("tests/fixtures/subagents_two_children.jsonl")
        .replacen(
            "\"TypeName\":\"summary_agent\"}",
            "\"TypeName\":\"summary_agent\",\"Workspace\":\"branch\"}",
            1,
        )
        .replacen(
            "\"TypeName\":\"research\"}",
            "\"TypeName\":\"research\",\"Workspace\":\"inherit\"}",
            1,
        );
    let parent = write_subagent_fixture(dir.path(), SESSION_ID, &fixture);
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &parent,
            SESSION_ID,
            &workspace,
            CHILD_ALPHA,
            &workspace
        )
        .is_none()
    );
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &parent,
            SESSION_ID,
            &workspace,
            CHILD_BETA,
            &workspace
        )
        .is_some()
    );
    let spawned = spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace);
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].child_agent_id.as_str(), CHILD_BETA);
}

#[test]
fn subagent_correlation_rejects_torn_mismatched_and_duplicate_results() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    for child in [CHILD_ALPHA, CHILD_BETA] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }
    let fixture = include_str!("tests/fixtures/subagents_two_children.jsonl");
    let assert_rejected = |fixture: &str| {
        let parent = write_subagent_fixture(dir.path(), SESSION_ID, fixture);
        for child in [CHILD_ALPHA, CHILD_BETA] {
            assert!(
                correlate_subagent_with_home(
                    dir.path(),
                    &parent,
                    SESSION_ID,
                    &workspace,
                    child,
                    &workspace,
                )
                .is_none()
            );
        }
        assert!(
            spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace,).is_empty()
        );
    };
    let mismatched = rewrite_subagent_result(fixture, |content| {
        content
            .split_once(&format!("{{\n  \"conversationId\": \"{CHILD_BETA}\""))
            .map(|(before, _)| before.to_owned())
            .unwrap()
    });
    assert_rejected(&mismatched);
    let extra = rewrite_subagent_result(fixture, |content| {
        format!(
            "{content}\n{{\"conversationId\":\"extra-child\",\"logAbsoluteUri\":\"file:///tmp/extra.jsonl\"}}"
        )
    });
    assert_rejected(&extra);
    let duplicate = fixture.replace(CHILD_BETA, CHILD_ALPHA);
    assert_rejected(&duplicate);
    assert_rejected(&format!("{fixture}\nnot json\n"));
    let malformed = rewrite_subagent_result(fixture, |content| {
        content.replacen("\"logAbsoluteUri\"", "\"missingLogUri\"", 1)
    });
    assert_rejected(&malformed);

    let parent = write_subagent_fixture(dir.path(), SESSION_ID, fixture);
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&parent)
        .unwrap();
    write!(file, "\n{{\"step_index\":3").unwrap();
    for child in [CHILD_ALPHA, CHILD_BETA] {
        assert!(
            correlate_subagent_with_home(
                dir.path(),
                &parent,
                SESSION_ID,
                &workspace,
                child,
                &workspace,
            )
            .is_none()
        );
    }
    assert!(spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace,).is_empty());
}

#[test]
fn subagent_correlation_does_not_scan_beyond_the_transcript_tail() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    write_transcript_named(
        dir.path(),
        CHILD_ALPHA,
        "transcript.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );
    write_transcript_named(
        dir.path(),
        CHILD_BETA,
        "transcript.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );
    let mut records = include_str!("tests/fixtures/subagents_two_children.jsonl")
        .lines()
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    records.insert(
        2,
        json!({
            "step_index": 99,
            "source": "SYSTEM",
            "type": "CHECKPOINT",
            "status": "DONE",
            "created_at": AT_12,
            "content": "x".repeat(70 * 1024),
        })
        .to_string(),
    );
    let parent = write_subagent_fixture(dir.path(), SESSION_ID, &records.join("\n"));
    assert!(std::fs::metadata(&parent).unwrap().len() > 64 * 1024);
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &parent,
            SESSION_ID,
            &workspace,
            CHILD_ALPHA,
            &workspace,
        )
        .is_none()
    );
}

#[test]
fn flat_invoke_subagent_and_generic_ack_correlate_and_report_unfinished() {
    const FLAT_CHILD: &str = "e3853508-d326-4994-8c58-ac0eaa585583";
    const PROMPT: &str = "Run the shell command `sleep 60 && echo child-done` using `run_command` with `WaitMsBeforeAsync` set to `70000`. Wait for the command to complete (if it gets backgrounded, wait for the completion notification) and report the exact output back to me.";

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let parent = write_subagent_fixture(
        dir.path(),
        SESSION_ID,
        include_str!("tests/fixtures/subagent_flat_one_child.jsonl"),
    );
    write_transcript_named(
        dir.path(),
        FLAT_CHILD,
        "transcript.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );

    let correlated = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        FLAT_CHILD,
        &workspace,
    )
    .expect("flat 1.5.x invoke_subagent correlates");
    assert_eq!(
        (
            correlated.agent_name.as_deref(),
            correlated.role.as_deref(),
            correlated.prompt.as_deref(),
        ),
        (Some("self"), Some("Command Runner"), Some(PROMPT))
    );

    let spawned = spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace);
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].child_agent_id.as_str(), FLAT_CHILD);
    assert_eq!(spawned[0].agent_name.as_deref(), Some("self"));
    assert_eq!(spawned[0].role.as_deref(), Some("Command Runner"));
    assert_eq!(spawned[0].prompt.as_deref(), Some(PROMPT));
    assert!(
        !spawned[0].finished,
        "1.5.x GENERIC ack proves spawn only, not child completion"
    );
}

#[test]
fn two_flat_invoke_subagent_calls_pair_with_generic_acks_in_order() {
    const CHILD_A: &str = "ed91d225-106a-48fd-9599-c37f768f36a6";
    const CHILD_B: &str = "11ebd7f9-01bd-496e-a50b-f4d464bbbd38";

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let parent = write_subagent_fixture(
        dir.path(),
        SESSION_ID,
        include_str!("tests/fixtures/subagent_flat_two_children.jsonl"),
    );
    for child in [CHILD_A, CHILD_B] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }

    let a = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        CHILD_A,
        &workspace,
    )
    .expect("first flat child correlates");
    let b = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        CHILD_B,
        &workspace,
    )
    .expect("second flat child correlates");
    assert_eq!(a.role.as_deref(), Some("Subagent A Shell Runner"));
    assert_eq!(b.role.as_deref(), Some("Subagent B Shell Runner"));

    let spawned = spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace);
    assert_eq!(
        spawned
            .iter()
            .map(|child| (
                child.child_agent_id.as_str(),
                child.agent_name.as_deref(),
                child.role.as_deref(),
                child.finished,
            ))
            .collect::<Vec<_>>(),
        [
            (
                CHILD_A,
                Some("self"),
                Some("Subagent A Shell Runner"),
                false
            ),
            (
                CHILD_B,
                Some("self"),
                Some("Subagent B Shell Runner"),
                false
            ),
        ]
    );
}

#[test]
fn unrelated_generic_rows_neither_void_subagents_nor_count_acks_as_background_tasks() {
    const FLAT_CHILD: &str = "e191dc2b-a952-4c18-84b8-6a7018a60b5b";

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let fixture = include_str!("tests/fixtures/subagent_flat_with_background_tool.jsonl");
    let parent = write_subagent_fixture(dir.path(), SESSION_ID, fixture);
    write_transcript_named(
        dir.path(),
        FLAT_CHILD,
        "transcript.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );

    let correlated = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        FLAT_CHILD,
        &workspace,
    )
    .expect("unrelated GENERIC rows must not void flat subagent correlation");
    assert_eq!(correlated.role.as_deref(), Some("Shell Command Runner"));

    let spawned = spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace);
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].child_agent_id.as_str(), FLAT_CHILD);
    assert!(!spawned[0].finished);

    let spoofed = format!(
        "{fixture}\n{}",
        json!({
            "step_index": 8,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "DONE",
            "created_at": AT_12,
            "content": format!(
                "Created At: 2026-11-25T07:16:00-06:00\nCompleted At: 2026-11-25T07:16:00-06:00\nCommand exited with code 0.\n\nCommand output:\nCreated the following subagent:\n{{\"conversationId\":\"spoofed-child\",\"logAbsoluteUri\":\"__HOME_URI__/brain/{FLAT_CHILD}/.system_generated/logs/transcript.jsonl\",\"workspaceUris\":[\"__WORKSPACE_URI__\"]}}"
            ),
        })
    );
    let spoofed_parent = write_subagent_fixture(dir.path(), SESSION_ID, &spoofed);
    let spawned = spawned_subagents_with_home(dir.path(), &spoofed_parent, SESSION_ID, &workspace);
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].child_agent_id.as_str(), FLAT_CHILD);

    let shells = session::running_background_shells_under(
        dir.path(),
        &parent,
        SESSION_ID,
        AT_12.parse().unwrap(),
    )
    .expect("background shells");
    assert_eq!(shells.len(), 1);
    assert_eq!(shells[0].id, "73a69aaa-de21-4e7c-a8e9-001a0bd06bb3/task-3");
    assert_eq!(shells[0].command.as_deref(), Some("sleep 10"));
}

#[test]
fn flat_invoke_subagent_rejects_pending_torn_mismatched_duplicate_unsafe_and_tail_overflow() {
    const FLAT_CHILD: &str = "e3853508-d326-4994-8c58-ac0eaa585583";
    const CHILD_A: &str = "ed91d225-106a-48fd-9599-c37f768f36a6";
    const CHILD_B: &str = "11ebd7f9-01bd-496e-a50b-f4d464bbbd38";

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    for child in [FLAT_CHILD, CHILD_A, CHILD_B] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }

    let one = include_str!("tests/fixtures/subagent_flat_one_child.jsonl");
    let two = include_str!("tests/fixtures/subagent_flat_two_children.jsonl");
    let baseline = write_subagent_fixture(dir.path(), SESSION_ID, one);
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &baseline,
            SESSION_ID,
            &workspace,
            FLAT_CHILD,
            &workspace,
        )
        .is_some(),
        "unmodified baseline must correlate before mutations reject it"
    );

    let assert_rejected = |label: &str, fixture: &str, child_id: &str| {
        let parent = write_subagent_fixture(dir.path(), SESSION_ID, fixture);
        assert!(
            correlate_subagent_with_home(
                dir.path(),
                &parent,
                SESSION_ID,
                &workspace,
                child_id,
                &workspace,
            )
            .is_none(),
            "{label}: correlate_subagent should reject"
        );
        assert!(
            spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace).is_empty(),
            "{label}: spawned_subagents should reject"
        );
    };

    let rewrite_generic_ack = |fixture: &str, rewrite: &dyn Fn(&mut Value)| -> String {
        let mut records = fixture
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let ack = records
            .iter_mut()
            .find(|record| {
                record["type"] == "GENERIC"
                    && record["content"]
                        .as_str()
                        .is_some_and(|c| c.contains("Created the following subagent:"))
            })
            .expect("generic subagent ack");
        rewrite(ack);
        records
            .into_iter()
            .map(|record| record.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };

    let pending = one
        .lines()
        .filter(|line| !line.contains("Created the following subagent:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_rejected("pending flat call", &pending, FLAT_CHILD);

    let running_ack = rewrite_generic_ack(one, &|ack| {
        ack["status"] = json!("RUNNING");
    });
    assert_rejected("non-DONE ack", &running_ack, FLAT_CHILD);

    let extra_ack_line = one
        .lines()
        .find(|line| line.contains("Created the following subagent:"))
        .unwrap();
    assert_rejected("extra ack", &format!("{one}\n{extra_ack_line}"), FLAT_CHILD);

    let extra_obj = rewrite_generic_ack(one, &|ack| {
        let content = ack["content"].as_str().unwrap();
        ack["content"] = json!(format!(
            "{content}\n{{\"conversationId\":\"extra-child\",\"logAbsoluteUri\":\"file:///tmp/extra.jsonl\"}}"
        ));
    });
    assert_rejected("extra JSON object in ack", &extra_obj, FLAT_CHILD);

    let malformed = rewrite_generic_ack(one, &|ack| {
        let content = ack["content"].as_str().unwrap();
        ack["content"] = json!(content.replacen("\"logAbsoluteUri\"", "\"missingLogUri\"", 1));
    });
    assert_rejected("malformed ack", &malformed, FLAT_CHILD);

    let duplicate = two.replace(CHILD_B, CHILD_A);
    assert_rejected("duplicate child id", &duplicate, CHILD_A);

    let escaped_log = one.replace(
        &format!("brain/{FLAT_CHILD}/.system_generated/logs/transcript.jsonl"),
        &format!("brain/{CHILD_A}/.system_generated/logs/transcript.jsonl"),
    );
    assert_rejected("escaped log URI", &escaped_log, FLAT_CHILD);

    let remote_log = one.replacen("__HOME_URI__", "https://example.invalid", 1);
    assert_rejected("non-file log URI", &remote_log, FLAT_CHILD);

    let remote_ws = one.replace("__WORKSPACE_URI__", "https://example.invalid");
    assert_rejected("remote workspace URI", &remote_ws, FLAT_CHILD);

    let relative_ws = one.replacen(
        "\"TypeName\":\"self\"",
        "\"TypeName\":\"self\",\"Workspace\":\"relative/path\"",
        1,
    );
    assert_rejected("relative workspace", &relative_ws, FLAT_CHILD);

    let torn_parent = write_subagent_fixture(dir.path(), SESSION_ID, one);
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&torn_parent)
            .unwrap();
        write!(file, "\n{{\"step_index\":9").unwrap();
    }
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &torn_parent,
            SESSION_ID,
            &workspace,
            FLAT_CHILD,
            &workspace,
        )
        .is_none()
    );
    assert!(
        spawned_subagents_with_home(dir.path(), &torn_parent, SESSION_ID, &workspace).is_empty()
    );

    let mut overflow = one.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
    overflow.insert(
        2,
        json!({
            "step_index": 99,
            "source": "SYSTEM",
            "type": "CHECKPOINT",
            "status": "DONE",
            "created_at": AT_12,
            "content": "x".repeat(70 * 1024),
        })
        .to_string(),
    );
    let overflow_parent = write_subagent_fixture(dir.path(), SESSION_ID, &overflow.join("\n"));
    assert!(std::fs::metadata(&overflow_parent).unwrap().len() > 64 * 1024);
    assert!(
        correlate_subagent_with_home(
            dir.path(),
            &overflow_parent,
            SESSION_ID,
            &workspace,
            FLAT_CHILD,
            &workspace,
        )
        .is_none()
    );
    assert!(
        spawned_subagents_with_home(dir.path(), &overflow_parent, SESSION_ID, &workspace)
            .is_empty()
    );
}

#[test]
fn failed_flat_invoke_subagent_error_row_yields_no_child_and_allows_later_retry_to_pair() {
    const RETRY_CHILD: &str = "15de371b-2484-4ab5-ac31-d9f1d4448544";
    const SECOND_CHILD: &str = "11ebd7f9-01bd-496e-a50b-f4d464bbbd38";

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    for child in [RETRY_CHILD, SECOND_CHILD] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }

    let retry_fixture = include_str!("tests/fixtures/subagent_flat_retry_after_error.jsonl");
    let parent = write_subagent_fixture(dir.path(), SESSION_ID, retry_fixture);
    let correlated = correlate_subagent_with_home(
        dir.path(),
        &parent,
        SESSION_ID,
        &workspace,
        RETRY_CHILD,
        &workspace,
    )
    .expect("retried child after failed invoke_subagent must correlate");
    assert_eq!(
        correlated.agent_name.as_deref(),
        Some("rimz-control-e9002e0d677a")
    );
    assert_eq!(correlated.role.as_deref(), Some("worker"));

    let spawned = spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace);
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].child_agent_id.as_str(), RETRY_CHILD);
    assert_eq!(
        spawned[0].agent_name.as_deref(),
        Some("rimz-control-e9002e0d677a")
    );
    assert_eq!(spawned[0].role.as_deref(), Some("worker"));
    assert!(!spawned[0].finished);

    let two = include_str!("tests/fixtures/subagent_flat_two_children.jsonl");
    let mut two_records = two
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    two_records[2] = json!({
        "step_index": 2,
        "source": "MODEL",
        "type": "GENERIC",
        "status": "ERROR",
        "error": "subagent \"self\" not found or not allowed to be invoked",
        "created_at": AT_12,
        "content": "Created At: 2026-11-25T10:01:52-06:00\nCompleted At: 2026-11-25T10:01:52-06:00\nEncountered error in step execution: subagent \"self\" not found or not allowed to be invoked",
    });
    let parallel_partial = two_records
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let parallel_parent = write_subagent_fixture(dir.path(), SESSION_ID, &parallel_partial);
    let parallel_spawned =
        spawned_subagents_with_home(dir.path(), &parallel_parent, SESSION_ID, &workspace);
    assert_eq!(parallel_spawned.len(), 1);
    assert_eq!(parallel_spawned[0].child_agent_id.as_str(), SECOND_CHILD);
    assert_eq!(
        parallel_spawned[0].role.as_deref(),
        Some("Subagent B Shell Runner")
    );

    let sibling_tool_error = [
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": AT_10,
            "tool_calls": [
                {"name": "run_command", "args": {"CommandLine": "false"}},
                {"name": "invoke_subagent", "args": {"Prompt": "run", "Role": "worker", "TypeName": "rimz-control-e9002e0d677a", "Workspace": "inherit"}}
            ],
        }),
        json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "ERROR",
            "error": "command failed",
            "created_at": AT_12,
            "content": "Created At: 2026-11-25T10:01:52-06:00\nCompleted At: 2026-11-25T10:01:52-06:00\nEncountered error in step execution: command failed",
        }),
        json!({
            "step_index": 3,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "DONE",
            "created_at": AT_12,
            "content": format!(
                "Created At: 2026-11-25T10:01:56-06:00\nCompleted At: 2026-11-25T10:01:56-06:00\nCreated the following subagent:\n{{\"conversationId\":\"{RETRY_CHILD}\",\"logAbsoluteUri\":\"__HOME_URI__/brain/{RETRY_CHILD}/.system_generated/logs/transcript.jsonl\",\"workspaceUris\":[\"__WORKSPACE_URI__\"]}}"
            ),
        }),
    ]
    .iter()
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let sibling_parent = write_subagent_fixture(dir.path(), SESSION_ID, &sibling_tool_error);
    let sibling_spawned =
        spawned_subagents_with_home(dir.path(), &sibling_parent, SESSION_ID, &workspace);
    assert_eq!(sibling_spawned.len(), 1);
    assert_eq!(sibling_spawned[0].child_agent_id.as_str(), RETRY_CHILD);

    let assert_rejected = |label: &str, fixture: &str| {
        let parent = write_subagent_fixture(dir.path(), SESSION_ID, fixture);
        assert!(
            correlate_subagent_with_home(
                dir.path(),
                &parent,
                SESSION_ID,
                &workspace,
                RETRY_CHILD,
                &workspace,
            )
            .is_none(),
            "{label}: correlate_subagent should reject"
        );
        assert!(
            spawned_subagents_with_home(dir.path(), &parent, SESSION_ID, &workspace).is_empty(),
            "{label}: spawned_subagents should reject"
        );
    };

    let missing_error = retry_fixture
        .lines()
        .filter(|line| !line.contains("\"status\":\"ERROR\""))
        .collect::<Vec<_>>()
        .join("\n");
    assert_rejected("missing answer row for first call", &missing_error);

    let echoed_in_command_output = retry_fixture
        .lines()
        .map(|line| {
            let mut value = serde_json::from_str::<Value>(line).unwrap();
            if value["step_index"] == 2 {
                value = json!({
                    "step_index": 2,
                    "source": "MODEL",
                    "type": "GENERIC",
                    "status": "DONE",
                    "created_at": AT_12,
                    "content": "Created At: 2026-11-25T10:01:52-06:00\nCompleted At: 2026-11-25T10:01:52-06:00\nCommand exited with code 0.\n\nCommand output:\nEncountered error in step execution: subagent \"self\" not found or not allowed to be invoked",
                });
            }
            value.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_rejected(
        "DONE command output echoing error phrase",
        &echoed_in_command_output,
    );

    let wrong_step_error = retry_fixture
        .lines()
        .map(|line| {
            let mut value = serde_json::from_str::<Value>(line).unwrap();
            if value["step_index"] == 2 {
                value["step_index"] = json!(9);
            }
            value.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_rejected("ERROR row at unrelated step_index", &wrong_step_error);

    let missing_error_field = retry_fixture
        .lines()
        .map(|line| {
            let mut value = serde_json::from_str::<Value>(line).unwrap();
            if value["step_index"] == 2 {
                value.as_object_mut().unwrap().remove("error");
            }
            value.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_rejected("ERROR row missing error field", &missing_error_field);
}
#[test]
fn discovery_prefers_full_transcripts_and_cache_for_fresh_pairing_only() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let full = write_transcript(dir.path(), SESSION_ID);
    let legacy = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript.jsonl",
        &include_str!("tests/fixtures/transcript_full.jsonl").replace("ping", "legacy prompt"),
    );
    assert_eq!(
        session::latest_prompt_under(dir.path(), &full, SESSION_ID).as_deref(),
        Some("ping")
    );
    assert_eq!(
        session::latest_prompt_under(dir.path(), &legacy, SESSION_ID).as_deref(),
        Some("legacy prompt")
    );
    std::fs::create_dir_all(dir.path().join("cache")).unwrap();
    std::fs::write(
        dir.path().join("cache/last_conversations.json"),
        json!({workspace.to_str().unwrap(): SESSION_ID}).to_string(),
    )
    .unwrap();
    let observations = session::discover_under(dir.path(), &workspace);
    assert_eq!(observations.len(), 1);
    let observation = &observations[0];
    let at = AT_09.parse().unwrap();
    assert_eq!(
        (
            observation.session_id.as_str(),
            observation.transcript_path.as_path(),
            observation.first_event_at,
            observation.last_activity,
            observation.fresh_binding_at,
            local_state(observation).latest_prompt.as_deref()
        ),
        (
            SESSION_ID,
            full.as_path(),
            Some(at),
            at,
            Some(at),
            Some("ping")
        )
    );
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let exact_resume_only = session::discover_under(dir.path(), &other);
    assert_eq!(exact_resume_only.len(), 1);
    assert!(exact_resume_only[0].fresh_binding_at.is_none());
    let unknown = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_debug.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );
    assert!(session::latest_prompt_under(dir.path(), &unknown, SESSION_ID).is_none());
    assert!(session::latest_prompt_under(dir.path(), &full, "other-conversation").is_none());
    assert_eq!(
        session::login_home(&BTreeMap::from([
            (session::HOME_ENV.to_owned(), "/tmp/agy".to_owned()),
            ("HOME".to_owned(), "/home/user".to_owned()),
        ])),
        Some(Path::new("/tmp/agy").to_path_buf())
    );
    assert_eq!(
        session::login_home(&BTreeMap::from([(
            "HOME".to_owned(),
            "/home/user".to_owned()
        )])),
        Some(Path::new("/home/user/.gemini/antigravity-cli").to_path_buf())
    );
}
#[test]
fn discovery_cache_batches_workspaces_and_revalidates_changed_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let transcript = write_transcript(dir.path(), SESSION_ID);
    std::fs::create_dir_all(dir.path().join("cache")).unwrap();
    let index = dir.path().join("cache/last_conversations.json");
    std::fs::write(
        &index,
        json!({first.to_str().unwrap(): SESSION_ID}).to_string(),
    )
    .unwrap();
    let mut cache = session::DiscoveryCacheHarness::new();
    let start = Instant::now();

    assert_eq!(
        cache
            .refresh(dir.path(), &[first.as_path(), second.as_path()], start)
            .len(),
        2
    );
    assert_eq!(cache.work(), (1, 1, 1));
    assert_eq!(
        cache
            .refresh(dir.path(), &[first.as_path(), second.as_path()], start)
            .len(),
        2
    );
    assert_eq!(cache.work(), (1, 1, 1));

    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .unwrap(),
        "{}",
        user_record(9, "2026-07-13T23:24:00Z", "changed")
    )
    .unwrap();
    assert_eq!(
        cache
            .refresh(dir.path(), &[first.as_path(), second.as_path()], start)
            .len(),
        2
    );
    assert_eq!(cache.work(), (1, 1, 2));

    std::fs::write(
        index,
        json!({second.to_str().unwrap(): SESSION_ID}).to_string(),
    )
    .unwrap();
    cache.refresh(dir.path(), &[first.as_path(), second.as_path()], start);
    assert_eq!(cache.work(), (1, 2, 2));

    cache.refresh(
        dir.path(),
        &[first.as_path(), second.as_path()],
        start + Duration::from_secs(30),
    );
    assert_eq!(cache.work(), (2, 3, 3));
}
#[test]
fn bounded_discovery_can_lose_an_older_prompt_from_a_long_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let mut records = vec![user_record(0, "2026-07-13T23:00:00Z", "sticky label")];
    for step in 1..=900 {
        records.push(planner_record(step, AT_10, Some(json!([]))));
    }
    let transcript = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &records.join("\n"),
    );
    assert!(std::fs::metadata(&transcript).unwrap().len() > 64 * 1024);
    let observation = session::discover_under(dir.path(), &workspace).remove(0);
    assert_eq!(local_state(&observation).status, AgentStatus::Success);
    assert!(local_state(&observation).latest_prompt.is_none());
}
#[test]
fn first_invocation_recovers_only_the_latest_completed_visible_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let torn = user_record(5, "2026-07-13T23:23:13Z", "torn");
    let mut lines = vec!["not-json".to_owned()];
    for (step, source, kind, status, at, content) in [
        (
            0,
            "SYSTEM",
            "CHECKPOINT",
            "DONE",
            "2026-07-13T23:23:08Z",
            "internal description",
        ),
        (
            1,
            "USER_EXPLICIT",
            "USER_INPUT",
            "IN_PROGRESS",
            AT_10,
            "partial description",
        ),
        (2, "MODEL", "USER_INPUT", "DONE", AT_11, "wrong source"),
    ] {
        lines.push(record(step, source, kind, status, at, content).to_string());
    }
    lines.extend([
        user_record(4, AT_12, "  label this turn  "),
        torn[..torn.len() / 2].to_owned(),
    ]);
    let transcript = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &lines.join("\n"),
    );
    let payload = with(
        &hook_payload(),
        [
            ("transcriptPath", json!(transcript)),
            ("invocationNum", json!(0)),
        ],
    );
    let started = observe_lifecycle_with_prompt_reader("PreInvocation", &payload, |path, id, _| {
        session::latest_prompt_under(dir.path(), path, id)
    })
    .unwrap();
    assert_eq!(started.prompt.as_deref(), Some("label this turn"));
    let stopped = observe_lifecycle_with_prompt_reader(
        "Stop",
        &with(
            &payload,
            [
                ("fullyIdle", json!(true)),
                ("terminationReason", json!("model_stop")),
            ],
        ),
        |_, _, _| panic!("Stop must not read transcripts"),
    )
    .unwrap();
    assert!(stopped.prompt.is_none());
    let unknown = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_debug.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );
    let rejected = observe_lifecycle_with_prompt_reader(
        "PreInvocation",
        &with(&payload, [("transcriptPath", json!(unknown))]),
        |path, id, _| session::latest_prompt_under(dir.path(), path, id),
    )
    .unwrap();
    assert!(rejected.prompt.is_none());
}
#[test]
fn post_invocation_reports_each_prompt_taken_in_mid_turn_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut lines = vec![
        user_record(0, AT_09, "run three commands"),
        planner_record(1, AT_09, None),
        planner_record(7, AT_09, None),
    ];
    let post = |lines: &[String], invocation: u64, initial_steps: u64| {
        let transcript = write_transcript_named(
            dir.path(),
            SESSION_ID,
            "transcript_full.jsonl",
            &lines.join("\n"),
        );
        let payload = with(
            &hook_payload(),
            [
                ("transcriptPath", json!(transcript)),
                ("invocationNum", json!(invocation)),
                ("initialNumSteps", json!(initial_steps)),
            ],
        );
        decode_lifecycle_fields("PostInvocation", &payload, |path, id, read| {
            session::read_prompt_under(dir.path(), path, id, read)
        })
        .lifecycle
    };
    assert!(
        post(&lines, 0, 1).is_none(),
        "the opener reported the first prompt"
    );
    assert!(post(&lines, 1, 7).is_none());
    lines.extend([
        user_record(
            8,
            AT_10,
            "<USER_REQUEST>Also include STEERAPPLE.</USER_REQUEST>",
        ),
        planner_record(9, AT_10, None),
    ]);
    let reported = post(&lines, 2, 8).expect("the invocation that took the steer in reports it");
    assert_eq!(
        reported.signal,
        LifecycleSignal::TurnStarted { turn_id: None }
    );
    assert!(
        reported.is_state_snapshot(),
        "a steer joins the running turn rather than opening one"
    );
    assert_eq!(reported.prompt.as_deref(), Some("Also include STEERAPPLE."));
    assert!(
        post(&lines, 3, 10).is_none(),
        "each later invocation begins past it"
    );
    assert!(post(&lines, 4, 13).is_none());
    lines.extend([user_record(15, AT_11, "Also include STEERBERRY.")]);
    assert_eq!(
        post(&lines, 5, 15).and_then(|reported| reported.prompt.map(|prompt| prompt.to_string())),
        Some("Also include STEERBERRY.".to_owned()),
    );
    lines.push(planner_record(16, AT_11, None));
    assert!(
        post(&lines, 0, 17).is_none(),
        "a continuation takes no prompt in"
    );

    let two_steers = vec![
        user_record(0, AT_09, "sleep"),
        planner_record(32, AT_10, None),
        user_record(33, AT_10, "Also include the word RZLIVE3TA."),
        user_record(34, AT_10, "Also include the word RZLIVE3TB."),
        planner_record(35, AT_11, None),
    ];
    assert_eq!(
        post(&two_steers, 4, 33)
            .and_then(|reported| reported.prompt.map(|prompt| prompt.to_string())),
        Some("Also include the word RZLIVE3TA.\n\nAlso include the word RZLIVE3TB.".to_owned()),
    );

    let drained = vec![
        user_record(0, AT_09, "sleep"),
        planner_record(3, AT_10, None),
        user_record(4, AT_11, "Also include PLUM."),
    ];
    assert!(
        post(&drained, 0, 5).is_none(),
        "a queued prompt agy drains at the turn's end is the opener's to report"
    );
    assert!(
        post(&drained, 1, 3).is_none(),
        "a report applied after the drain stops at its own invocation's answer"
    );
    let apart = vec![
        user_record(0, AT_09, "sleep"),
        user_record(8, AT_10, "Also include APPLE."),
        record(
            9,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            AT_10,
            "Task 2 completed",
        )
        .to_string(),
        user_record(10, AT_10, "Also include BERRY."),
        planner_record(11, AT_11, None),
        user_record(12, AT_11, "the next turn's prompt"),
    ];
    assert_eq!(
        post(&apart, 2, 8).and_then(|reported| reported.prompt.map(|prompt| prompt.to_string())),
        Some("Also include APPLE.\n\nAlso include BERRY.".to_owned()),
        "a row that is no answer between two steers ends nothing"
    );
    let continuation_steer = [
        user_record(0, AT_09, "run background"),
        planner_record(1, AT_09, None),
        user_record(4, AT_10, "/compact"),
        record(5, "SYSTEM", "CHECKPOINT", "DONE", AT_10, "summary").to_string(),
        user_record(7, AT_11, "Also include STEERAFTER."),
        planner_record(8, AT_11, None),
    ];
    let continuation_path = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &continuation_steer.join("\n"),
    );
    let compact_steer = with(
        &hook_payload(),
        [
            ("transcriptPath", json!(continuation_path)),
            ("invocationNum", json!(1)),
            ("initialNumSteps", json!(7)),
            ("lastUserInput", json!("/compact")),
        ],
    );
    let reported = decode_lifecycle_fields("PostInvocation", &compact_steer, |p, id, read| {
        session::read_prompt_under(dir.path(), p, id, read)
    })
    .lifecycle
    .expect("a steer into a post-compaction continuation is reported");
    assert_eq!(reported.prompt.as_deref(), Some("Also include STEERAFTER."));
    assert!(reported.is_state_snapshot());
    let after_steer = with(
        &compact_steer,
        [("invocationNum", json!(2)), ("initialNumSteps", json!(9))],
    );
    assert!(
        decode_lifecycle_fields("PostInvocation", &after_steer, |p, id, read| {
            session::read_prompt_under(dir.path(), p, id, read)
        })
        .lifecycle
        .is_none(),
        "a later invocation begins past the steered prompt"
    );
    let pre_checkpoint = with(
        &compact_steer,
        [("invocationNum", json!(0)), ("initialNumSteps", json!(4))],
    );
    assert!(
        decode_lifecycle_fields("PostInvocation", &pre_checkpoint, |p, id, read| {
            session::read_prompt_under(dir.path(), p, id, read)
        })
        .lifecycle
        .is_none(),
        "a read starting at a bare /compact row stops before its CHECKPOINT"
    );
    let rewound_steer = vec![
        user_record(0, AT_09, "turn 1"),
        planner_record(1, AT_09, None),
        user_record(2, AT_09, "old turn 2"),
        planner_record(3, AT_10, None),
        user_record(2, AT_11, "new turn 2"),
        user_record(3, AT_11, "Also include POSTREWIND."),
        planner_record(4, AT_11, None),
    ];
    assert_eq!(
        post(&rewound_steer, 1, 3)
            .and_then(|reported| reported.prompt.map(|prompt| prompt.to_string())),
        Some("Also include POSTREWIND.".to_owned()),
    );
    let rewound_no_steer = vec![
        user_record(0, AT_09, "turn 1"),
        planner_record(1, AT_09, None),
        user_record(2, AT_09, "old turn 2"),
        user_record(3, AT_10, "stale steer before rewind"),
        planner_record(4, AT_10, None),
        user_record(2, AT_11, "new turn 2"),
        planner_record(3, AT_11, None),
    ];
    assert!(post(&rewound_no_steer, 1, 3).is_none());
    let rewound_over_checkpoint = vec![
        user_record(0, AT_09, "turn 1"),
        user_record(1, AT_09, "/compact"),
        record(2, "SYSTEM", "CHECKPOINT", "DONE", AT_10, "old summary").to_string(),
        user_record(3, AT_10, "old queued"),
        planner_record(4, AT_10, None),
        user_record(1, AT_11, "new turn after rewind"),
        planner_record(2, AT_11, None),
        user_record(3, AT_11, "Also include FRESHSTEER."),
        planner_record(4, AT_11, None),
    ];
    let fresh_steer = post(&rewound_over_checkpoint, 1, 3).expect("fresh steer after rewind");
    assert!(fresh_steer.is_state_snapshot());
    assert_eq!(
        fresh_steer.prompt.as_deref(),
        Some("Also include FRESHSTEER.")
    );
    let unreadable = with(
        &hook_payload(),
        [("invocationNum", json!(2)), ("initialNumSteps", json!(8))],
    );
    let fields = decode_lifecycle_fields("PostInvocation", &unreadable, |_, _, _| {
        PromptEvidence::Unread
    });
    assert!(
        fields.lifecycle.is_none(),
        "an unread transcript reports nothing"
    );
    assert_eq!(fields.agent_id.as_deref(), Some(SESSION_ID));
}

#[test]
fn post_invocation_behind_bare_compact_opens_turn_while_other_rows_stay_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let decode = |lines: &[String], initial_steps: u64, invocation: u64| {
        let transcript = write_transcript_named(
            dir.path(),
            SESSION_ID,
            "transcript_full.jsonl",
            &lines.join("\n"),
        );
        let payload = with(
            &hook_payload(),
            [
                ("transcriptPath", json!(transcript)),
                ("invocationNum", json!(invocation)),
                ("initialNumSteps", json!(initial_steps)),
                ("lastUserInput", json!("/compact")),
            ],
        );
        let obs = decode_lifecycle_fields("PostInvocation", &payload, |path, id, read| {
            session::read_prompt_under(dir.path(), path, id, read)
        })
        .lifecycle
        .expect("PostInvocation with user row emits TurnStarted");
        let is_snapshot = obs.is_state_snapshot();
        (
            obs.signal,
            obs.prompt.map(|prompt| prompt.to_string()),
            is_snapshot,
        )
    };
    let checkpoint = |step: u64, content: &str| {
        record(step, "SYSTEM", "CHECKPOINT", "DONE", AT_10, content).to_string()
    };
    let sys_msg = |step: u64, content: &str| {
        record(step, "SYSTEM", "SYSTEM_MESSAGE", "DONE", AT_10, content).to_string()
    };
    let sdk_sys_msg = |step: u64, content: &str| {
        record(step, "SYSTEM_SDK", "SYSTEM_MESSAGE", "DONE", AT_10, content).to_string()
    };
    let tool_row =
        |step: u64| record(step, "MODEL", "GENERIC", "DONE", AT_10, "tool output").to_string();

    let big_checkpoint_lines = vec![
        planner_record(619, AT_09, None),
        user_record(620, AT_10, "<USER_REQUEST>\n/compact\n</USER_REQUEST>"),
        checkpoint(621, &"s".repeat(70_000)),
        user_record(
            622,
            AT_11,
            "<USER_REQUEST>\nFollow-up after large checkpoint.\n</USER_REQUEST>",
        ),
        planner_record(623, AT_11, None),
    ];
    let big_path = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &big_checkpoint_lines.join("\n"),
    );
    let tail = crate::agents::transcript_fs::read_transcript_tail_with_status(&big_path)
        .expect("tail reads");
    assert!(
        !tail.whole_file,
        "70 KiB checkpoint forces a bounded tail read"
    );
    assert!(
        tail.text
            .lines()
            .next()
            .is_some_and(|line| line.contains("\"step_index\":622")),
        "tail must start exactly at from_step (622), got: {:?}",
        tail.text.lines().next()
    );

    let edge_tail_suffix = [
        user_record(
            622,
            AT_11,
            "<USER_REQUEST>\nFollow-up at checkpoint tail edge.\n</USER_REQUEST>",
        ),
        planner_record(623, AT_11, None),
    ];
    let edge_cp_overhead = checkpoint(621, "").len() + edge_tail_suffix.join("\n").len() + 2;
    let edge_cp_pad = (64 * 1024) - edge_cp_overhead - 40;
    let checkpoint_edge_lines = vec![
        record(
            619,
            "MODEL",
            "PLANNER_RESPONSE",
            "DONE",
            AT_09,
            &"p".repeat(4_000),
        )
        .to_string(),
        user_record(620, AT_10, "<USER_REQUEST>\n/compact\n</USER_REQUEST>"),
        checkpoint(621, &"s".repeat(edge_cp_pad)),
        edge_tail_suffix[0].clone(),
        edge_tail_suffix[1].clone(),
    ];
    let edge_path = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &checkpoint_edge_lines.join("\n"),
    );
    let edge_tail = crate::agents::transcript_fs::read_transcript_tail_with_status(&edge_path)
        .expect("edge tail reads");
    assert!(!edge_tail.whole_file);
    assert!(
        edge_tail
            .text
            .lines()
            .next()
            .is_some_and(|line| line.contains("\"step_index\":621")),
        "edge tail must start at from_step - 1 (621), got: {:?}",
        edge_tail.text.lines().next()
    );

    struct Case<'a> {
        label: &'a str,
        lines: Vec<String>,
        bound: u64,
        invocation: u64,
        prompt: &'a str,
        is_snapshot: bool,
    }
    let cases = [
        Case {
            label: "incident_bare_compact_then_checkpoint_then_followup",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(620, AT_10, "<USER_REQUEST>\n/compact\n</USER_REQUEST>"),
                checkpoint(621, "summary"),
                user_record(
                    622,
                    AT_11,
                    "<USER_REQUEST>\nType: AGENT_MESSAGE\nFrom: @coder\nContent:\nContinue.\n</USER_REQUEST>",
                ),
                planner_record(623, AT_11, None),
            ],
            bound: 622,
            invocation: 0,
            prompt: "Type: AGENT_MESSAGE\nFrom: @coder\nContent:\nContinue.",
            is_snapshot: false,
        },
        Case {
            label: "two_followups_queued_behind_bare_compact",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(620, AT_10, "/compact"),
                checkpoint(621, "summary"),
                user_record(622, AT_11, "First follow-up."),
                user_record(623, AT_11, "Second follow-up."),
                planner_record(624, AT_11, None),
            ],
            bound: 622,
            invocation: 0,
            prompt: "First follow-up.\n\nSecond follow-up.",
            is_snapshot: false,
        },
        Case {
            label: "bare_compact_with_intervening_system_message_before_checkpoint",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(620, AT_10, "/compact"),
                sys_msg(621, "Server restarted"),
                checkpoint(622, "summary"),
                user_record(623, AT_11, "Follow-up after restart notice."),
                planner_record(624, AT_11, None),
            ],
            bound: 623,
            invocation: 0,
            prompt: "Follow-up after restart notice.",
            is_snapshot: false,
        },
        Case {
            label: "bare_compact_with_injected_system_sdk_message_before_checkpoint",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(620, AT_10, "/compact"),
                sdk_sys_msg(621, "Smart compaction reminder"),
                checkpoint(622, "summary"),
                user_record(623, AT_11, "Follow-up after injected reminder."),
                planner_record(624, AT_11, None),
            ],
            bound: 623,
            invocation: 0,
            prompt: "Follow-up after injected reminder.",
            is_snapshot: false,
        },
        Case {
            label: "bare_compact_with_nonzero_invocation_num_opens_turn",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(620, AT_10, "<USER_REQUEST>\n/compact\n</USER_REQUEST>"),
                checkpoint(621, "summary"),
                user_record(622, AT_11, "Follow-up on invocation 1."),
                planner_record(623, AT_11, None),
            ],
            bound: 622,
            invocation: 1,
            prompt: "Follow-up on invocation 1.",
            is_snapshot: false,
        },
        Case {
            label: "tail_starting_exactly_at_from_step_falls_back_to_whole_file",
            lines: big_checkpoint_lines,
            bound: 622,
            invocation: 0,
            prompt: "Follow-up after large checkpoint.",
            is_snapshot: false,
        },
        Case {
            label: "tail_starting_at_checkpoint_falls_back_to_whole_file",
            lines: checkpoint_edge_lines,
            bound: 622,
            invocation: 0,
            prompt: "Follow-up at checkpoint tail edge.",
            is_snapshot: false,
        },
        Case {
            label: "checkpoint_closing_compact_with_text_stays_snapshot",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(
                    620,
                    AT_10,
                    "<USER_REQUEST>\n/compact continue\n</USER_REQUEST>",
                ),
                checkpoint(621, "summary"),
                user_record(622, AT_11, "Steer after compact continue."),
                planner_record(623, AT_11, None),
            ],
            bound: 622,
            invocation: 1,
            prompt: "Steer after compact continue.",
            is_snapshot: true,
        },
        Case {
            label: "checkpoint_without_bare_compact_stays_snapshot",
            lines: vec![
                user_record(618, AT_09, "/compact"),
                checkpoint(619, "earlier summary"),
                tool_row(620),
                checkpoint(621, "auto summary"),
                user_record(622, AT_11, "Steer after auto checkpoint."),
                planner_record(623, AT_11, None),
            ],
            bound: 622,
            invocation: 1,
            prompt: "Steer after auto checkpoint.",
            is_snapshot: true,
        },
        Case {
            label: "planner_response_at_from_step_minus_one_stays_snapshot",
            lines: vec![
                user_record(620, AT_10, "/compact"),
                planner_record(621, AT_10, None),
                user_record(622, AT_11, "Steer after planner."),
                planner_record(623, AT_11, None),
            ],
            bound: 622,
            invocation: 1,
            prompt: "Steer after planner.",
            is_snapshot: true,
        },
        Case {
            label: "tool_row_at_from_step_minus_one_stays_snapshot",
            lines: vec![
                user_record(620, AT_10, "/compact"),
                tool_row(621),
                user_record(622, AT_11, "Steer after tool."),
                planner_record(623, AT_11, None),
            ],
            bound: 622,
            invocation: 1,
            prompt: "Steer after tool.",
            is_snapshot: true,
        },
        Case {
            label: "continuation_whose_first_user_row_is_above_from_step_stays_snapshot",
            lines: vec![
                planner_record(619, AT_09, None),
                user_record(620, AT_10, "/compact"),
                checkpoint(621, "summary"),
                sys_msg(622, "Task finished"),
                user_record(623, AT_11, "Steer into continuation."),
                planner_record(624, AT_11, None),
            ],
            bound: 622,
            invocation: 0,
            prompt: "Steer into continuation.",
            is_snapshot: true,
        },
    ];

    let actual: Vec<_> = cases
        .iter()
        .map(|case| {
            let (signal, prompt, is_snapshot) = decode(&case.lines, case.bound, case.invocation);
            (case.label, signal, prompt, is_snapshot)
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|case| {
            (
                case.label,
                LifecycleSignal::TurnStarted { turn_id: None },
                Some(case.prompt.to_owned()),
                case.is_snapshot,
            )
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn an_opener_reports_only_the_prompt_that_opened_its_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let openers = include_str!("tests/fixtures/openers/openers.jsonl")
        .lines()
        .map(json_value);
    for opener in openers {
        let transcript = match opener["case"].as_str().unwrap() {
            "background" => include_str!("tests/fixtures/openers/background.jsonl"),
            "drain" => include_str!("tests/fixtures/openers/drain.jsonl"),
            "subagent" => include_str!("tests/fixtures/openers/subagent.jsonl"),
            _ => continue,
        };
        let payload = &opener["payload"];
        let bound = payload["initialNumSteps"].as_u64().unwrap();
        let continuation = matches!(
            (opener["case"].as_str().unwrap(), bound),
            ("background", 8) | ("subagent", 4)
        );
        let at_hook = transcript
            .lines()
            .filter(|line| json_value(line)["step_index"].as_u64().unwrap() < bound)
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        for contents in [at_hook.as_str(), transcript] {
            let id = payload["conversationId"].as_str().unwrap();
            let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", contents);
            let payload = with(payload, [("transcriptPath", json!(path))]);
            let fields = decode_lifecycle_fields("PreInvocation", &payload, |path, id, read| {
                session::read_prompt_under(dir.path(), path, id, read)
            });
            assert_eq!(fields.agent_id.as_deref(), Some(id));
            if continuation {
                assert!(
                    fields.lifecycle.is_none(),
                    "{opener}: {:?}",
                    fields.lifecycle
                );
                continue;
            }
            let started = fields.lifecycle.expect("a prompt opened the invocation");
            assert_eq!(
                started.signal,
                LifecycleSignal::TurnStarted { turn_id: None }
            );
            assert_eq!(
                started.prompt.as_deref(),
                payload["lastUserInput"].as_str(),
                "{opener}"
            );
            assert!(!started.is_state_snapshot());
        }
    }
    let unanswered = [
        user_record(0, AT_09, "an interrupted prompt"),
        user_record(1, AT_10, "the next prompt"),
    ]
    .join("\n");
    let opened = |contents: &str, bound: u64| {
        let path =
            write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", contents);
        let payload = with(
            &hook_payload(),
            [
                ("transcriptPath", json!(path)),
                ("invocationNum", json!(0)),
                ("initialNumSteps", json!(bound)),
            ],
        );
        decode_lifecycle_fields("PreInvocation", &payload, |path, id, read| {
            session::read_prompt_under(dir.path(), path, id, read)
        })
        .lifecycle
        .map(|started| started.prompt.map(|prompt| prompt.to_string()))
    };
    assert_eq!(
        opened(&unanswered, 2),
        Some(Some("the next prompt".to_owned()))
    );

    let filler = |steps: std::ops::Range<u64>| {
        steps
            .map(|step| {
                let content = "x".repeat(1024);
                format!(
                    "{}\n",
                    record(step, "MODEL", "GENERIC", "DONE", AT_11, &content)
                )
            })
            .collect::<String>()
    };
    let background = include_str!("tests/fixtures/openers/background.jsonl");
    assert_eq!(
        opened(&format!("{background}{}", filler(10..90)), 8),
        None,
        "a continuation applied after agy wrote past the tail"
    );
    let fresh = format!(
        "{}\n{}",
        user_record(0, AT_09, "a fresh prompt"),
        filler(1..81)
    );
    assert_eq!(
        opened(&fresh, 1),
        Some(Some("a fresh prompt".to_owned())),
        "a fresh prompt applied after agy wrote past the tail"
    );
    assert_eq!(
        opened(&fresh, 81),
        Some(Some("a fresh prompt".to_owned())),
        "the tail starts inside the interval, after its prompt"
    );
    let compacted = [
        user_record(0, AT_09, "run it in the background"),
        planner_record(1, AT_09, None),
        user_record(2, AT_10, "/compact"),
        record(3, "SYSTEM", "CHECKPOINT", "DONE", AT_10, "summary").to_string(),
    ]
    .join("\n");
    assert_eq!(opened(&compacted, 4), None, "a /compact opens nothing");
}
#[test]
fn an_opener_that_cannot_read_its_evidence_still_starts_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let opener = |case: &str, bound: u64| {
        include_str!("tests/fixtures/openers/openers.jsonl")
            .lines()
            .map(json_value)
            .find(|opener| opener["case"] == case && opener["payload"]["initialNumSteps"] == bound)
            .unwrap()["payload"]
            .clone()
    };
    let decode = |payload: &Value| {
        decode_lifecycle_fields("PreInvocation", payload, |path, id, read| {
            session::read_prompt_under(dir.path(), path, id, read)
        })
        .lifecycle
        .map(|started| {
            (
                started.signal,
                started.prompt.map(|prompt| prompt.to_string()),
            )
        })
    };
    let started = |prompt: Option<&str>| {
        Some((
            LifecycleSignal::TurnStarted { turn_id: None },
            prompt.map(ToOwned::to_owned),
        ))
    };
    let background = include_str!("tests/fixtures/openers/background.jsonl");
    let continuation = opener("background", 8);
    let id = continuation["conversationId"].as_str().unwrap();
    let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", background);
    let continuation = with(&continuation, [("transcriptPath", json!(path))]);

    let mut unbounded = continuation.clone();
    unbounded.as_object_mut().unwrap().remove("initialNumSteps");
    assert_eq!(
        decode(&unbounded),
        started(Some(
            "After the first command finishes, launch the second command in the background and reply STARTED without waiting."
        )),
        "with no bound the opener reads the newest prompt"
    );
    let short = background.lines().take(7).collect::<Vec<_>>().join("\n");
    write_transcript_named(dir.path(), id, "transcript_full.jsonl", &short);
    assert_eq!(
        decode(&continuation),
        started(None),
        "the row below the bound is not on disk"
    );
    let missing = with(
        &continuation,
        [("transcriptPath", json!(dir.path().join("missing.jsonl")))],
    );
    assert_eq!(decode(&missing), started(None));
    let child = opener("subagent-child", 0);
    let child_id = child["conversationId"].as_str().unwrap();
    let child_path = dir
        .path()
        .join("brain")
        .join(child_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    assert_eq!(
        decode(&with(&child, [("transcriptPath", json!(child_path))])),
        started(None)
    );
}
#[test]
fn parked_turn_compaction_capture_decodes_every_hook_by_its_opener_and_stop_reason() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = include_str!("tests/fixtures/compaction/parked-transcript.jsonl");
    let lines: Vec<&str> = transcript.lines().collect();
    let payloads: Vec<Value> = include_str!("tests/fixtures/compaction/parked-payloads.jsonl")
        .lines()
        .map(json_value)
        .collect();
    let env = BTreeMap::from([(
        "RIMZ_ANTIGRAVITY_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let decode_sequence = |full_transcript: bool| {
        let mut decoded_rows = Vec::new();
        for row in &payloads {
            let payload = &row["payload"];
            let event = catalog_event_for_capture(row["event"].as_str().unwrap(), payload);
            let id = payload["conversationId"].as_str().unwrap();
            let content = if full_transcript {
                transcript.to_owned()
            } else {
                let count = row
                    .get("steps")
                    .and_then(Value::as_u64)
                    .map_or(lines.len(), |n| n as usize);
                format!("{}\n", lines[..count].join("\n"))
            };
            let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", &content);
            let payload = with(payload, [("transcriptPath", json!(path))]);
            let output = AntigravityAdapter
                .decode_hook(event, &payload, &env)
                .unwrap();
            assert_eq!(
                output.event_agent_id().map(AgentSessionId::as_str),
                Some(id)
            );
            decoded_rows.push((
                output.lifecycle().map(|obs| obs.signal.clone()),
                output
                    .lifecycle()
                    .and_then(|obs| obs.prompt.as_deref().map(ToOwned::to_owned)),
                output.final_message().map(ToOwned::to_owned),
            ));
        }
        decoded_rows
    };
    let expected = vec![
        (
            Some(LifecycleSignal::TurnStarted { turn_id: None }),
            Some(
                "Call run_command with CommandLine \"sleep 150 && echo SLEPT\" and WaitMsBeforeAsync 500. Do not poll or wait for the command; immediately reply STARTED and end the turn. If later woken by the background result, reply only SLEPT with no tools."
                    .to_owned(),
            ),
            None,
        ),
        (None, None, None),
        (None, None, None),
        (None, None, None),
        (
            Some(LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                turn_id: None,
            }),
            None,
            Some("STARTED".to_owned()),
        ),
        (Some(LifecycleSignal::Compacting), None, None),
        (
            Some(LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            }),
            None,
            None,
        ),
        (
            Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("run_command".to_owned()),
                native_key: Some("e1457049-618d-4846-83b5-0331adc6ddc5:step:2".to_owned()),
                turn_id: None,
            }),
            None,
            None,
        ),
        (None, None, None),
        (None, None, None),
        (
            Some(LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            }),
            None,
            Some("SLEPT".to_owned()),
        ),
    ];
    assert_eq!(
        decode_sequence(false),
        expected,
        "at-hook transcript snapshots"
    );
    let late = decode_sequence(true);
    let late_signals: Vec<_> = late.iter().map(|(signal, _, _)| signal.clone()).collect();
    let expected_signals: Vec<_> = expected
        .iter()
        .map(|(signal, _, _)| signal.clone())
        .collect();
    assert_eq!(
        late_signals, expected_signals,
        "late apply against final transcript"
    );
}
#[test]
fn queued_midturn_compact_opener_decodes_to_compacting() {
    let dir = tempfile::tempdir().unwrap();
    let opener = json_value(include_str!(
        "tests/fixtures/compaction/midturn-enter-opener.json"
    ));
    let payload = &opener["payload"];
    let id = payload["conversationId"].as_str().unwrap();
    let path = write_transcript_named(
        dir.path(),
        id,
        "transcript_full.jsonl",
        include_str!("tests/fixtures/compaction/midturn-enter-transcript.jsonl"),
    );
    let payload = with(payload, [("transcriptPath", json!(path))]);
    let fields = decode_lifecycle_fields("PreInvocation", &payload, |path, id, read| {
        session::read_prompt_under(dir.path(), path, id, read)
    });
    let obs = fields.lifecycle.expect("queued /compact opens compaction");
    assert_eq!(obs.signal, LifecycleSignal::Compacting);
    assert!(obs.prompt.is_none());
    let mut without_last = payload.clone();
    without_last
        .as_object_mut()
        .unwrap()
        .remove("lastUserInput");
    let from_transcript =
        decode_lifecycle_fields("PreInvocation", &without_last, |path, id, read| {
            session::read_prompt_under(dir.path(), path, id, read)
        })
        .lifecycle
        .expect("step initialNumSteps - 1 being /compact opens compaction");
    assert_eq!(from_transcript.signal, LifecycleSignal::Compacting);
    assert!(from_transcript.prompt.is_none());
}
#[test]
fn opener_with_unread_evidence_or_missing_bound_falls_back_to_last_user_input() {
    let dir = tempfile::tempdir().unwrap();
    let decode = |payload: &Value| {
        decode_lifecycle_fields("PreInvocation", payload, |path, id, read| {
            session::read_prompt_under(dir.path(), path, id, read)
        })
        .lifecycle
        .map(|obs| (obs.signal, obs.prompt.map(|p| p.to_string())))
    };
    let missing_path = dir.path().join("missing.jsonl");
    let compact_unbounded = with(
        &hook_payload(),
        [
            ("invocationNum", json!(0)),
            ("lastUserInput", json!("/compact")),
            ("transcriptPath", json!(missing_path)),
        ],
    );
    assert_eq!(
        decode(&compact_unbounded),
        Some((LifecycleSignal::Compacting, None)),
        "missing initialNumSteps falls back to lastUserInput"
    );
    let compact_unread = with(&compact_unbounded, [("initialNumSteps", json!(5))]);
    assert_eq!(
        decode(&compact_unread),
        Some((LifecycleSignal::Compacting, None)),
        "Unread transcript falls back to lastUserInput"
    );
    let prompt_unread = with(
        &hook_payload(),
        [
            ("invocationNum", json!(0)),
            ("initialNumSteps", json!(5)),
            ("lastUserInput", json!("hello")),
            ("transcriptPath", json!(missing_path)),
        ],
    );
    assert_eq!(
        decode(&prompt_unread),
        Some((LifecycleSignal::TurnStarted { turn_id: None }, None)),
        "Unread non-compact opener falls back to TurnStarted"
    );
    let big_checkpoint = format!(
        "{}\n{}\n{}\n",
        user_record(0, AT_09, "initial"),
        user_record(1, AT_10, "/compact"),
        record(
            2,
            "SYSTEM",
            "CHECKPOINT",
            "DONE",
            AT_10,
            &"s".repeat(70_000)
        ),
    );
    let checkpoint_path = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &big_checkpoint,
    );
    let continuation = with(
        &hook_payload(),
        [
            ("invocationNum", json!(0)),
            ("initialNumSteps", json!(3)),
            ("lastUserInput", json!("/compact")),
            ("transcriptPath", json!(checkpoint_path)),
        ],
    );
    assert_eq!(
        decode(&continuation),
        None,
        "a CHECKPOINT row at initialNumSteps - 1 classifies a continuation as routing only"
    );
}
#[test]
fn steered_altm_compact_capture_decodes_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = include_str!("tests/fixtures/compaction/midturn-altm-transcript.jsonl");
    let payloads: Vec<Value> =
        include_str!("tests/fixtures/compaction/midturn-altm-payloads.jsonl")
            .lines()
            .map(json_value)
            .collect();
    let env = BTreeMap::from([(
        "RIMZ_ANTIGRAVITY_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let mut signals = Vec::new();
    for row in &payloads {
        let event = match row["event"].as_str().unwrap() {
            "PostToolUse" => "PostToolUse:mutating",
            other => other,
        };
        let payload = &row["payload"];
        let id = payload["conversationId"].as_str().unwrap();
        let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", transcript);
        let payload = with(payload, [("transcriptPath", json!(path))]);
        let output = AntigravityAdapter
            .decode_hook(event, &payload, &env)
            .unwrap();
        signals.push(output.lifecycle().map(|obs| obs.signal.clone()));
    }
    assert_eq!(
        signals,
        vec![
            Some(LifecycleSignal::TurnStarted { turn_id: None }),
            Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("run_command".to_owned()),
                native_key: Some("b1930ca1-dff5-4c8e-b396-69b6a9410e17:step:11".to_owned()),
                turn_id: None,
            }),
            None,
            None,
            Some(LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: false,
                echo: false,
            }),
            Some(LifecycleSignal::TurnStarted { turn_id: None }),
            None,
            Some(LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            }),
        ]
    );
}

#[test]
fn steered_compact_continue_captures_decode_to_in_turn_close_with_stripped_prompt() {
    let cases = [
        (
            "case-b",
            include_str!("tests/fixtures/compaction/steered-continue-transcript.jsonl"),
            include_str!("tests/fixtures/compaction/steered-continue-payloads.jsonl"),
        ),
        (
            "case-d2",
            include_str!("tests/fixtures/compaction/steered-rimz-continue-transcript.jsonl"),
            include_str!("tests/fixtures/compaction/steered-rimz-continue-payloads.jsonl"),
        ),
        (
            "case-c2-with-system-message",
            include_str!("tests/fixtures/compaction/steered-bg-continue-transcript.jsonl"),
            include_str!("tests/fixtures/compaction/steered-bg-continue-payloads.jsonl"),
        ),
    ];
    for (label, transcript, raw_payloads) in cases {
        let dir = tempfile::tempdir().unwrap();
        let payloads: Vec<Value> = raw_payloads.lines().map(json_value).collect();
        let env = BTreeMap::from([(
            "RIMZ_ANTIGRAVITY_HOME".to_owned(),
            dir.path().to_string_lossy().into_owned(),
        )]);
        let mut closes = Vec::new();
        for row in &payloads {
            let native = row["event"].as_str().unwrap();
            let payload = &row["payload"];
            let event = catalog_event_for_capture(native, payload);
            let id = payload["conversationId"].as_str().unwrap();
            let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", transcript);
            let payload = with(payload, [("transcriptPath", json!(path))]);
            let output = AntigravityAdapter
                .decode_hook(event, &payload, &env)
                .unwrap();
            if let Some(obs) = output.lifecycle()
                && matches!(obs.signal, LifecycleSignal::CompactionEnded { .. })
            {
                closes.push((
                    obs.signal.clone(),
                    obs.prompt.as_deref().map(str::to_owned),
                    obs.is_state_snapshot(),
                ));
            }
        }
        assert_eq!(
            closes,
            vec![(
                LifecycleSignal::CompactionEnded {
                    auto: Some(true),
                    failed: false,
                    echo: false,
                },
                Some("continue".to_owned()),
                false,
            )],
            "{label}"
        );
        let user_texts: Vec<_> = session::messages(transcript)
            .into_iter()
            .filter(|msg| msg.role == TranscriptRole::User)
            .map(|msg| msg.text)
            .collect();
        assert!(
            user_texts.iter().any(|text| text == "continue"),
            "{label}: history should strip /compact prefix: {user_texts:?}"
        );
        assert!(
            user_texts.iter().all(|text| !text.starts_with("/compact")),
            "{label}: history must not keep /compact prefix: {user_texts:?}"
        );
    }
}

#[test]
fn turn_end_compact_continue_capture_decodes_to_turn_started_then_close_then_turn_ended() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = include_str!("tests/fixtures/compaction/turnend-continue-transcript.jsonl");
    let payloads: Vec<Value> =
        include_str!("tests/fixtures/compaction/turnend-continue-payloads.jsonl")
            .lines()
            .map(json_value)
            .collect();
    let env = BTreeMap::from([(
        "RIMZ_ANTIGRAVITY_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let tail_events: Vec<_> = payloads[payloads.len() - 3..]
        .iter()
        .map(|row| {
            let native = row["event"].as_str().unwrap();
            let payload = &row["payload"];
            let event = catalog_event_for_capture(native, payload);
            let id = payload["conversationId"].as_str().unwrap();
            let path = write_transcript_named(dir.path(), id, "transcript_full.jsonl", transcript);
            let payload = with(payload, [("transcriptPath", json!(path))]);
            let output = AntigravityAdapter
                .decode_hook(event, &payload, &env)
                .unwrap();
            output.lifecycle().map(|obs| {
                (
                    obs.signal.clone(),
                    obs.prompt.as_deref().map(str::to_owned),
                    obs.is_state_snapshot(),
                )
            })
        })
        .collect();
    assert_eq!(
        tail_events,
        vec![
            Some((
                LifecycleSignal::TurnStarted { turn_id: None },
                Some("continue".to_owned()),
                false,
            )),
            Some((
                LifecycleSignal::CompactionEnded {
                    auto: Some(true),
                    failed: false,
                    echo: false,
                },
                None,
                false,
            )),
            Some((
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
                None,
                false,
            )),
        ]
    );
}

#[test]
fn post_invocation_checkpoint_falls_back_to_whole_file_past_large_tool_output() {
    let dir = tempfile::tempdir().unwrap();
    let big_output = "x".repeat(80 * 1024);
    let transcript = [
        json!({
            "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": "2026-11-24T22:10:00Z",
            "content": "<USER_REQUEST>\nstart\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 1, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": "2026-11-24T22:10:14Z",
            "content": "<USER_REQUEST>\n/compact continue\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 2, "source": "SYSTEM", "type": "CHECKPOINT",
            "status": "DONE", "created_at": "2026-11-24T22:10:19Z",
            "content": "# Resuming from a compaction"
        }),
        json!({
            "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "status": "DONE", "created_at": "2026-11-24T22:10:27Z",
            "content": ""
        }),
        json!({
            "step_index": 4, "source": "MODEL", "type": "GENERIC",
            "status": "DONE", "created_at": "2026-11-24T22:10:29Z",
            "content": big_output
        }),
    ]
    .into_iter()
    .map(|row| row.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let path = write_transcript_named(dir.path(), SESSION_ID, "transcript_full.jsonl", &transcript);
    let env = BTreeMap::from([(
        "RIMZ_ANTIGRAVITY_HOME".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    let payload = json!({
        "conversationId": SESSION_ID,
        "workspacePaths": ["/workspace/project"],
        "transcriptPath": path,
        "invocationNum": 1,
        "initialNumSteps": 1,
        "lastUserInput": "/compact continue"
    });
    let output = AntigravityAdapter
        .decode_hook("PostInvocation", &payload, &env)
        .unwrap();
    let obs = output.lifecycle().expect("close observation");
    assert_eq!(
        obs.signal,
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        }
    );
    assert_eq!(obs.prompt.as_deref(), Some("continue"));
    assert!(!obs.is_state_snapshot());
}
#[cfg(unix)]
#[test]
fn discovery_rejects_symlinked_conversation_directories() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let escaped = tempfile::tempdir().unwrap();
    let transcript = escaped
        .path()
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        include_str!("tests/fixtures/transcript_full.jsonl"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("brain")).unwrap();
    symlink(escaped.path(), dir.path().join("brain").join(SESSION_ID)).unwrap();
    assert!(session::discover_under(dir.path(), Path::new("/workspace/project")).is_empty());
}
#[test]
fn allowed_tools_translate_row_by_row_and_leave_the_rest_out() {
    let rows = [
        ("Bash", Some("command(*)")),
        ("Bash(*)", Some("command(*)")),
        ("Bash(git status)", Some("command(git status)")),
        ("Bash(git status:*)", Some("command(git status)")),
        ("Bash(git *)", Some("command(git)")),
        ("Bash(git * --force)", None),
        ("Bash(git*)", None),
        ("Read", Some("read_file(*)")),
        ("Edit", Some("write_file(*)")),
        ("Write", Some("write_file(*)")),
        ("Read(//etc/hosts)", Some("read_file(/etc/hosts)")),
        ("Read(/docs/**)", Some("read_file(docs)")),
        ("Read(./src)", Some("read_file(src)")),
        ("Edit(src/lib.rs)", Some("write_file(src/lib.rs)")),
        ("Write(//tmp/out/**)", Some("write_file(/tmp/out)")),
        ("Read(/**)", None),
        ("Read(~/notes)", None),
        ("Read(src/*.rs)", None),
        ("Read(src/**/mod.rs)", None),
        ("Edit(file?.md)", None),
        ("Read(docs/[ab])", None),
        ("Read({a,b})", None),
        ("WebFetch", Some("read_url(*)")),
        (
            "WebFetch(domain:example.com)",
            Some("read_url(example.com)"),
        ),
        ("WebFetch(https://example.com)", None),
        ("WebFetch(domain:*)", Some("read_url(*)")),
        ("WebFetch(domain:https://example.com)", None),
        ("WebFetch(domain:*.example.com)", None),
        ("WebFetch(domain:example.com/docs)", None),
        ("WebFetch(domain:example.com:8080)", None),
        ("WebFetch(domain:a b)", None),
        ("Bash(regex:^git)", None),
        ("Bash(regex:rm *)", None),
        ("Bash(echo (a))", None),
        ("Write(.//var/opt/reports/**)", None),
        ("Read(///x)", None),
        ("Read(//)", None),
        ("Read(src/(a))", None),
        (
            "mcp__github__create_issue",
            Some("mcp(github/create_issue)"),
        ),
        ("mcp__github", Some("mcp(github/*)")),
        ("mcp__github__*", Some("mcp(github/*)")),
        (
            "mcp__rimz__agents_list",
            Some("mcp(rimz_tools/agents_list)"),
        ),
        ("mcp__rimz", Some("mcp(rimz_tools/*)")),
        ("mcp__github__create_*", None),
        ("mcp__*", None),
        ("Glob", None),
        ("Grep", None),
        ("Agent", None),
        ("Skill(commit)", None),
        ("WebSearch", None),
        ("Bogus", None),
        ("Bash*", None),
    ];
    let actual: Vec<_> = rows
        .iter()
        .map(|(rule, _)| (*rule, permissions::translate(&rule.parse().unwrap())))
        .collect();
    let expected: Vec<_> = rows
        .iter()
        .map(|(rule, translated)| (*rule, translated.map(ToOwned::to_owned)))
        .collect();
    assert_eq!(actual, expected);
}

fn agy_settings<'a>(
    paths: (&Path, &Path),
    args: &mut Vec<String>,
    artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    set: impl FnOnce(&mut LaunchSettingsRequest<'a>),
) -> std::result::Result<(), crate::agents::skills::LaunchSettingsErr> {
    let mut request = LaunchSettingsRequest::empty(&EMPTY_ENV);
    set(&mut request);
    AntigravityAdapter.configure_launch_settings(&request, paths, args, artifact)
}

fn agy_args<'a>(args: &mut Vec<String>, set: impl FnOnce(&mut LaunchArgsRequest<'a>)) {
    let mut request = LaunchArgsRequest::empty(Path::new("/workspace/project"), &EMPTY_ENV);
    set(&mut request);
    AntigravityAdapter.configure_launch_args(&request, args);
}

#[test]
fn allowed_tools_merge_into_the_one_settings_document() {
    let root = tempfile::tempdir().unwrap();
    let paths = (root.path(), root.path());
    let rules: Vec<crate::config::ToolRule> =
        ["Bash(git status:*)", "Read", "Glob", "Bash(git status)"]
            .iter()
            .map(|rule| rule.parse().unwrap())
            .collect();
    let settings = |args: &[String]| -> Vec<String> {
        args.windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| pair[1].clone())
            .collect()
    };
    let apply = |allowed_tools, args: &mut Vec<String>, artifact: &mut _| {
        agy_settings(paths, args, artifact, |r| r.allowed_tools = allowed_tools)
    };

    let mut args = vec!["--mode".to_owned(), "plan".to_owned()];
    let mut artifact = None;
    apply(&rules, &mut args, &mut artifact).unwrap();
    assert!(artifact.is_none());
    assert_eq!(args[..2], ["--mode", "plan"]);
    let [inline] = settings(&args).try_into().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&inline).unwrap(),
        json!({
            "queuedMessages": "queue",
            "permissions": {"allow": ["command(git status)", "read_file(*)"]}
        })
    );

    let mut args = vec![
        "--settings".to_owned(),
        r#"{"permissions":{"allow":["command(ls)"]},"enableTerminalSandbox":true}"#.to_owned(),
    ];
    apply(&rules, &mut args, &mut None).unwrap();
    let [inline] = settings(&args).try_into().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&inline).unwrap(),
        json!({
            "queuedMessages": "queue",
            "permissions": {"allow": ["command(ls)", "command(git status)", "read_file(*)"]},
            "enableTerminalSandbox": true
        })
    );

    std::fs::write(
        root.path().join("user.json"),
        r#"{"permissions":{"deny":["command(rm)"]}}"#,
    )
    .unwrap();
    let mut args = vec!["--settings".to_owned(), "user.json".to_owned()];
    let mut artifact = None;
    apply(&rules, &mut args, &mut artifact).unwrap();
    let (path, value, source) = artifact.expect("a file source becomes a private artifact");
    assert_eq!(settings(&args), [path.display().to_string()]);
    assert_eq!(source, root.path().join("user.json"));
    assert_eq!(
        value,
        json!({
            "queuedMessages": "queue",
            "permissions": {
                "deny": ["command(rm)"],
                "allow": ["command(git status)", "read_file(*)"]
            }
        })
    );

    let mut args = vec![
        "--settings".to_owned(),
        "\u{feff}{\"enableTerminalSandbox\":true}".to_owned(),
    ];
    let mut artifact = None;
    apply(&rules, &mut args, &mut artifact).unwrap();
    assert!(artifact.is_none(), "a BOM before the brace is still inline");
    let [inline] = settings(&args).try_into().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&inline).unwrap(),
        json!({
            "queuedMessages": "queue",
            "permissions": {"allow": ["command(git status)", "read_file(*)"]},
            "enableTerminalSandbox": true
        })
    );

    std::fs::write(
        root.path().join("bom.json"),
        "\u{feff}{\"permissions\":{\"deny\":[\"command(rm)\"]}}",
    )
    .unwrap();
    let mut args = vec!["--settings".to_owned(), "bom.json".to_owned()];
    let mut artifact = None;
    apply(&rules, &mut args, &mut artifact).unwrap();
    let (_, value, _) = artifact.expect("a file source becomes a private artifact");
    assert_eq!(value["permissions"]["deny"], json!(["command(rm)"]));

    std::fs::write(root.path().join("list.json"), "[1]").unwrap();
    std::fs::write(root.path().join("bad-bom.json"), "\u{feff}{oops").unwrap();
    for (source, reason) in [
        ("{oops", "invalid JSON"),
        ("\u{feff}{oops", "invalid JSON"),
        ("bad-bom.json", "invalid JSON"),
        ("list.json", "expected a JSON object"),
    ] {
        let mut args = vec!["--settings".to_owned(), source.to_owned()];
        let error = apply(&rules, &mut args, &mut None).unwrap_err().to_string();
        assert!(
            error.starts_with("invalid launch settings at ")
                && error.contains(reason)
                && !error.contains("allowed-tools"),
            "{error}"
        );
    }
    for bad in [
        r#"{"permissions":false}"#,
        r#"{"permissions":{"allow":false}}"#,
    ] {
        let mut args = vec!["--settings".to_owned(), bad.to_owned()];
        let error = apply(&rules, &mut args, &mut None).unwrap_err().to_string();
        assert!(
            error.starts_with("invalid launch settings at ")
                && error.contains("permissions")
                && error
                    .ends_with("; correct that key, or remove the definition's allowed-tools list"),
            "{error}"
        );
    }

    let untranslated: Vec<crate::config::ToolRule> = ["Glob", "Grep"]
        .iter()
        .map(|rule| rule.parse().unwrap())
        .collect();
    let mut args = vec!["--mode".to_owned(), "plan".to_owned()];
    apply(&untranslated, &mut args, &mut None).unwrap();
    assert_eq!(args[..2], ["--mode", "plan"]);
    let [inline] = settings(&args).try_into().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&inline).unwrap(),
        json!({"queuedMessages": "queue"})
    );
}

#[test]
fn routine_rimz_settings_union_idempotence_and_refusal() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    let chain = crate::agents::skills::SkillChain::from_home(root.path());
    std::fs::create_dir_all(provider.join("rimz-a")).unwrap();
    std::fs::write(provider.join("rimz-a/SKILL.md"), "---\nname: rimz-a\n---\n").unwrap();
    let dirs = [root.path().join("tmp"), root.path().join("shared")];
    let run = |args: &mut _, artifact: &mut _| {
        agy_settings((root.path(), root.path()), args, artifact, |r| {
            r.routine_rimz_dirs = Some(&dirs);
            r.skill_home = Some(&provider);
            r.skill_chain = Some(&chain);
        })
    };
    let expected_routine: Vec<Value> = crate::agents::ROUTINE_RIMZ_PREFIXES
        .iter()
        .map(|prefix| json!(format!("command({prefix})")))
        .collect();
    assert!(expected_routine.contains(&json!("command(rimz agents)")));
    assert!(expected_routine.contains(&json!("command(rimz pane list)")));

    for profile in [
        None,
        Some(json!({
            "permissions": {
                "allow": ["command(custom)", "command(rimz agents)"],
                "deny": ["command(rm)"]
            },
            "enableTerminalSandbox": true
        })),
    ] {
        let mut args = profile
            .as_ref()
            .map(|value| vec!["--settings".to_owned(), value.to_string()])
            .unwrap_or_default();
        let mut artifact = None;
        run(&mut args, &mut artifact).unwrap();
        assert_eq!(args.len(), 2);
        assert!(artifact.is_none());
        let value: Value = serde_json::from_str(&args[1]).unwrap();
        let mut expected = Vec::new();
        if profile.is_some() {
            expected.push(json!("command(custom)"));
            expected.push(json!("command(rimz agents)"));
            assert_eq!(value["permissions"]["deny"], json!(["command(rm)"]));
            assert_eq!(value["enableTerminalSandbox"], json!(true));
        }
        for rule in &expected_routine {
            if !expected.contains(rule) {
                expected.push(rule.clone());
            }
        }
        assert_eq!(value["permissions"]["allow"], json!(expected));
        assert!(value["permissions"].get("additionalDirectories").is_none());
        assert!(value.get("sandbox").is_none());
        assert!(value.get("autoMode").is_none());
        let before = args.clone();
        run(&mut args, &mut artifact).unwrap();
        assert_eq!(args, before, "reapplying routine rules is idempotent");
    }

    for (contents, key) in [
        ("{broken", "JSON"),
        ("[]", "object"),
        (r#"{"permissions":false}"#, "permissions"),
        (r#"{"permissions":{"allow":null}}"#, "permissions.allow"),
    ] {
        std::fs::write(root.path().join("profile.json"), contents).unwrap();
        let mut args = vec!["--settings".to_owned(), "profile.json".to_owned()];
        let error = agy_settings((root.path(), root.path()), &mut args, &mut None, |r| {
            r.routine_rimz_dirs = Some(&dirs);
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("profile.json"), "{error}");
        assert!(error.contains(key), "{error}");
        assert!(
            !error.contains("allow-routine-rimz"),
            "room write rules merge into permissions.allow with allow-routine-rimz off: {error}"
        );
    }

    let empty_env = BTreeMap::new();
    let server = |grant: bool| crate::agents::capabilities::McpServer {
        command: PathBuf::from("/bin/rimz"),
        args: vec!["mcp".to_owned(), "serve".to_owned()],
        grant,
        env_names: std::collections::BTreeSet::new(),
    };
    for (grant_server, expected_mcp) in [(Some(true), true), (Some(false), false), (None, false)] {
        let mut args = Vec::new();
        let mut artifact = None;
        let (warnings, unapplied) = AntigravityAdapter
            .mcp_server_args(
                &crate::agents::capabilities::McpLaunch {
                    server: grant_server.map(server),
                    mcps: None,
                    granted: false,
                    login_env: &empty_env,
                    rendered_tools: None,
                    code_mode: None,
                    served: &[],
                    always: &[],
                },
                (root.path(), root.path()),
                &mut args,
                &mut artifact,
            )
            .unwrap();
        assert!(warnings.is_empty() && unapplied.is_empty());
        if expected_mcp {
            assert_eq!(args.len(), 2, "{args:?}");
            let doc: Value = serde_json::from_str(&args[1]).unwrap();
            assert_eq!(
                doc,
                json!({"permissions": {"allow": ["mcp(rimz_tools/*)"]}})
            );
        } else {
            assert!(args.is_empty(), "{args:?}");
        }
    }
}

#[test]
fn sandbox_and_added_dirs_ride_agy_flags_once() {
    use crate::config::Isolation;
    assert!(AntigravityAdapter.has_native_sandbox());
    assert_eq!(AntigravityAdapter.added_dirs(), AddedDirs::Workspace);
    for (isolation, passthrough, expected) in [
        (Isolation::Host, false, &[][..]),
        (Isolation::Scoped, false, &[][..]),
        (Isolation::Sandbox, false, &["--sandbox"][..]),
        (Isolation::Sandbox, true, &["--sandbox"][..]),
        (Isolation::Host, true, &["--sandbox"][..]),
    ] {
        let mut args: Vec<String> = passthrough
            .then(|| "--sandbox".to_owned())
            .into_iter()
            .collect();
        agy_args(&mut args, |r| {
            r.permission_roots = Some(&[]);
            r.isolation = isolation;
        });
        assert_eq!(args, expected, "{isolation:?} passthrough={passthrough}");
    }

    let mut args = vec!["--add-dir".to_owned(), "/a".to_owned()];
    let added = ["/a", "/b", "/c"].map(str::to_owned);
    agy_args(&mut args, |r| r.added_dirs = &added);
    assert_eq!(
        args,
        ["--add-dir", "/a", "--add-dir", "/b", "--add-dir", "/c"]
    );

    for (mode, overridden) in [
        (PermissionMode::Ask, false),
        (PermissionMode::Auto, false),
        (PermissionMode::Plan, false),
        (PermissionMode::Yolo, true),
    ] {
        let argv = AntigravityAdapter.spec().launch.permission_args(mode);
        assert_eq!(
            AntigravityAdapter.native_sandbox_overridden(&argv),
            overridden,
            "{mode:?}"
        );
    }
}
#[test]
fn launch_resume_permissions_and_model_preset_match_agy() {
    let extra = ["--sandbox".to_owned()];
    assert_eq!(
        AntigravityAdapter
            .launch_command(&extra, Some("review"))
            .unwrap(),
        ["agy", "--sandbox", "--prompt-interactive", "review"]
    );
    let resume = AntigravityAdapter
        .spec()
        .launch
        .resume
        .expect("antigravity declares launch.resume");
    assert_eq!(resume.before_id, ["agy", "--conversation"]);
    assert!(resume.after_id.is_empty());
    assert!(AntigravityAdapter.supports_resume());
    assert_eq!(
        AntigravityAdapter
            .resume_command(SESSION_ID, Path::new("/workspace/project"))
            .unwrap(),
        ["agy", "--conversation", SESSION_ID]
    );
    for (mode, expected) in [
        (
            PermissionMode::Ask,
            &["--settings", r#"{"agentMode":""}"#][..],
        ),
        (PermissionMode::Auto, &["--mode", "auto"][..]),
        (PermissionMode::Plan, &["--mode", "plan"][..]),
        (
            PermissionMode::Yolo,
            &["--dangerously-skip-permissions"][..],
        ),
    ] {
        assert_eq!(
            AntigravityAdapter.spec().launch.permission_args(mode),
            expected
        );
    }
    for (command, expected) in [
        (
            "agy --conversation 11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "/home/user/.local/bin/agy --conversation=11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        ("agy --continue", None),
        ("agy -c", None),
        ("agy --conversation=", None),
        ("agy --conversation --mode plan", None),
        ("agy", None),
        (
            "echo agy --conversation 11111111-1111-4111-8111-111111111111",
            None,
        ),
    ] {
        let resumed = AntigravityAdapter.resumed_session_id_from_cmdline(command);
        assert_eq!(resumed.as_deref(), expected);
    }
}

#[test]
fn resumed_session_id_parses_agy_1_5_29_resume_aliases() {
    for (command, expected) in [
        (
            "agy --conversation 11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "/home/user/.local/bin/agy --conversation=11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "agy --resume 11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "/home/user/.local/bin/agy --resume=11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "agy -r 11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "/home/user/.local/bin/agy -r=11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "agy --mode plan -r 11111111-1111-4111-8111-111111111111",
            Some(SESSION_ID),
        ),
        (
            "agy --conversation 11111111-1111-4111-8111-111111111111 --prompt-interactive hi",
            Some(SESSION_ID),
        ),
        (
            "agy -r 11111111-1111-4111-8111-111111111111 -i hi",
            Some(SESSION_ID),
        ),
        (
            "agy --resume=11111111-1111-4111-8111-111111111111 -p=hi",
            Some(SESSION_ID),
        ),
        ("agy --prompt-interactive cp -r old new", None),
        ("agy --prompt-interactive=cp -r old new", None),
        ("agy -i clean up with rm -r build", None),
        ("agy -i=clean up with rm -r build", None),
        ("agy -p grep -r foo", None),
        ("agy -p=grep -r foo", None),
        ("agy --print grep --resume foo", None),
        ("agy --print=grep --resume foo", None),
        (
            "agy --prompt check --conversation 11111111-1111-4111-8111-111111111111",
            None,
        ),
        (
            "agy --prompt=check --conversation 11111111-1111-4111-8111-111111111111",
            None,
        ),
        ("agy -r", None),
        ("agy -r=", None),
        ("agy -r --mode plan", None),
        ("agy --resume", None),
        ("agy --resume=", None),
        ("agy --resume --mode plan", None),
        ("agy -r11111111-1111-4111-8111-111111111111", None),
        ("agy -- -r 11111111-1111-4111-8111-111111111111", None),
        (
            "echo agy --resume 11111111-1111-4111-8111-111111111111",
            None,
        ),
    ] {
        let resumed = AntigravityAdapter.resumed_session_id_from_cmdline(command);
        assert_eq!(resumed.as_deref(), expected, "command: {command}");
    }
}
mod usage_probe {
    use super::super::usage::{self, Quota, Read};
    use super::*;
    use crate::agents::account::{AccountProbe, AccountProbeError};
    use crate::agents::context::{AgentAccount, AgentRateLimits, WindowSource};
    use crate::agents::{AccountUsageProbe, AccountUsageSnapshot};
    use jiff::Timestamp;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{Duration, Instant};
    const OBSERVED_AT: &str = "2026-06-15T08:00:00Z";
    const FIVE_HOUR_RESET: &str = "2026-06-15T12:00:00Z";
    const WEEK_RESET: &str = "2026-06-20T08:00:00Z";
    fn observed_at() -> Timestamp {
        OBSERVED_AT.parse().unwrap()
    }
    fn envelope(buckets: Value) -> String {
        json!({"status": "SUCCESS", "num_turns": 0, "command": {"name": "usage", "data": {
            "groups": [{"name": "Gemini", "buckets": buckets}]
        }}})
        .to_string()
    }
    fn usage_buckets() -> Value {
        json!([
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.75, "reset_time": FIVE_HOUR_RESET},
            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.5, "reset_time": WEEK_RESET}
        ])
    }
    fn fold(buckets: Value) -> Quota {
        match usage::classify(Some(0), envelope(buckets).as_bytes(), observed_at()) {
            Read::Usage(quota) => quota,
            other => panic!("expected a usage read, got {other:?}"),
        }
    }
    fn windows(buckets: Value) -> AgentRateLimits {
        match fold(buckets) {
            Quota::Windows(limits) => limits,
            other => panic!("expected windows, got {other:?}"),
        }
    }
    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("agy");
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
    #[test]
    fn every_outcome_maps_both_probe_columns() {
        let found = format!(
            "{:?}",
            AccountProbe::Found(AgentAccount {
                metered: Some(true),
                ..AgentAccount::default()
            })
        );
        let failed = AccountUsageProbe::Failed(Default::default());
        let no_credentials = AccountUsageProbe::NoCredentials(Default::default());
        let usage_found = AccountUsageProbe::Found {
            identity: Default::default(),
            snapshot: AccountUsageSnapshot {
                rate_limits: Some(windows(usage_buckets())),
                plan: None,
                ..Default::default()
            },
        };
        let unknown = json!([{"id": "gemini-month", "window": "monthly", "remaining_fraction": 0.5,
            "reset_time": FIVE_HOUR_RESET}]);
        let auth =
            r#"{"status":"ERROR","error":"Authentication failed or timed out","num_turns":0}"#;
        let offline = r#"{"status":"ERROR","error":"/usage failed: retrieving quota summary"}"#;
        let credits = r#"{"status":"SUCCESS","command":{"name":"credits","data":{}}}"#;
        let api_key = r#"{"conversation_id":"","status":"ERROR","response":"","error":"/usage failed: not available with a Gemini API key; see https://aistudio.google.com/usage for the key's usage","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"finished_reason":"error"}"#;
        let signed_out = r#"{"conversation_id":"","status":"ERROR","response":"","error":"authentication failed or timed out","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"finished_reason":"error"}"#;
        let expired = r#"{"status":"ERROR","error":"Authentication expired. Please log back in."}"#;
        let ambiguous_auth = r#"{"status":"ERROR","error":"authentication required"}"#;
        let api_key_account = format!(
            "{:?}",
            AccountProbe::Found(AgentAccount {
                plan: Some("API key".to_owned()),
                metered: Some(false),
                ..AgentAccount::default()
            })
        );
        let no_data = r#"{"status":"SUCCESS","command":{"name":"usage"}}"#;
        let unavailable = |cause| format!("{:?}", AccountProbe::Unavailable(cause));
        for (case, code, stdout, account, usage) in [
            (
                "windows",
                Some(0),
                envelope(usage_buckets()),
                found.clone(),
                usage_found,
            ),
            (
                "no bucket",
                Some(0),
                envelope(json!([])),
                found.clone(),
                no_credentials.clone(),
            ),
            (
                "no data",
                Some(0),
                no_data.to_owned(),
                found.clone(),
                no_credentials.clone(),
            ),
            (
                "unknown windows",
                Some(0),
                envelope(unknown),
                found.clone(),
                failed.clone(),
            ),
            (
                "logged out",
                Some(1),
                auth.to_owned(),
                format!("{:?}", AccountProbe::LoggedOut),
                no_credentials.clone(),
            ),
            (
                "an API key",
                Some(2),
                api_key.to_owned(),
                api_key_account.clone(),
                no_credentials.clone(),
            ),
            (
                "an API key at another exit",
                Some(0),
                api_key.to_owned(),
                api_key_account,
                no_credentials.clone(),
            ),
            (
                "signed out on 1.5.14",
                Some(1),
                signed_out.to_owned(),
                format!("{:?}", AccountProbe::LoggedOut),
                no_credentials.clone(),
            ),
            (
                "expired sign-in on 1.3.3",
                Some(1),
                expired.to_owned(),
                format!("{:?}", AccountProbe::LoggedOut),
                no_credentials,
            ),
            (
                "ambiguous authentication error",
                Some(1),
                ambiguous_auth.to_owned(),
                unavailable(AccountProbeError::SourceUnavailable),
                failed.clone(),
            ),
            (
                "signed out text at exit 0",
                Some(0),
                signed_out.to_owned(),
                unavailable(AccountProbeError::SourceUnavailable),
                failed.clone(),
            ),
            (
                "signed out text at exit 2",
                Some(2),
                signed_out.to_owned(),
                unavailable(AccountProbeError::SourceUnavailable),
                failed.clone(),
            ),
            (
                "another error at exit 2",
                Some(2),
                offline.to_owned(),
                unavailable(AccountProbeError::SourceUnavailable),
                failed.clone(),
            ),
            (
                "offline",
                Some(1),
                offline.to_owned(),
                unavailable(AccountProbeError::SourceUnavailable),
                failed.clone(),
            ),
            (
                "an error envelope at exit 0",
                Some(0),
                offline.to_owned(),
                unavailable(AccountProbeError::SourceUnavailable),
                failed.clone(),
            ),
            (
                "a numeric bucket id",
                Some(0),
                envelope(json!([{"id": 7, "window": "5h", "remaining_fraction": 0.5,
                    "reset_time": FIVE_HOUR_RESET}])),
                found.clone(),
                failed.clone(),
            ),
            (
                "a string fraction",
                Some(0),
                envelope(
                    json!([{"id": "gemini-5h", "window": "5h", "remaining_fraction": "0.5",
                    "reset_time": FIVE_HOUR_RESET}]),
                ),
                found.clone(),
                failed.clone(),
            ),
            (
                "exit without envelope",
                Some(2),
                String::new(),
                unavailable(AccountProbeError::ExitNonZero(Some(2))),
                failed.clone(),
            ),
            (
                "not the envelope",
                Some(0),
                "Signed in.".to_owned(),
                unavailable(AccountProbeError::UnparseableOutput),
                failed.clone(),
            ),
            (
                "another command",
                Some(0),
                credits.to_owned(),
                unavailable(AccountProbeError::UnparseableOutput),
                failed.clone(),
            ),
        ] {
            let read = usage::classify(code, stdout.as_bytes(), observed_at());
            assert_eq!((case, format!("{:?}", read.account(None))), (case, account));
            assert_eq!((case, read.usage()), (case, usage));
        }
        for cause in [AccountProbeError::TimedOut, AccountProbeError::SpawnFailed] {
            let read = Read::Failed(cause);
            assert_eq!(format!("{:?}", read.account(None)), unavailable(cause));
            assert_eq!(read.usage(), failed);
        }
    }
    #[test]
    fn the_credential_file_names_the_account_at_its_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let read = Read::Usage(Quota::Absent);
        let found = |probe: AccountProbe| match probe {
            AccountProbe::Found(account) => (account.account_id, account.credentials_updated_at_ms),
            other => panic!("expected an account, got {other:?}"),
        };
        assert_eq!(
            found(read.account(Some(dir.path()))),
            (None, None),
            "a keyring install"
        );
        let token = dir.path().join("antigravity-oauth-token");
        std::fs::write(
            &token,
            r#"{"access_token":"secret","id_token_email":" user@example.com "}"#,
        )
        .unwrap();
        assert_eq!(
            found(read.account(Some(dir.path()))),
            (
                Some("user@example.com".to_owned()),
                crate::agents::account::file_mtime_ms(&token)
            )
        );
        let api_key = usage::classify(
            Some(2),
            br#"{"status":"ERROR","error":"/usage failed: not available with a Gemini API key; see https://aistudio.google.com/usage for the key's usage"}"#,
            observed_at(),
        );
        assert_eq!(
            found(api_key.account(Some(dir.path()))),
            (None, None),
            "a key session is not the login the token names"
        );
        std::fs::write(&token, r#"{"id_token_email":""}"#).unwrap();
        assert_eq!(found(read.account(Some(dir.path()))), (None, None));
        let real_token = dir.path().join("outside-token");
        std::fs::write(&real_token, r#"{"id_token_email":"sym@example.com"}"#).unwrap();
        std::fs::remove_file(&token).unwrap();
        std::os::unix::fs::symlink(&real_token, &token).unwrap();
        assert_eq!(
            found(read.account(Some(dir.path()))),
            (
                Some("sym@example.com".to_owned()),
                crate::agents::account::file_mtime_ms(&token)
            ),
            "default unmounted login follows a symlinked dotfile token"
        );
        assert!(matches!(
            Read::LoggedOut.account(Some(dir.path())),
            AccountProbe::LoggedOut
        ));
    }
    #[test]
    fn offline_reads_answer_without_starting_agy() {
        let dir = tempfile::tempdir().unwrap();
        if !crate::agents::credits::oauth_usage_offline() {
            script(dir.path(), "exit 0\n");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "agents::adapters::antigravity::tests::usage_probe::offline_reads_answer_without_starting_agy",
                    "--nocapture",
                ])
                .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
                .env("PATH", dir.path())
                .env("HOME", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let spawns = crate::proc::testkit::spawn_count();
        let read = usage::read(
            Some(dir.path().join("offline-home")),
            &BTreeMap::from([("HOME".to_owned(), "/login/home".to_owned())]),
        );
        assert_eq!(read, Read::Failed(AccountProbeError::SourceUnavailable));
        assert_eq!(crate::proc::testkit::spawn_count(), spawns, "no agy start");
    }
    #[test]
    fn a_missing_binary_could_not_start() {
        let dir = tempfile::tempdir().unwrap();
        for binary in [None, Some(dir.path().join("agy"))] {
            assert_eq!(
                usage::run(binary, None, Duration::from_secs(10)),
                Read::Failed(AccountProbeError::SpawnFailed)
            );
        }
    }
    #[test]
    fn the_child_gets_the_print_argv_a_newline_an_ssh_session_and_the_login_home() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        let reset = (Timestamp::now() + jiff::SignedDuration::from_hours(1)).to_string();
        let answer = envelope(json!([
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.25, "reset_time": reset}
        ]));
        let agy = script(
            out,
            &format!(
                "printf '%s\\n' \"$@\" > '{d}/argv'\ncat > '{d}/stdin'\n\
                 printf '%s' \"$SSH_CONNECTION\" > '{d}/ssh'\nprintf '%s' \"$HOME\" > '{d}/home'\n\
                 printf '%s\\n' '{answer}'\n",
                d = out.display()
            ),
        );
        let read = usage::run(Some(agy), Some("/login/home"), Duration::from_secs(10));
        let Read::Usage(Quota::Windows(limits)) = read else {
            panic!("expected windows, got {read:?}")
        };
        assert_eq!(limits.windows[0].used_percentage, Some(75));
        let file = |name: &str| std::fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(file("argv"), "-p\n/usage\n--output-format\njson\n");
        assert_eq!(file("stdin"), "\n");
        assert_eq!(file("ssh"), usage::SSH_SESSION_VALUE);
        assert_eq!(file("home"), "/login/home");
    }

    #[test]
    fn the_child_serves_no_rimz_tools_whatever_launch_it_runs_in() {
        let command = usage::command("agy".into(), None);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        assert_eq!(removed, ["RIMZ_MCP_CWD", "RIMZ_MCP_SERVE"]);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn the_child_leads_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("session");
        let agy = script(
            dir.path(),
            &format!(
                "echo \"$$ $(cut -d' ' -f6 /proc/$$/stat)\" > '{}'\n",
                out.display()
            ),
        );
        usage::run(Some(agy), None, Duration::from_secs(10));
        let ids = std::fs::read_to_string(&out).unwrap();
        let (pid, session) = ids.trim().split_once(' ').unwrap();
        assert_eq!(session, pid, "pid and session id: {ids}");
    }
    #[test]
    fn the_deadline_kills_and_reaps_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let agy = script(
            dir.path(),
            &format!(
                "sleep 347.913 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        );
        let started = Instant::now();
        let read = usage::run(Some(agy), None, Duration::from_millis(500));
        assert_eq!(read, Read::Failed(AccountProbeError::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let gone_by = Instant::now() + Duration::from_secs(5);
        while crate::proc::process_liveness(pid, None) == crate::proc::ProcessLiveness::Live
            && Instant::now() < gone_by
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            crate::proc::process_liveness(pid, None),
            crate::proc::ProcessLiveness::Dead,
            "sleep {pid} survived the deadline"
        );
    }
    #[test]
    fn one_read_serves_a_provider_home_for_sixty_seconds() {
        let reads = Default::default();
        let start = Instant::now();
        let home = Some(PathBuf::from("/home/a/.gemini/antigravity-cli"));
        let runs = std::cell::Cell::new(0);
        let read = |key: &Option<PathBuf>, state: u8, at: Duration, answer: Read| {
            usage::read_with(&reads, key.clone(), state, start + at, || {
                runs.set(runs.get() + 1);
                answer
            })
        };
        let failed = Read::Failed(AccountProbeError::TimedOut);
        assert_eq!(read(&home, 0, Duration::ZERO, failed.clone()), failed);
        assert_eq!(
            read(&home, 0, Duration::from_secs(59), Read::LoggedOut),
            failed
        );
        assert_eq!(
            read(&None, 0, Duration::from_secs(59), Read::LoggedOut),
            Read::LoggedOut
        );
        assert_eq!(
            read(&home, 0, Duration::from_secs(61), Read::LoggedOut),
            Read::LoggedOut
        );
        assert_eq!(
            runs.get(),
            3,
            "a second home and an expired read each spawn once"
        );

        let revisit = Some(PathBuf::from("/home/revisit/.gemini/antigravity-cli"));
        assert_eq!(
            read(&revisit, 0, Duration::from_secs(70), failed),
            Read::Failed(AccountProbeError::TimedOut)
        );
        assert_eq!(
            read(&revisit, 1, Duration::from_secs(75), Read::ApiKey),
            Read::ApiKey
        );
        assert_eq!(
            read(&revisit, 0, Duration::from_secs(80), Read::LoggedOut),
            Read::LoggedOut
        );
        assert_eq!(runs.get(), 6);
    }
    #[test]
    fn read_with_releases_the_lock_while_a_probe_runs() {
        let reads = std::sync::Arc::new(Default::default());
        let now = Instant::now();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let slow_reads = std::sync::Arc::clone(&reads);
        let slow = std::thread::spawn(move || {
            usage::read_with(&slow_reads, Some(PathBuf::from("/slow")), (), now, || {
                entered_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(2));
                Read::LoggedOut
            })
        });
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("slow probe entered run");
        let (fast_tx, fast_rx) = std::sync::mpsc::channel();
        let fast_reads = std::sync::Arc::clone(&reads);
        let fast = std::thread::spawn(move || {
            let answer =
                usage::read_with(&fast_reads, Some(PathBuf::from("/fast")), (), now, || {
                    Read::ApiKey
                });
            let _ = fast_tx.send(answer);
        });
        let fast_result = fast_rx.recv_timeout(Duration::from_secs(1));
        let _ = release_tx.send(());
        assert_eq!(slow.join().unwrap(), Read::LoggedOut);
        fast.join().unwrap();
        assert_eq!(
            fast_result.expect("unrelated key must not block behind a running probe"),
            Read::ApiKey
        );

        let same_key = Some(PathBuf::from("/same"));
        let (old_entered_tx, old_entered_rx) = std::sync::mpsc::channel();
        let (old_release_tx, old_release_rx) = std::sync::mpsc::channel();
        let old_reads = std::sync::Arc::clone(&reads);
        let old_key = same_key.clone();
        let older = std::thread::spawn(move || {
            usage::read_with(&old_reads, old_key, (), now, || {
                old_entered_tx.send(()).unwrap();
                let _ = old_release_rx.recv_timeout(Duration::from_secs(2));
                Read::Failed(AccountProbeError::TimedOut)
            })
        });
        old_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("older probe entered run");
        let newer = now + Duration::from_secs(1);
        assert_eq!(
            usage::read_with(&reads, same_key.clone(), (), newer, || Read::LoggedOut),
            Read::LoggedOut
        );
        let _ = old_release_tx.send(());
        assert_eq!(
            older.join().unwrap(),
            Read::Failed(AccountProbeError::TimedOut)
        );
        assert_eq!(
            usage::read_with(&reads, same_key, (), newer + Duration::from_secs(1), || {
                panic!("cached newer verdict must serve without re-running")
            }),
            Read::LoggedOut
        );
    }
    #[test]
    fn only_gemini_buckets_count_and_third_party_ones_cannot_fail_the_read() {
        let limits = windows(json!([
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.8, "reset_time": FIVE_HOUR_RESET},
            {"id": "3p-5h", "window": "5h", "remaining_fraction": 0, "reset_time": "2026-06-15T11:00:00Z"},
            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.4, "reset_time": WEEK_RESET},
            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": "malformed"}
        ]));
        let summary: Vec<_> = limits
            .windows
            .iter()
            .map(|window| {
                (
                    window.duration_mins,
                    window.used_percentage,
                    window.resets_at,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (Some(300), Some(20), Some(FIVE_HOUR_RESET.parse().unwrap())),
                (Some(10_080), Some(60), Some(WEEK_RESET.parse().unwrap())),
            ]
        );
        assert!(limits.windows.iter().all(|window| {
            window.source == WindowSource::Authoritative
                && !window.lifted
                && window.scope.is_none()
                && window.observed_at == Some(observed_at())
        }));
    }
    #[test]
    fn empty_and_disabled_buckets_keep_their_window_and_exhaustion_reads_full() {
        let limits = windows(json!([
            {"id": "gemini-5h", "window": "5h", "disabled": true, "remaining_fraction": 0.5},
            {"id": "3p-5h", "window": "5h"},
            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.001, "reset_time": WEEK_RESET}
        ]));
        let summary: Vec<_> = limits
            .windows
            .iter()
            .map(|window| (window.used_percentage, window.resets_at))
            .collect();
        assert_eq!(
            summary,
            [(None, None), (Some(99), Some(WEEK_RESET.parse().unwrap()))]
        );
        let exhausted = windows(json!([
            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0, "reset_time": WEEK_RESET}
        ]));
        assert_eq!(exhausted.windows.len(), 1);
        assert_eq!(exhausted.windows[0].used_percentage, Some(100));
    }
    #[test]
    fn bad_fractions_past_resets_ownerless_and_unknown_only_buckets_are_rejected() {
        for bucket in [
            json!({"id": "gemini-5h", "window": "5h", "remaining_fraction": -0.1, "reset_time": FIVE_HOUR_RESET}),
            json!({"id": "gemini-5h", "window": "5h", "remaining_fraction": 1.5, "reset_time": FIVE_HOUR_RESET}),
            json!({"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.5, "reset_time": "invalid"}),
            json!({"id": " ", "window": "5h", "remaining_fraction": 0.5, "reset_time": FIVE_HOUR_RESET}),
        ] {
            let buckets = json!([
                bucket,
                {"id": "3p-5h", "window": "5h", "remaining_fraction": 0.9, "reset_time": FIVE_HOUR_RESET}
            ]);
            assert_eq!(fold(buckets.clone()), Quota::Invalid, "{buckets}");
        }
        let unknown = json!([
            {"id": "legacy-model-quota", "remaining_fraction": 0.5, "reset_time": FIVE_HOUR_RESET},
            {"id": "gemini-month", "window": "monthly", "remaining_fraction": 0.5, "reset_time": FIVE_HOUR_RESET}
        ]);
        assert_eq!(fold(unknown), Quota::Invalid);
        let just_reset = json!([
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.5, "reset_time": OBSERVED_AT}
        ]);
        let limits = windows(just_reset);
        assert_eq!(limits.windows.len(), 1);
        assert_eq!(limits.windows[0].used_percentage, Some(0));
        assert_eq!(limits.windows[0].resets_at, None);
    }
    #[test]
    fn authoritative_just_reset_buckets_read_ready_while_disabled_and_fractionless_stay_unknown() {
        let earlier = "2026-06-15T07:59:00Z";
        let cases = [
            (
                "one just-reset bucket",
                json!([
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.5, "reset_time": OBSERVED_AT}
                ]),
                vec![(Some(300), Some(0), None)],
            ),
            (
                "several past-reset buckets",
                json!([
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.0, "reset_time": earlier},
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.7, "reset_time": OBSERVED_AT}
                ]),
                vec![(Some(300), Some(0), None)],
            ),
            (
                "mixed past-reset and future usable bucket",
                json!([
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.0, "reset_time": earlier},
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.6, "reset_time": FIVE_HOUR_RESET}
                ]),
                vec![(Some(300), Some(40), Some(FIVE_HOUR_RESET.parse().unwrap()))],
            ),
            (
                "mixed past-reset and disabled bucket",
                json!([
                    {"id": "gemini-5h", "window": "5h", "disabled": true, "remaining_fraction": 0.2, "reset_time": FIVE_HOUR_RESET},
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.4, "reset_time": OBSERVED_AT}
                ]),
                vec![(Some(300), Some(0), None)],
            ),
            (
                "disabled bucket only, even with a past reset",
                json!([
                    {"id": "gemini-5h", "window": "5h", "disabled": true, "remaining_fraction": 0.5, "reset_time": earlier}
                ]),
                vec![(Some(300), None, None)],
            ),
            (
                "enabled bucket missing fraction only",
                json!([
                    {"id": "gemini-5h", "window": "5h", "reset_time": earlier}
                ]),
                vec![(Some(300), None, None)],
            ),
        ];
        let results: Vec<_> = cases
            .iter()
            .map(|(name, buckets, _)| {
                let summary: Vec<_> = windows(buckets.clone())
                    .windows
                    .into_iter()
                    .map(|window| {
                        (
                            window.duration_mins,
                            window.used_percentage,
                            window.resets_at,
                        )
                    })
                    .collect();
                (*name, summary)
            })
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|(name, _, want)| (*name, want.clone()))
            .collect();
        assert_eq!(results, expected);
    }
}
fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}
fn json_value(source: &str) -> Value {
    serde_json::from_str(source).unwrap()
}
fn write_transcript(home: &Path, session_id: &str) -> std::path::PathBuf {
    write_transcript_named(
        home,
        session_id,
        "transcript_full.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    )
}
fn mounted_login(home: &Path, account: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        (session::HOME_ENV.to_owned(), account.display().to_string()),
    ])
}

#[test]
fn a_named_login_resolves_its_directory_and_its_hook_path_onto_it() {
    let env = mounted_login(Path::new("/home/me"), Path::new("/accounts/work"));
    assert_eq!(
        AntigravityAdapter.config_home(&env),
        Some(PathBuf::from("/accounts/work"))
    );
    assert_eq!(
        AntigravityAdapter.mounted_home_target(&env),
        Some(PathBuf::from("/home/me/.gemini/antigravity-cli"))
    );
    let inside = json!({
        "transcriptPath": "/home/me/.gemini/antigravity-cli/brain/a/.system_generated/logs/t.jsonl"
    });
    assert_eq!(
        session::payload_on_host(&inside, &env)["transcriptPath"],
        "/accounts/work/brain/a/.system_generated/logs/t.jsonl"
    );
    let elsewhere = json!({"transcriptPath": "/home/me/.gemini/antigravity-cli-2/brain/a"});
    assert_eq!(*session::payload_on_host(&elsewhere, &env), elsewhere);
    let default = BTreeMap::from([("HOME".to_owned(), "/home/me".to_owned())]);
    assert_eq!(*session::payload_on_host(&inside, &default), inside);
    assert_eq!(session::mounted_view(&default), None);
}

fn shared_login(home: &Path, account: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        (
            session::LOGIN_HOME_ENV.to_owned(),
            account.display().to_string(),
        ),
    ])
}

#[test]
fn a_shared_login_resolves_history_hooks_and_settings_to_the_default_directory() {
    let dir = tempfile::tempdir().unwrap();
    let user_home = dir.path().join("user");
    let default_dir = user_home.join(".gemini/antigravity-cli");
    let account_dir = dir.path().join("accounts/work");
    let workspace = dir.path().join("repo");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let env = shared_login(&user_home, &account_dir);
    assert_eq!(
        AntigravityAdapter.config_home(&env),
        Some(default_dir.clone())
    );
    assert_eq!(session::mounted_view(&env), None);
    assert_eq!(session::credential_home(&env), Some(account_dir.clone()));
    assert_eq!(
        install::settings_path(&env).unwrap(),
        default_dir.join("settings.json")
    );

    let inside = json!({
        "transcriptPath": format!("{}/brain/a/.system_generated/logs/t.jsonl", default_dir.display())
    });
    assert_eq!(*session::payload_on_host(&inside, &env), inside);

    let default_tx = write_transcript_named(
        &default_dir,
        SESSION_ID,
        "transcript_full.jsonl",
        include_str!("tests/fixtures/transcript_full.jsonl"),
    );
    let _ = default_tx;
    let discovered = AntigravityAdapter.discover_local_sessions(&[&workspace], &env);
    let default_discovered = AntigravityAdapter.discover_local_sessions(
        &[&workspace],
        &BTreeMap::from([("HOME".to_owned(), user_home.display().to_string())]),
    );
    assert_eq!(discovered.len(), default_discovered.len());

    let Some(crate::agents::FolderTrust::Undecided(gap)) =
        AntigravityAdapter.folder_trust(&workspace, Some(&workspace), &env)
    else {
        panic!("expected undecided folder trust");
    };
    assert_eq!(gap.path, default_dir.join("settings.json"));
    crate::agents::grant_folder_trust(&gap).unwrap();
    assert!(default_dir.join("settings.json").is_file());
    assert!(!account_dir.join("settings.json").exists());

    assert!(
        std::fs::read_dir(&account_dir).unwrap().next().is_none(),
        "shared account dir must not receive RimZ writes"
    );
}

#[test]
fn an_empty_credential_file_is_not_a_credential_and_shared_probe_reads_own_login() {
    let dir = tempfile::tempdir().unwrap();
    let user_home = dir.path().join("user");
    let default_dir = user_home.join(".gemini/antigravity-cli");
    let account_dir = dir.path().join("accounts/work");
    let other_dir = dir.path().join("accounts/other");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();

    std::fs::write(account_dir.join("antigravity-oauth-token"), "").unwrap();
    assert!(!usage::holds_credential(&account_dir));
    let sym_dir = dir.path().join("accounts/sym");
    std::fs::create_dir_all(&sym_dir).unwrap();
    let outside_token = dir.path().join("outside-oauth-token");
    std::fs::write(&outside_token, r#"{"id_token_email":"sym@example.com"}"#).unwrap();
    std::os::unix::fs::symlink(&outside_token, sym_dir.join("antigravity-oauth-token")).unwrap();
    assert!(!usage::holds_credential(&sym_dir));
    assert_eq!(
        usage::own_login(usage::Read::Usage(usage::Quota::Absent), &sym_dir),
        usage::Read::ForeignLogin
    );
    assert_eq!(
        usage::own_login(usage::Read::Usage(usage::Quota::Absent), &account_dir),
        usage::Read::ForeignLogin
    );
    assert_eq!(
        usage::own_login(usage::Read::ApiKey, &account_dir),
        usage::Read::ForeignLogin
    );
    assert_eq!(
        usage::own_login(usage::Read::LoggedOut, &account_dir),
        usage::Read::LoggedOut
    );

    std::fs::write(
        default_dir.join("antigravity-oauth-token"),
        r#"{"id_token_email":"default@example.com"}"#,
    )
    .unwrap();
    std::fs::write(
        account_dir.join("antigravity-oauth-token"),
        r#"{"id_token_email":"work@example.com"}"#,
    )
    .unwrap();
    assert!(usage::holds_credential(&account_dir));
    let work_env = shared_login(&user_home, &account_dir);
    let other_env = shared_login(&user_home, &other_dir);
    let default_env = BTreeMap::from([("HOME".to_owned(), user_home.display().to_string())]);
    assert_eq!(
        session::credential_home(&work_env),
        Some(account_dir.clone())
    );
    assert_eq!(
        session::credential_home(&other_env),
        Some(other_dir.clone())
    );
    assert_eq!(
        session::credential_home(&default_env),
        Some(default_dir.clone())
    );
    let mut both_env = work_env.clone();
    both_env.insert(
        session::HOME_ENV.to_owned(),
        other_dir.display().to_string(),
    );
    assert_eq!(
        session::account_mount(&both_env),
        Some(session::AccountMount::Directory {
            source: other_dir.clone(),
            target: default_dir.clone(),
        })
    );
    assert_eq!(session::credential_home(&both_env), Some(other_dir.clone()));
    assert_eq!(AntigravityAdapter.foreign_login(&work_env), None);
    let crate::agents::account::AccountProbe::Found(account) =
        usage::Read::Usage(usage::Quota::Absent)
            .account(session::credential_home(&work_env).as_deref())
    else {
        panic!("expected AccountProbe::Found");
    };
    assert_eq!(account.account_id.as_deref(), Some("work@example.com"));
}

#[test]
fn a_shared_logins_usage_read_mounts_only_its_login_files_over_agys() {
    let dir = tempfile::tempdir().unwrap();
    let user_home = dir.path().join("user");
    let default_dir = user_home.join(".gemini/antigravity-cli");
    let account_dir = dir.path().join("accounts/work");
    std::fs::create_dir_all(&default_dir).unwrap();
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::write(default_dir.join("antigravity-oauth-token"), "{}").unwrap();
    std::fs::write(account_dir.join("antigravity-oauth-token"), "").unwrap();

    let binds = |account: &Path, target: &Path| -> Vec<String> {
        let command = usage::prepare_login_probe_command(
            account,
            target,
            PathBuf::from("/bin/agy"),
            Some(user_home.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(command.get_program(), "bwrap");
        command
            .get_args()
            .map(|arg| arg.to_str().unwrap().to_owned())
            .collect()
    };

    let args = binds(&account_dir, &default_dir);
    let expected_token_src = account_dir
        .join("antigravity-oauth-token")
        .display()
        .to_string();
    let expected_token_dst = default_dir
        .join("antigravity-oauth-token")
        .display()
        .to_string();
    assert_eq!(
        args[..10],
        [
            "--dev-bind",
            "/",
            "/",
            "--die-with-parent",
            "--new-session",
            "--bind",
            &expected_token_src,
            &expected_token_dst,
            "--",
            "/bin/agy",
        ]
    );

    std::fs::write(account_dir.join("installation_id"), "work-id").unwrap();
    let args = binds(&account_dir, &default_dir);
    assert_eq!(args[8], "--", "{args:?}");

    std::fs::write(default_dir.join("installation_id"), "default-id").unwrap();
    let args = binds(&account_dir, &default_dir);
    let expected_id_src = account_dir.join("installation_id").display().to_string();
    let expected_id_dst = default_dir.join("installation_id").display().to_string();
    assert_eq!(
        args[..13],
        [
            "--dev-bind",
            "/",
            "/",
            "--die-with-parent",
            "--new-session",
            "--bind",
            &expected_token_src,
            &expected_token_dst,
            "--bind",
            &expected_id_src,
            &expected_id_dst,
            "--",
            "/bin/agy",
        ]
    );

    let real_id = dir.path().join("real-id");
    std::fs::write(&real_id, "real-id").unwrap();
    std::fs::remove_file(default_dir.join("installation_id")).unwrap();
    std::os::unix::fs::symlink(&real_id, default_dir.join("installation_id")).unwrap();
    let args = binds(&account_dir, &default_dir);
    assert_eq!(args[8], "--", "{args:?}");
}

#[test]
fn shared_account_with_empty_token_refuses_foreign_login_and_probes_missing_endpoints() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    const CHILD_ENV: &str = "RIMZ_TEST_AGY_SHARED_PROBE_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake_agy = bin.join("agy");
        let body = "#!/bin/sh\n\
            cat >/dev/null\n\
            if [ \"${FAKE_AGY_FORCE_LOGIN:-0}\" = \"1\" ]; then\n\
              printf '%s\\n' '{\"status\":\"SUCCESS\",\"command\":{\"name\":\"usage\",\"data\":{\"groups\":[]}}}'\n\
              exit 0\n\
            fi\n\
            tok=\"$HOME/.gemini/antigravity-cli/antigravity-oauth-token\"\n\
            if [ -s \"$tok\" ]; then\n\
              printf '%s\\n' '{\"status\":\"SUCCESS\",\"command\":{\"name\":\"usage\",\"data\":{\"groups\":[]}}}'\n\
              exit 0\n\
            fi\n\
            printf '%s\\n' '{\"status\":\"ERROR\",\"error\":\"authentication failed or timed out\"}'\n\
            exit 1\n";
        std::fs::write(&fake_agy, body).unwrap();
        std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path_env = match std::env::var("PATH") {
            Ok(path) if !path.is_empty() => format!("{}:{path}", bin.display()),
            _ => format!("{}:/usr/bin:/bin", bin.display()),
        };
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agents::adapters::antigravity::tests::shared_account_with_empty_token_refuses_foreign_login_and_probes_missing_endpoints",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("RIMZ_OAUTH_USAGE_OFFLINE", "0")
            .env("PATH", path_env)
            .env("HOME", dir.path())
            .env("RIMZ_HOME", dir.path().join("rimz"))
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let user_home = dir.path().join("user");
    let default_dir = user_home.join(".gemini/antigravity-cli");
    let default_token = default_dir.join("antigravity-oauth-token");
    std::fs::create_dir_all(&default_dir).unwrap();

    let foreign_dir = dir.path().join("accounts/foreign");
    std::fs::create_dir_all(&foreign_dir).unwrap();
    std::fs::write(foreign_dir.join("antigravity-oauth-token"), "").unwrap();
    let foreign_env = shared_login(&user_home, &foreign_dir);
    #[expect(unsafe_code, reason = "child test process runs single-threaded")]
    unsafe {
        std::env::set_var("FAKE_AGY_FORCE_LOGIN", "1");
    }
    let refusal = AntigravityAdapter
        .foreign_login(&foreign_env)
        .expect("shared account with empty token must refuse when agy reports a login");
    assert!(
        refusal.starts_with("agy found a login outside"),
        "{refusal}"
    );
    assert!(
        !default_token.exists(),
        "read-only probe of logged-out account must leave absent default token absent"
    );
    #[expect(unsafe_code, reason = "child test process runs single-threaded")]
    unsafe {
        std::env::remove_var("FAKE_AGY_FORCE_LOGIN");
    }

    let empty_dir = dir.path().join("accounts/empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    std::fs::write(empty_dir.join("antigravity-oauth-token"), "").unwrap();
    let empty_env = shared_login(&user_home, &empty_dir);
    assert_eq!(AntigravityAdapter.foreign_login(&empty_env), None);
    assert!(matches!(
        AntigravityAdapter.probe_account(&empty_env),
        crate::agents::account::AccountProbe::LoggedOut
    ));
    assert!(
        !default_token.exists(),
        "probing a logged-out shared account must not create default token"
    );

    let missing_dir_1 = dir.path().join("accounts/missing1");
    std::fs::create_dir_all(&missing_dir_1).unwrap();
    let missing_env_1 = shared_login(&user_home, &missing_dir_1);
    assert!(matches!(
        AntigravityAdapter.probe_account(&missing_env_1),
        crate::agents::account::AccountProbe::LoggedOut
    ));
    assert!(matches!(
        AntigravityAdapter.probe_account_usage(&missing_env_1),
        crate::agents::AccountUsageProbe::NoCredentials(_)
    ));
    assert!(!default_token.exists());

    if crate::sandbox::preflight(crate::config::Isolation::Scoped).is_ok() {
        let signed_dir = dir.path().join("accounts/signed");
        std::fs::create_dir_all(&signed_dir).unwrap();
        std::fs::write(
            signed_dir.join("antigravity-oauth-token"),
            r#"{"id_token_email":"signed@example.com"}"#,
        )
        .unwrap();
        let signed_env = shared_login(&user_home, &signed_dir);
        let crate::agents::account::AccountProbe::Found(account) =
            AntigravityAdapter.probe_account(&signed_env)
        else {
            panic!("token-holding shared account must not read as signed out");
        };
        assert_eq!(account.account_id.as_deref(), Some("signed@example.com"));
        let meta = std::fs::symlink_metadata(&default_token).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.len(), 0);
        assert_eq!(
            meta.permissions().mode() & 0o777,
            0o600,
            "default token must be 0600 owner-writable, never bwrap's 0444"
        );

        std::fs::write(
            &default_token,
            r#"{"id_token_email":"default@example.com"}"#,
        )
        .unwrap();
        let missing_dir_2 = dir.path().join("accounts/missing2");
        std::fs::create_dir_all(&missing_dir_2).unwrap();
        let missing_env_2 = shared_login(&user_home, &missing_dir_2);
        assert!(matches!(
            AntigravityAdapter.probe_account(&missing_env_2),
            crate::agents::account::AccountProbe::LoggedOut
        ));
        assert!(matches!(
            AntigravityAdapter.probe_account_usage(&missing_env_2),
            crate::agents::AccountUsageProbe::NoCredentials(_)
        ));
        assert_eq!(
            std::fs::read_to_string(&default_token).unwrap(),
            r#"{"id_token_email":"default@example.com"}"#
        );
        let acct_meta = std::fs::symlink_metadata(missing_dir_2.join("antigravity-oauth-token"))
            .expect("missing account token must be created as an empty 0600 placeholder");
        assert!(acct_meta.is_file());
        assert_eq!(acct_meta.len(), 0);
        assert_eq!(acct_meta.permissions().mode() & 0o777, 0o600);
    }

    std::fs::write(
        &default_token,
        r#"{"id_token_email":"default@example.com"}"#,
    )
    .unwrap();
    let absent_account = dir.path().join("accounts/gone");
    assert!(!absent_account.exists());
    let absent_env = shared_login(&user_home, &absent_account);
    assert!(matches!(
        AntigravityAdapter.probe_account(&absent_env),
        crate::agents::account::AccountProbe::Unavailable(_)
    ));
    assert!(matches!(
        AntigravityAdapter.probe_account_usage(&absent_env),
        crate::agents::AccountUsageProbe::Failed(_)
    ));
    assert!(
        !absent_account.exists(),
        "probing a shared account whose directory is missing must not create it"
    );
    assert_eq!(
        std::fs::read_to_string(&default_token).unwrap(),
        r#"{"id_token_email":"default@example.com"}"#
    );

    std::fs::remove_file(&default_token).unwrap();
    let absent_account_2 = dir.path().join("accounts/gone2");
    let absent_env_2 = shared_login(&user_home, &absent_account_2);
    assert!(matches!(
        AntigravityAdapter.probe_account(&absent_env_2),
        crate::agents::account::AccountProbe::Unavailable(_)
    ));
    assert!(!absent_account_2.exists());
    assert!(!default_token.exists());

    let sym_target = dir.path().join("elsewhere-token");
    std::fs::write(&sym_target, "{}").unwrap();
    let _ = std::fs::remove_file(&default_token);
    symlink(&sym_target, &default_token).unwrap();
    let sym_account = dir.path().join("accounts/sym-check");
    std::fs::create_dir_all(&sym_account).unwrap();
    std::fs::write(sym_account.join("antigravity-oauth-token"), "").unwrap();
    let sym_env = shared_login(&user_home, &sym_account);
    assert!(matches!(
        AntigravityAdapter.probe_account(&sym_env),
        crate::agents::account::AccountProbe::Unavailable(_)
    ));
    assert!(AntigravityAdapter.foreign_login(&sym_env).is_some());
    std::fs::remove_file(&default_token).unwrap();
    assert_eq!(AntigravityAdapter.foreign_login(&sym_env), None);
    assert!(matches!(
        AntigravityAdapter.probe_account(&sym_env),
        crate::agents::account::AccountProbe::LoggedOut
    ));
    symlink(&sym_target, &default_token).unwrap();
    assert!(matches!(
        AntigravityAdapter.probe_account(&sym_env),
        crate::agents::account::AccountProbe::Unavailable(_)
    ));
    assert!(AntigravityAdapter.foreign_login(&sym_env).is_some());
    std::fs::remove_file(&default_token).unwrap();

    let cache_home = dir.path().join("cache-home");
    let cache_dir = cache_home.join(".gemini/antigravity-cli");
    let cache_token = cache_dir.join("antigravity-oauth-token");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cache_env = BTreeMap::from([("HOME".to_owned(), cache_home.display().to_string())]);
    let spawns = crate::proc::testkit::spawn_count();
    assert!(matches!(
        AntigravityAdapter.probe_account(&cache_env),
        crate::agents::account::AccountProbe::LoggedOut
    ));
    assert_eq!(crate::proc::testkit::spawn_count(), spawns + 1);
    std::fs::write(&cache_token, "").unwrap();
    assert!(matches!(
        AntigravityAdapter.probe_account_usage(&cache_env),
        crate::agents::AccountUsageProbe::NoCredentials(_)
    ));
    assert_eq!(
        crate::proc::testkit::spawn_count(),
        spawns + 1,
        "empty placeholder shares the absent-token cache entry"
    );
    std::fs::write(&cache_token, r#"{"id_token_email":"first@example.com"}"#).unwrap();
    let crate::agents::account::AccountProbe::Found(first) =
        AntigravityAdapter.probe_account(&cache_env)
    else {
        panic!("token creation must invalidate cached LoggedOut within 60 s");
    };
    assert_eq!(first.account_id.as_deref(), Some("first@example.com"));
    assert_eq!(crate::proc::testkit::spawn_count(), spawns + 2);
    std::fs::write(
        &cache_token,
        r#"{"id_token_email":"second-longer@example.com"}"#,
    )
    .unwrap();
    let crate::agents::account::AccountProbe::Found(second) =
        AntigravityAdapter.probe_account(&cache_env)
    else {
        panic!("token modification must invalidate cached read within 60 s");
    };
    assert_eq!(
        second.account_id.as_deref(),
        Some("second-longer@example.com")
    );
    assert_eq!(crate::proc::testkit::spawn_count(), spawns + 3);
    std::fs::remove_file(&cache_token).unwrap();
    assert!(matches!(
        AntigravityAdapter.probe_account(&cache_env),
        crate::agents::account::AccountProbe::LoggedOut
    ));
    assert_eq!(
        crate::proc::testkit::spawn_count(),
        spawns + 4,
        "removing token back to absent state must probe fresh rather than reuse old empty entry"
    );
}

#[test]
fn a_named_login_with_no_credential_file_of_its_own_is_foreign() {
    let dir = tempfile::tempdir().unwrap();
    let signed_in = usage::Read::Usage(usage::Quota::Absent);
    assert_eq!(
        usage::own_login(signed_in.clone(), dir.path()),
        usage::Read::ForeignLogin
    );
    assert_eq!(
        usage::own_login(usage::Read::ApiKey, dir.path()),
        usage::Read::ForeignLogin
    );
    assert_eq!(
        usage::own_login(usage::Read::LoggedOut, dir.path()),
        usage::Read::LoggedOut
    );
    std::fs::write(dir.path().join("antigravity-oauth-token"), "{}").unwrap();
    assert_eq!(usage::own_login(signed_in.clone(), dir.path()), signed_in);
}

#[test]
fn only_a_definite_logged_out_read_lets_a_credential_less_account_launch() {
    assert_eq!(usage::Read::LoggedOut.launch_refusal(), None);
    let foreign = usage::Read::ForeignLogin.launch_refusal().unwrap();
    assert!(
        foreign.starts_with("agy found a login outside"),
        "{foreign}"
    );
    let failed = usage::Read::Failed(crate::agents::account::AccountProbeError::SourceUnavailable)
        .launch_refusal()
        .unwrap();
    assert!(failed.starts_with("RimZ could not confirm"), "{failed}");
}

#[test]
fn a_named_logins_usage_read_mounts_its_directory_over_agys() {
    let command = usage::mounted_command(
        Path::new("/accounts/work"),
        Path::new("/home/me/.gemini/antigravity-cli"),
        PathBuf::from("/bin/agy"),
        Some("/home/me"),
    );
    assert_eq!(command.get_program(), "bwrap");
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert_eq!(
        args[..10],
        [
            "--dev-bind",
            "/",
            "/",
            "--die-with-parent",
            "--new-session",
            "--bind",
            "/accounts/work",
            "/home/me/.gemini/antigravity-cli",
            "--",
            "/bin/agy",
        ]
    );
    assert_eq!(args[10], "-p");
}

#[test]
fn a_named_accounts_uninstall_leaves_the_plugin_every_account_runs_on() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    let named = mounted_login(Path::new("/home/me"), Path::new("/accounts/work"));
    managed.uninstall(&named).unwrap();
    assert!(home.plugin.join("plugin.json").exists());
    managed.uninstall(&env()).unwrap();
    assert!(!home.plugin.exists());
}

#[test]
fn a_named_accounts_uninstall_leaves_global_hooks_and_strips_account_settings() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    write_json(
        &home.paths.hooks,
        &json!({"mine": {"Stop": []}, "rimz": legacy_global_rimz_hook()}),
    );
    let global_hooks_before = std::fs::read(&home.paths.hooks).unwrap();

    let account = home._dir.path().join("accounts/work");
    std::fs::create_dir_all(&account).unwrap();
    let account_settings = account.join("settings.json");
    let account_state = account.join("rimz-statusline.json");
    let original_statusline = json!({"type": "command", "command": "acct-statusline"});
    write_json(
        &account_settings,
        &json!({
            "statusLine": rimz_statusline(json!({"stack_with_default": false})),
            "permissions": {"allow": ["mcp(rimz_tools/*)", "command(keep)"]}
        }),
    );
    write_json(&account_state, &json!({"statusLine": original_statusline}));

    let account_managed = install::AntigravityManagedIntegration::at(install::Paths {
        hooks: home.paths.hooks.clone(),
        settings: account_settings.clone(),
        state: account_state.clone(),
    });
    let named = mounted_login(Path::new("/home/me"), &account);
    let report = account_managed.uninstall(&named).unwrap();
    assert!(
        report.removed_events.is_empty(),
        "account-only uninstall must not strip shared global or plugin hooks: {report:?}"
    );
    assert_eq!(
        std::fs::read(&home.paths.hooks).unwrap(),
        global_hooks_before,
        "account-only uninstall must leave shared global hooks.json untouched"
    );
    assert!(
        home.plugin.join("plugin.json").exists(),
        "account-only uninstall must leave the shared plugin untouched"
    );
    assert_eq!(
        read_json(&account_settings),
        json!({
            "statusLine": original_statusline,
            "permissions": {"allow": ["command(keep)"]}
        }),
        "account-only uninstall must restore displaced statusLine before removing state and strip leftover mcp rule"
    );
    assert!(
        !account_state.exists(),
        "account-only uninstall must remove the account statusLine state file"
    );
}

#[test]
fn managed_integration_resolves_hooks_and_plugin_from_login_env() {
    if std::env::var_os("RIMZ_TEST_ANTIGRAVITY_LOGIN_ENV").is_none() {
        let rimz_home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agents::adapters::antigravity::tests::managed_integration_resolves_hooks_and_plugin_from_login_env",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", rimz_home.path())
            .env("RIMZ_TEST_ANTIGRAVITY_LOGIN_ENV", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let process_home = dir.path().join("process-home");
    let login_home = dir.path().join("login-home");
    std::fs::create_dir_all(&process_home).unwrap();
    std::fs::create_dir_all(&login_home).unwrap();
    let process_env = BTreeMap::from([(
        "HOME".to_owned(),
        process_home.to_string_lossy().into_owned(),
    )]);
    let login_env =
        BTreeMap::from([("HOME".to_owned(), login_home.to_string_lossy().into_owned())]);
    let expected_plugin = login_home.join(".gemini/config/plugins/rimz");
    let expected_mcp = expected_plugin.join("mcp_config.json");
    let expected_config = login_home.join(".gemini/config/config.json");

    crate::utils::env::with_frame(process_env, dir.path().to_path_buf(), || {
        let preview = install::MANAGED_INTEGRATION
            .preview(&login_env, Default::default())
            .unwrap();
        assert!(
            preview
                .files
                .iter()
                .all(|file| file.path.starts_with(&login_home)),
            "preview must resolve under login HOME: {:?}",
            preview.files
        );
        assert_eq!(
            install::MANAGED_INTEGRATION
                .shipped_mcp_server(&login_env)
                .unwrap()
                .config,
            expected_mcp
        );

        install::MANAGED_INTEGRATION
            .install(&login_env, Default::default())
            .unwrap();
        assert!(expected_plugin.join("plugin.json").exists());
        assert!(!process_home.join(".gemini").exists());
        assert!(install::MANAGED_INTEGRATION.installed(&login_env));
        assert_eq!(
            install::MANAGED_INTEGRATION
                .shipped_mcp_server(&login_env)
                .unwrap()
                .state,
            crate::agents::ShippedMcpState::Current
        );

        write_json(
            &expected_config,
            &json!({"plugins": {"rimz": {"enabled": false}}}),
        );
        assert!(
            install::MANAGED_INTEGRATION
                .hooks_disabled(&login_env)
                .is_some()
        );

        install::MANAGED_INTEGRATION.uninstall(&login_env).unwrap();
        assert!(!expected_plugin.exists());
        assert!(!process_home.join(".gemini").exists());
    });
}

#[test]
fn standalone_account_settings_ignore_home_and_uninstall_keeps_global_hooks() {
    let home = AgyHome::new();
    let account = home._dir.path().join("accounts/work");
    let default_settings = home._dir.path().join("default/settings.json");
    let account_settings = account.join("settings.json");
    let account_state = account.join("rimz-statusline.json");

    let env_with_override = BTreeMap::from([
        (
            session::HOME_ENV.to_owned(),
            account.to_string_lossy().into_owned(),
        ),
        (
            "RIMZ_ANTIGRAVITY_SETTINGS".to_owned(),
            default_settings.to_string_lossy().into_owned(),
        ),
    ]);
    assert_eq!(
        install::settings_path(&env_with_override).unwrap(),
        account_settings
    );
    let env_only_home = BTreeMap::from([(
        session::HOME_ENV.to_owned(),
        account.to_string_lossy().into_owned(),
    )]);
    assert_eq!(
        install::settings_path(&env_only_home).unwrap(),
        account_settings
    );

    home.integration()
        .install(&BTreeMap::new(), Default::default())
        .unwrap();
    write_json(
        &home.paths.hooks,
        &json!({"rimz": legacy_global_rimz_hook()}),
    );
    let global_hooks_before = std::fs::read(&home.paths.hooks).unwrap();
    let original_statusline = json!({"type": "command", "command": "my-statusline"});
    write_json(
        &account_settings,
        &json!({"statusLine": rimz_statusline(json!({"stack_with_default": false}))}),
    );
    write_json(&account_state, &json!({"statusLine": original_statusline}));

    let uninstall_env = BTreeMap::from([
        (
            session::HOME_ENV.to_owned(),
            account.to_string_lossy().into_owned(),
        ),
        (
            "RIMZ_ANTIGRAVITY_HOOKS".to_owned(),
            home.paths.hooks.to_string_lossy().into_owned(),
        ),
    ]);
    let report = install::MANAGED_INTEGRATION
        .uninstall(&uninstall_env)
        .unwrap();
    assert!(report.removed_events.is_empty());
    assert_eq!(
        std::fs::read(&home.paths.hooks).unwrap(),
        global_hooks_before
    );
    assert!(home.plugin.join("plugin.json").exists());
    assert_eq!(
        read_json(&account_settings),
        json!({"statusLine": original_statusline})
    );
    assert!(!account_state.exists());
}

#[test]
fn shipped_mcp_and_launch_plugin_reject_symlinks() {
    for case in [
        "symlinked mcp_config.json",
        "symlinked plugin.json",
        "symlinked plugin dir",
    ] {
        let home = AgyHome::new();
        let managed = home.integration();
        managed.install(&env(), Default::default()).unwrap();
        let hooks_env = BTreeMap::from([(
            "RIMZ_ANTIGRAVITY_HOOKS".to_owned(),
            home.paths.hooks.to_string_lossy().into_owned(),
        )]);
        assert!(install::launch_plugin_dir(&hooks_env).is_ok(), "{case}");
        match case {
            "symlinked mcp_config.json" => {
                let target = home.plugin.with_file_name("elsewhere-mcp.json");
                std::fs::copy(home.mcp_config(), &target).unwrap();
                std::fs::remove_file(home.mcp_config()).unwrap();
                std::os::unix::fs::symlink(&target, home.mcp_config()).unwrap();
            }
            "symlinked plugin.json" => {
                let target = home.plugin.with_file_name("elsewhere-plugin.json");
                std::fs::copy(home.manifest(), &target).unwrap();
                std::fs::remove_file(home.manifest()).unwrap();
                std::os::unix::fs::symlink(&target, home.manifest()).unwrap();
            }
            "symlinked plugin dir" => {
                let target = home.plugin.with_file_name("elsewhere-plugin-dir");
                std::fs::rename(&home.plugin, &target).unwrap();
                std::os::unix::fs::symlink(&target, &home.plugin).unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(
            managed.shipped_mcp_server(&env()).unwrap().state,
            crate::agents::ShippedMcpState::Drifted,
            "{case}"
        );
        assert!(install::launch_plugin_dir(&hooks_env).is_err(), "{case}");
    }
}

#[test]
fn failed_plugin_or_global_write_rolls_back_install_and_keeps_legacy_hooks() {
    for fail_on in ["mcp_config.json", "hooks.json", "plugin.json"] {
        let home = AgyHome::new();
        if fail_on == "plugin.json" {
            home.integration()
                .install(&env(), Default::default())
                .unwrap();
            std::fs::write(home.plugin_hooks(), r#"{"rimz":{"Stop":[]}}"#).unwrap();
            std::fs::write(
                home.manifest(),
                r#"{"name":"rimz","version":"0.1.0","author":"RimZ"}"#,
            )
            .unwrap();
        }
        write_json(
            &home.paths.hooks,
            &json!({"rimz": legacy_global_rimz_hook()}),
        );
        write_json(
            &home.paths.settings,
            &json!({"statusLine": {"type": "command", "command": "user-statusline"}}),
        );
        let before = home.snapshot();
        let plugin_existed = home.plugin.exists();
        let fail_path = match fail_on {
            "mcp_config.json" => home.mcp_config(),
            "hooks.json" => home.paths.hooks.clone(),
            "plugin.json" => home.manifest(),
            _ => unreachable!(),
        };
        let error = install::install_with(&home.paths, |path, bytes| {
            if path == fail_path {
                return Err(crate::disk::atomic::AtomicErr::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::other(format!("injected failure on {fail_on}")),
                });
            }
            crate::agents::provider_file::write_bytes(path, bytes)
        })
        .unwrap_err();
        assert!(error.to_string().contains(fail_on), "{fail_on}: {error}");
        assert_eq!(home.snapshot(), before, "{fail_on}");
        assert_eq!(home.plugin.exists(), plugin_existed, "{fail_on}");
    }

    let home = AgyHome::new();
    write_json(
        &home.paths.settings,
        &json!({"statusLine": {"type": "command", "command": "user-statusline"}}),
    );
    std::fs::create_dir_all(&home.paths.state).unwrap();
    let marker = home.paths.state.join("keep");
    std::fs::write(&marker, "untouched").unwrap();
    let error = install::install_with(&home.paths, |path, bytes| {
        crate::agents::provider_file::write_bytes(path, bytes)
    })
    .unwrap_err();
    assert!(
        matches!(error, crate::agents::AgentErr::InstallIo { ref path, .. } if path == &home.paths.state),
        "unreadable statusline record must fail before applying state: {error:?}"
    );
    assert!(marker.exists());
    assert!(!home.plugin.exists());
}

#[test]
fn uninstall_validates_before_removing_plugin_and_skips_global_hooks_for_standalone_account() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();
    std::fs::write(&home.paths.hooks, "{ malformed").unwrap();
    let before = home.snapshot();
    managed.uninstall(&env()).unwrap_err();
    assert!(home.plugin.exists());
    assert_eq!(home.snapshot(), before);

    let account = home._dir.path().join("accounts/work");
    let account_settings = account.join("settings.json");
    let account_state = account.join("rimz-statusline.json");
    let original_statusline = json!({"type": "command", "command": "my-statusline"});
    write_json(
        &account_settings,
        &json!({"statusLine": rimz_statusline(json!({"stack_with_default": false}))}),
    );
    write_json(&account_state, &json!({"statusLine": original_statusline}));
    let account_env = BTreeMap::from([
        (
            session::HOME_ENV.to_owned(),
            account.to_string_lossy().into_owned(),
        ),
        (
            "RIMZ_ANTIGRAVITY_HOOKS".to_owned(),
            home.paths.hooks.to_string_lossy().into_owned(),
        ),
    ]);
    let report = install::MANAGED_INTEGRATION
        .uninstall(&account_env)
        .unwrap();
    assert!(report.removed_events.is_empty());
    assert!(home.plugin.exists());
    assert_eq!(
        std::fs::read_to_string(&home.paths.hooks).unwrap(),
        "{ malformed"
    );
    assert_eq!(
        read_json(&account_settings),
        json!({"statusLine": original_statusline})
    );
    assert!(!account_state.exists());
}

#[test]
fn uninstall_reports_deleted_foreign_files_in_plugin_dir() {
    let home = AgyHome::new();
    let managed = home.integration();
    managed.install(&env(), Default::default()).unwrap();

    let owned_agent = home.plugin.join("agents/rimz-antigravity-000000000000.md");
    let foreign_note = home.plugin.join("user-notes.txt");
    let foreign_agent = home.plugin.join("agents/user-agent.md");
    std::fs::create_dir_all(owned_agent.parent().unwrap()).unwrap();
    std::fs::write(
        &owned_agent,
        "---\nname: rimz-antigravity-000000000000\n---\n",
    )
    .unwrap();
    std::fs::write(&foreign_note, "keep me").unwrap();
    std::fs::write(&foreign_agent, "custom agent").unwrap();

    let report = managed.uninstall(&env()).unwrap();
    assert!(!home.plugin.exists());

    let reported: Vec<_> = report
        .files
        .iter()
        .map(|file| (file.path.as_path(), file.existed))
        .collect();
    assert!(
        reported.contains(&(home.plugin.as_path(), true)),
        "{reported:?}"
    );
    assert!(
        reported.contains(&(foreign_note.as_path(), true)),
        "uninstall must report deleted foreign root file: {reported:?}"
    );
    assert!(
        reported.contains(&(foreign_agent.as_path(), true)),
        "uninstall must report deleted foreign nested file: {reported:?}"
    );
    assert!(
        !reported
            .iter()
            .any(|(path, _)| *path == owned_agent.as_path()),
        "RimZ-owned agent files are not foreign: {reported:?}"
    );
}

#[test]
fn a_mounted_accounts_subagent_logs_resolve_from_agys_path_to_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let user_home = dir.path().join("user");
    let view = user_home.join(".gemini/antigravity-cli");
    let view_uri = url::Url::from_directory_path(&view).unwrap().to_string();
    let workspace_uri = url::Url::from_directory_path(&workspace)
        .unwrap()
        .to_string();
    let parent = write_transcript_named(
        dir.path(),
        SESSION_ID,
        "transcript_full.jsonl",
        &include_str!("tests/fixtures/subagents_two_children.jsonl")
            .replace("__HOME_URI__", view_uri.trim_end_matches('/'))
            .replace("__WORKSPACE__", &workspace.display().to_string())
            .replace("__WORKSPACE_URI__", workspace_uri.trim_end_matches('/')),
    );
    for child in [CHILD_ALPHA, CHILD_BETA] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }
    let login = mounted_login(&user_home, dir.path());
    let parent_id = AgentSessionId::from(SESSION_ID);
    assert_eq!(
        AntigravityAdapter
            .spawned_subagents(SubagentSpawnInput {
                parent_agent_id: &parent_id,
                parent_transcript_path: Some(&parent),
                parent_workspace: Some(&workspace),
                login_env: &login,
            })
            .len(),
        2
    );
}

fn subagent_login_fixture() -> (tempfile::TempDir, PathBuf, BTreeMap<String, String>) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    write_subagent_fixture(
        dir.path(),
        SESSION_ID,
        include_str!("tests/fixtures/subagents_two_children.jsonl"),
    );
    for child in [CHILD_ALPHA, CHILD_BETA] {
        write_transcript_named(
            dir.path(),
            child,
            "transcript.jsonl",
            include_str!("tests/fixtures/transcript_full.jsonl"),
        );
    }
    let login_env = BTreeMap::from([(
        session::HOME_ENV.to_owned(),
        dir.path().display().to_string(),
    )]);
    (dir, workspace, login_env)
}

#[test]
fn correlate_subagent_resolves_parent_transcript_from_login_env_when_omitted() {
    let (_dir, workspace, login_env) = subagent_login_fixture();
    let parent_id = AgentSessionId::from(SESSION_ID);
    let child_id = AgentSessionId::from(CHILD_ALPHA);

    let correlated = AntigravityAdapter
        .correlate_subagent(SubagentCorrelationInput {
            child_agent_id: &child_id,
            child_workspace: Some(&workspace),
            parent_agent_id: &parent_id,
            parent_workspace: Some(&workspace),
            parent_transcript_path: None,
            login_env: &login_env,
        })
        .unwrap();
    assert_eq!(correlated.agent_name.as_deref(), Some("summary_agent"));
    assert_eq!(
        correlated.role.as_deref(),
        Some("Security Document Summarizer")
    );
    let expected_prompt = format!(
        "Read the security policy in {}/SECURITY.md and provide a concise summary of the reporting process.",
        workspace.display()
    );
    assert_eq!(correlated.prompt.as_deref(), Some(expected_prompt.as_str()));
}

#[test]
fn spawned_subagents_resolves_parent_transcript_from_login_env_when_omitted() {
    let (_dir, workspace, login_env) = subagent_login_fixture();
    let parent_id = AgentSessionId::from(SESSION_ID);

    let spawned = AntigravityAdapter.spawned_subagents(SubagentSpawnInput {
        parent_agent_id: &parent_id,
        parent_transcript_path: None,
        parent_workspace: Some(&workspace),
        login_env: &login_env,
    });
    assert_eq!(
        spawned
            .iter()
            .map(|child| child.child_agent_id.as_str())
            .collect::<Vec<_>>(),
        [CHILD_ALPHA, CHILD_BETA]
    );
}

fn correlate_subagent_with_home(
    home: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
    child_id: &str,
    child_workspace: &Path,
) -> Option<SubagentCorrelation> {
    let parent_id = AgentSessionId::from(parent_id);
    let child_id = AgentSessionId::from(child_id);
    let login_env = BTreeMap::from([(session::HOME_ENV.to_owned(), home.display().to_string())]);
    AntigravityAdapter.correlate_subagent(SubagentCorrelationInput {
        child_agent_id: &child_id,
        child_workspace: Some(child_workspace),
        parent_agent_id: &parent_id,
        parent_workspace: Some(parent_workspace),
        parent_transcript_path: Some(parent_transcript),
        login_env: &login_env,
    })
}

fn spawned_subagents_with_home(
    home: &Path,
    parent_transcript: &Path,
    parent_id: &str,
    parent_workspace: &Path,
) -> Vec<SpawnedSubagent> {
    let parent_id = AgentSessionId::from(parent_id);
    let login_env = BTreeMap::from([(session::HOME_ENV.to_owned(), home.display().to_string())]);
    AntigravityAdapter.spawned_subagents(SubagentSpawnInput {
        parent_agent_id: &parent_id,
        parent_transcript_path: Some(parent_transcript),
        parent_workspace: Some(parent_workspace),
        login_env: &login_env,
    })
}

fn write_subagent_fixture(home: &Path, session_id: &str, fixture: &str) -> std::path::PathBuf {
    let home_uri = url::Url::from_directory_path(home).unwrap().to_string();
    let workspace = home.join("workspace");
    let workspace_uri = url::Url::from_directory_path(&workspace)
        .unwrap()
        .to_string();
    write_transcript_named(
        home,
        session_id,
        "transcript_full.jsonl",
        &fixture
            .replace("__HOME_URI__", home_uri.trim_end_matches('/'))
            .replace("__WORKSPACE__", &workspace.display().to_string())
            .replace("__WORKSPACE_URI__", workspace_uri.trim_end_matches('/')),
    )
}
fn rewrite_subagent_result(fixture: &str, rewrite: impl FnOnce(&str) -> String) -> String {
    let mut records = fixture
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let result = records
        .iter_mut()
        .find(|record| record.get("type").and_then(Value::as_str) == Some("INVOKE_SUBAGENT"))
        .unwrap();
    let content = result.get("content").and_then(Value::as_str).unwrap();
    result["content"] = Value::String(rewrite(content));
    records
        .into_iter()
        .map(|record| record.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}
fn state_after(home: &Path, workspace: &Path, ending: Vec<String>) -> LocalSessionState {
    let mut lines = vec![user_record(0, AT_09, "start")];
    lines.extend(ending);
    write_transcript_named(home, SESSION_ID, "transcript_full.jsonl", &lines.join("\n"));
    let observation = session::discover_under(home, workspace).remove(0);
    local_state(&observation).clone()
}
fn write_transcript_named(
    home: &Path,
    session_id: &str,
    basename: &str,
    contents: &str,
) -> std::path::PathBuf {
    let path = home
        .join("brain")
        .join(session_id)
        .join(".system_generated/logs")
        .join(basename);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, contents).unwrap();
    path
}
fn record(
    step: u64,
    source: &str,
    record_type: &str,
    status: &str,
    at: &str,
    content: &str,
) -> Value {
    json!({
        "step_index": step,
        "source": source,
        "type": record_type,
        "status": status,
        "created_at": at,
        "content": content,
    })
}
fn user_record(step: u64, at: &str, content: &str) -> String {
    record(step, "USER_EXPLICIT", "USER_INPUT", "DONE", at, content).to_string()
}
fn planner_record(step: u64, at: &str, tool_calls: Option<Value>) -> String {
    let mut value = record(
        step,
        "MODEL",
        "PLANNER_RESPONSE",
        "DONE",
        at,
        "planner response",
    );
    if let Some(tool_calls) = tool_calls {
        value["tool_calls"] = tool_calls;
    }
    value.to_string()
}
fn with<const N: usize>(base: &Value, fields: [(&str, Value); N]) -> Value {
    let mut value = base.clone();
    let object = value.as_object_mut().unwrap();
    for (key, field) in fields {
        object.insert(key.to_owned(), field);
    }
    value
}

mod folder_trust {
    use super::AntigravityAdapter;
    use crate::agents::capabilities::{InstallationCapability as _, LaunchCapability as _};
    use crate::agents::{FolderTrust, FolderTrustGap};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        env: BTreeMap<String, String>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            std::fs::create_dir_all(root.join("repo/.git")).unwrap();
            std::fs::write(root.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::create_dir_all(root.join("repo/sub")).unwrap();
            std::fs::create_dir_all(root.join("empty/room/agent")).unwrap();
            std::fs::create_dir_all(root.join("home")).unwrap();
            let fixture = Self {
                env: BTreeMap::from([("HOME".into(), root.join("home").display().to_string())]),
                _dir: dir,
                root,
            };
            fixture.link("wt", None);
            fixture.link("pr", Some(7));
            fixture
        }

        fn link(&self, name: &str, from_pr: Option<u64>) {
            let tree = self.path(&format!("worktrees/{name}"));
            let admin = self.repo().join(".git/worktrees").join(name);
            std::fs::create_dir_all(tree.join("sub")).unwrap();
            std::fs::create_dir_all(&admin).unwrap();
            std::fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
            std::fs::write(admin.join("commondir"), "../..\n").unwrap();
            let marker = json!({
                "version": 2,
                "name": name,
                "branch": name,
                "from_pr": from_pr,
                "base_ref": "0123456789abcdef0123456789abcdef01234567",
                "repo_root": self.repo(),
                "worktree_path": tree,
                "created_at": "2026-06-10T00:00:00Z",
            });
            std::fs::write(admin.join("rimz-worktree.json"), marker.to_string()).unwrap();
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.root.join(rel)
        }

        fn repo(&self) -> PathBuf {
            self.path("repo")
        }

        fn settings(&self) -> PathBuf {
            self.path("home/.gemini/antigravity-cli/settings.json")
        }

        fn write_settings(&self, text: &str) {
            std::fs::create_dir_all(self.settings().parent().unwrap()).unwrap();
            std::fs::write(self.settings(), text).unwrap();
        }

        fn trust(&self, entries: &[PathBuf]) {
            self.write_settings(
                &json!({"theme": "dark", "trustedWorkspaces": entries}).to_string(),
            );
        }

        fn decide(&self, cwd: &Path, repo_root: Option<&Path>) -> FolderTrust {
            AntigravityAdapter
                .folder_trust(cwd, repo_root, &self.env)
                .expect("agy models folder trust")
        }

        fn gap(&self, cwd: &Path, repo_root: Option<&Path>) -> FolderTrustGap {
            match self.decide(cwd, repo_root) {
                FolderTrust::Undecided(gap) => gap,
                other => panic!("expected a gap at {}, got {other:?}", cwd.display()),
            }
        }

        fn bridge(&self, cwd: &Path, args: &[&str]) -> Value {
            let mut args = args.iter().map(|arg| (*arg).to_owned()).collect();
            let mut artifact = None;
            AntigravityAdapter
                .configure_launch_settings(
                    &crate::agents::capabilities::LaunchSettingsRequest::empty(&self.env),
                    (cwd, &self.root),
                    &mut args,
                    &mut artifact,
                )
                .unwrap();
            assert!(artifact.is_none(), "an inline document stays inline");
            settings_arg(&args)
        }
    }

    fn candidate(gap: &FolderTrustGap) -> Value {
        let preview = gap.grant.as_ref().expect("a grantable gap");
        serde_json::from_str(&preview.candidate).unwrap()
    }

    fn settings_arg(args: &[String]) -> Value {
        assert_eq!(args.len(), 2, "{args:?}");
        assert_eq!(args[0], "--settings");
        serde_json::from_str(&args[1]).unwrap()
    }

    #[test]
    fn trust_keys_on_the_primary_checkout_and_inherits_below_it() {
        let f = Fixture::new();
        let (repo, wt, pr) = (f.repo(), f.path("worktrees/wt"), f.path("worktrees/pr"));
        let gap = f.gap(&repo, Some(&repo));
        assert_eq!(
            (gap.path.clone(), gap.key.clone()),
            (f.settings(), repo.clone())
        );
        assert_eq!(gap.grant.as_ref().unwrap().original, None);
        assert_eq!(candidate(&gap), json!({"trustedWorkspaces": [repo]}));
        assert_eq!(
            f.gap(&wt.join("sub"), None).key,
            repo,
            "a worktree keys on its primary"
        );
        for cwd in [pr.clone(), pr.join("sub")] {
            assert_eq!(
                f.gap(&cwd, Some(&repo)).key,
                repo,
                "a pull-request worktree keys on its primary"
            );
        }
        let agent = f.path("empty/room/agent");
        assert_eq!(f.gap(&agent, None).key, agent);

        f.trust(std::slice::from_ref(&repo));
        for cwd in [
            repo.clone(),
            repo.join("sub"),
            wt.clone(),
            wt.join("sub"),
            pr.clone(),
            pr.join("sub"),
        ] {
            assert_eq!(
                f.decide(&cwd, Some(&repo)),
                FolderTrust::Decided,
                "{}",
                cwd.display()
            );
            assert_eq!(
                f.decide(&cwd, None),
                FolderTrust::Decided,
                "{}",
                cwd.display()
            );
        }

        f.trust(std::slice::from_ref(&pr));
        assert_eq!(f.decide(&pr, Some(&repo)), FolderTrust::Decided);
        assert_eq!(f.decide(&pr.join("sub"), Some(&repo)), FolderTrust::Decided);
        let gap = f.gap(&wt, Some(&repo));
        assert_eq!(
            candidate(&gap),
            json!({"theme": "dark", "trustedWorkspaces": [pr, repo]})
        );

        f.trust(&[f.path("worktrees")]);
        assert_eq!(f.decide(&wt, None), FolderTrust::Decided);
        assert_eq!(f.decide(&pr, None), FolderTrust::Decided);

        f.trust(&[f.path("empty")]);
        assert_eq!(f.decide(&f.path("empty"), None), FolderTrust::Decided);
        assert_eq!(f.decide(&agent, None), FolderTrust::Decided);
    }

    #[test]
    fn unreadable_settings_leave_a_gap_that_names_the_repair() {
        let f = Fixture::new();
        let repo = f.repo();
        for (text, reason) in [
            ("[", "invalid JSON"),
            ("[]", "expected a JSON object"),
            (
                r#"{"trustedWorkspaces":"x"}"#,
                "expected trustedWorkspaces to be an array",
            ),
            (
                r#"{"permissions":"x"}"#,
                "expected permissions to be an object",
            ),
            (
                r#"{"permissions":[]}"#,
                "expected permissions to be an object",
            ),
            (
                r#"{"permissions":{"allow":"x"}}"#,
                "expected permissions.allow to be an array",
            ),
            (
                r#"{"permissions":{"allow":{}}}"#,
                "expected permissions.allow to be an array",
            ),
        ] {
            f.write_settings(text);
            let gap = f.gap(&repo, Some(&repo));
            let error = gap.grant.unwrap_err();
            let prefix = format!("repair `{}`: ", f.settings().display());
            assert!(
                error.starts_with(&prefix) && error.contains(reason),
                "{text}: {error}"
            );
        }
        f.write_settings(&format!(
            "\u{feff}{{\n  // agy's own\n  \"trustedWorkspaces\": [{:?}],\n  \"permissions\": {{\"allow\": [\"mcp(rimz_tools/*)\", 42]}}\n}}",
            repo.display().to_string()
        ));
        assert_eq!(f.decide(&repo, Some(&repo)), FolderTrust::Decided);
        let gap = AntigravityAdapter.folder_trust(&repo, Some(&repo), &BTreeMap::new());
        let Some(FolderTrust::Undecided(gap)) = gap else {
            panic!("expected a gap without HOME, got {gap:?}");
        };
        assert!(gap.grant.unwrap_err().contains("$HOME is not set"));
    }

    #[test]
    fn a_named_account_reads_and_grants_its_own_settings() {
        let mut f = Fixture::new();
        let repo = f.repo();
        f.trust(std::slice::from_ref(&repo));
        let account = f.path("accounts/work");
        std::fs::create_dir_all(&account).unwrap();
        f.env.insert(
            "RIMZ_ANTIGRAVITY_HOME".into(),
            account.display().to_string(),
        );
        let gap = f.gap(&repo, Some(&repo));
        assert_eq!(gap.path, account.join("settings.json"));
        crate::agents::grant_folder_trust(&gap).unwrap();
        assert_eq!(f.decide(&repo, Some(&repo)), FolderTrust::Decided);
    }

    #[test]
    fn a_grant_appends_its_key_once_and_keeps_the_other_keys() {
        let f = Fixture::new();
        let (repo, other) = (f.repo(), f.path("other"));
        f.trust(std::slice::from_ref(&other));
        crate::agents::grant_folder_trust(&f.gap(&f.path("worktrees/wt"), None)).unwrap();
        assert_eq!(
            f.decide(&f.path("worktrees/wt"), None),
            FolderTrust::Decided
        );
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(f.settings()).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"theme": "dark", "trustedWorkspaces": [other, repo]})
        );
    }

    #[test]
    fn a_commented_settings_file_is_read_but_never_rewritten() {
        use crate::agents::ManagedIntegration as _;

        for (label, body, expected_reason) in [
            (
                "object with line comment",
                "{\n  // agy's own\n  \"theme\": \"dark\"\n}",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "comment only",
                "// just a note\n",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "comment and trailing comma",
                "{\"theme\": \"dark\", // agy's own\n}",
                "contains JSON comments and trailing commas; remove them before RimZ rewrites it",
            ),
        ] {
            let f = Fixture::new();
            let repo = f.repo();
            f.write_settings(body);
            let gap = f.gap(&repo, Some(&repo));
            let error = gap.grant.unwrap_err();
            assert_eq!(
                error,
                format!("repair `{}`: {expected_reason}", f.settings().display()),
                "{label}"
            );

            let home = super::AgyHome::new();
            std::fs::write(&home.paths.settings, body).unwrap();
            let managed = home.integration();
            for (op, err) in [
                (
                    "preview",
                    managed
                        .preview(&super::env(), Default::default())
                        .unwrap_err(),
                ),
                (
                    "install",
                    managed
                        .install(&super::env(), Default::default())
                        .unwrap_err(),
                ),
                ("uninstall", managed.uninstall(&super::env()).unwrap_err()),
            ] {
                assert_eq!(
                    err.to_string(),
                    format!(
                        "install failed for antigravity: {} {expected_reason}",
                        home.paths.settings.display()
                    ),
                    "{label} / {op}"
                );
            }
        }
    }

    #[test]
    fn a_blank_settings_file_reads_as_empty_and_accepts_a_grant() {
        for (label, body) in [
            ("empty", ""),
            ("whitespace", "  \n\t "),
            ("bom whitespace", "\u{feff} \n "),
        ] {
            let f = Fixture::new();
            let repo = f.repo();
            f.write_settings(body);
            let gap = f.gap(&repo, Some(&repo));
            assert!(
                gap.grant.is_ok(),
                "{label}: expected grantable preview, got {:?}",
                gap.grant
            );
            crate::agents::grant_folder_trust(&gap).unwrap();
            assert_eq!(
                f.decide(&repo, Some(&repo)),
                FolderTrust::Decided,
                "{label}"
            );
            let saved: Value =
                serde_json::from_str(&std::fs::read_to_string(f.settings()).unwrap()).unwrap();
            assert_eq!(saved, json!({"trustedWorkspaces": [repo]}), "{label}");
        }
    }

    #[test]
    fn launch_bridges_inherited_trust_into_the_one_settings_document() {
        let f = Fixture::new();
        let (repo, wt, pr) = (f.repo(), f.path("worktrees/wt"), f.path("worktrees/pr"));
        let agent = f.path("empty/room/agent");
        let queue_only = || json!({"queuedMessages": "queue"});
        f.trust(std::slice::from_ref(&repo));
        assert_eq!(
            f.bridge(&wt, &[]),
            json!({"queuedMessages": "queue", "trustedWorkspaces": [repo, wt]})
        );
        assert_eq!(
            f.bridge(&repo.join("sub"), &[]),
            json!({"queuedMessages": "queue", "trustedWorkspaces": [repo, repo.join("sub")]})
        );
        let user = r#"{"agentMode":"","queuedMessages":"queue","trustedWorkspaces":["/user"]}"#;
        assert_eq!(
            f.bridge(&wt.join("sub"), &["--settings", user]),
            json!({
                "agentMode": "",
                "queuedMessages": "queue",
                "trustedWorkspaces": ["/user", repo, wt.join("sub")],
            })
        );
        assert_eq!(
            f.bridge(&repo, &[]),
            queue_only(),
            "an exact entry needs no bridge"
        );
        assert_eq!(
            f.bridge(&pr, &[]),
            json!({"queuedMessages": "queue", "trustedWorkspaces": [repo, pr]}),
            "a pull-request worktree bridges as any worktree does"
        );
        assert_eq!(
            f.bridge(&pr, &["--settings", user]),
            json!({
                "agentMode": "",
                "queuedMessages": "queue",
                "trustedWorkspaces": ["/user", repo, pr],
            })
        );
        assert_eq!(
            f.bridge(&agent, &[]),
            queue_only(),
            "a folder no entry covers is never bridged"
        );
        assert_eq!(
            f.bridge(&agent, &["--settings", user]),
            serde_json::from_str::<Value>(user).unwrap()
        );

        f.trust(&[]);
        for cwd in [&wt, &pr] {
            assert_eq!(
                f.bridge(cwd, &[]),
                queue_only(),
                "an untrusted primary bridges nothing: {}",
                cwd.display()
            );
        }

        f.trust(&[PathBuf::new()]);
        for cwd in [&repo, &wt, &agent] {
            assert!(
                matches!(f.decide(cwd, Some(&repo)), FolderTrust::Undecided(_)),
                "a blank entry trusts nothing: {}",
                cwd.display()
            );
            assert_eq!(f.bridge(cwd, &[]), queue_only(), "{}", cwd.display());
        }

        f.trust(&[f.path("empty")]);
        assert_eq!(
            f.bridge(&agent, &[]),
            json!({"queuedMessages": "queue", "trustedWorkspaces": [f.path("empty"), agent]})
        );

        f.write_settings("[");
        assert_eq!(
            f.bridge(&wt, &[]),
            queue_only(),
            "agy asks for itself past a broken file"
        );
    }

    #[test]
    fn a_symlinked_launch_bridges_both_spellings() {
        let f = Fixture::new();
        let (repo, link) = (f.repo(), f.path("link"));
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        for saved in [&repo, &link] {
            f.trust(std::slice::from_ref(saved));
            assert_eq!(f.decide(&link, None), FolderTrust::Decided);
            let mut expected = vec![saved.clone()];
            expected.extend(
                [link.clone(), repo.clone()]
                    .into_iter()
                    .filter(|dir| dir != saved),
            );
            assert_eq!(
                f.bridge(&link, &[]),
                json!({"queuedMessages": "queue", "trustedWorkspaces": expected})
            );
        }
        f.trust(&[repo.clone(), link.clone()]);
        assert_eq!(
            f.bridge(&link, &[]),
            json!({"queuedMessages": "queue"}),
            "both spellings are saved"
        );
    }

    #[test]
    fn an_unreadable_marker_inherits_from_the_primary_checkout() {
        let f = Fixture::new();
        let (repo, wt) = (f.repo(), f.path("worktrees/wt"));
        std::fs::write(
            repo.join(".git/worktrees/wt/rimz-worktree.json"),
            "invalid marker",
        )
        .unwrap();
        assert_eq!(f.gap(&wt, Some(&repo)).key, repo);
        f.trust(std::slice::from_ref(&repo));
        assert_eq!(f.decide(&wt, Some(&repo)), FolderTrust::Decided);
        assert_eq!(
            f.bridge(&wt, &[]),
            json!({"queuedMessages": "queue", "trustedWorkspaces": [repo, wt]})
        );
    }

    #[test]
    fn saved_allow_rules_bridge_into_the_one_settings_document() {
        let mut f = Fixture::new();
        let (repo, wt, pr) = (f.repo(), f.path("worktrees/wt"), f.path("worktrees/pr"));
        let agent = f.path("empty/room/agent");
        let queue_only = || json!({"queuedMessages": "queue"});

        assert_eq!(
            f.bridge(&repo, &[]),
            queue_only(),
            "a missing saved file adds nothing and fails nothing"
        );

        let saved_text = json!({
            "trustedWorkspaces": [repo],
            "permissions": {
                "allow": ["mcp(rimz_tools/*)", 123, null, "command(cargo test)"]
            }
        })
        .to_string();
        f.write_settings(&saved_text);

        for cwd in [&repo, &agent] {
            assert_eq!(
                f.bridge(cwd, &[]),
                json!({
                    "queuedMessages": "queue",
                    "permissions": {"allow": ["mcp(rimz_tools/*)", "command(cargo test)"]}
                })
            );
        }

        for tree in [&wt, &pr] {
            assert_eq!(
                f.bridge(tree, &[]),
                json!({
                    "queuedMessages": "queue",
                    "trustedWorkspaces": [repo, tree],
                    "permissions": {"allow": ["mcp(rimz_tools/*)", "command(cargo test)"]}
                })
            );
        }

        let profile = r#"{"queuedMessages":"queue","permissions":{"allow":["command(cargo test)","read_file(docs)"],"deny":["command(rm)"]}}"#;
        assert_eq!(
            f.bridge(&repo, &["--settings", profile]),
            json!({
                "queuedMessages": "queue",
                "permissions": {
                    "allow": ["command(cargo test)", "read_file(docs)", "mcp(rimz_tools/*)"],
                    "deny": ["command(rm)"]
                }
            })
        );
        assert_eq!(
            std::fs::read_to_string(f.settings()).unwrap(),
            saved_text,
            "bridge must never modify the saved settings file"
        );

        for bad in [
            "[",
            r#"{"permissions":"x"}"#,
            r#"{"permissions":[]}"#,
            r#"{"permissions":{"allow":"x"}}"#,
            r#"{"permissions":{"allow":{}}}"#,
        ] {
            f.write_settings(bad);
            assert_eq!(
                f.bridge(&wt, &[]),
                queue_only(),
                "malformed saved file must skip bridge without error: {bad}"
            );
        }

        let account = f.path("accounts/work");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::write(
            account.join("settings.json"),
            json!({"permissions": {"allow": ["command(just)"]}}).to_string(),
        )
        .unwrap();
        f.env.insert(
            "RIMZ_ANTIGRAVITY_HOME".into(),
            account.display().to_string(),
        );
        assert_eq!(
            f.bridge(&repo, &[]),
            json!({
                "queuedMessages": "queue",
                "permissions": {"allow": ["command(just)"]}
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_trusted_workspace_entries_cover_nothing() {
        let f = Fixture::new();
        let repo = f.repo();
        let wt = f.path("worktrees/wt");
        let process_cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        let mut relative_to_repo = PathBuf::new();
        for component in process_cwd.components() {
            if matches!(component, std::path::Component::Normal(_)) {
                relative_to_repo.push("..");
            }
        }
        for component in repo.components() {
            if let std::path::Component::Normal(part) = component {
                relative_to_repo.push(part);
            }
        }
        assert!(relative_to_repo.is_relative());
        assert_eq!(relative_to_repo.canonicalize().unwrap(), repo);

        f.trust(&[relative_to_repo, PathBuf::from(".")]);
        for cwd in [&repo, &wt] {
            assert!(
                matches!(f.decide(cwd, Some(&repo)), FolderTrust::Undecided(_)),
                "relative trustedWorkspaces entry must not resolve against RimZ cwd: {}",
                cwd.display()
            );
            assert_eq!(
                f.bridge(cwd, &[]),
                json!({"queuedMessages": "queue"}),
                "relative trustedWorkspaces entry must not bridge trust: {}",
                cwd.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn room_roots_and_notes_write_rules_resolve_symlinks_and_keep_missing_paths() {
    use crate::config::Isolation;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let real_state = root.join("real-state");
    let link_state = root.join("link-state");
    let real_runtime = root.join("real-runtime");
    let missing_shared = root.join("missing-shared");
    let real_notes = root.join("real-notes");
    let link_notes = root.join("link-notes");
    let missing_notes = root.join("missing-notes");
    std::fs::create_dir_all(&real_state).unwrap();
    std::fs::create_dir_all(&real_runtime).unwrap();
    std::fs::create_dir_all(&real_notes).unwrap();
    std::os::unix::fs::symlink(&real_state, &link_state).unwrap();
    std::os::unix::fs::symlink(&real_notes, &link_notes).unwrap();

    let roots = [link_state, real_runtime.clone(), missing_shared.clone()];
    let expected_root_rules = vec![
        format!("write_file({})", real_state.display()),
        format!("write_file({})", real_runtime.display()),
        format!("write_file({})", missing_shared.display()),
    ];

    let notes_dirs = [link_notes.as_path(), missing_notes.as_path()];
    let mut actual_by_isolation = Vec::new();
    for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
        let mut args = vec![
            "--settings".to_owned(),
            json!({
                "queuedMessages": "queue",
                "permissions": {
                    "allow": ["command(git status)", format!("write_file({})", real_state.display())],
                    "deny": ["command(rm)"]
                }
            })
            .to_string(),
        ];
        let mut artifact = None;
        agy_settings((&root, &root), &mut args, &mut artifact, |r| {
            r.notes_dirs = &notes_dirs;
            r.permission_roots = Some(&roots);
            r.isolation = isolation;
        })
        .unwrap();
        assert!(artifact.is_none());
        let settings_flags: Vec<_> = args
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str::<Value>(&pair[1]).unwrap())
            .collect();
        assert_eq!(settings_flags.len(), 1, "{isolation:?}: {args:?}");
        assert!(!args.iter().any(|arg| arg == "--add-dir"), "{args:?}");
        actual_by_isolation.push((isolation, settings_flags.into_iter().next().unwrap()));
    }

    let expected_allow = vec![
        "command(git status)".to_owned(),
        format!("write_file({})", real_state.display()),
        format!("write_file({})", real_notes.display()),
        format!("write_file({})", missing_notes.display()),
        expected_root_rules[1].clone(),
        expected_root_rules[2].clone(),
    ];
    let expected_doc = json!({
        "queuedMessages": "queue",
        "permissions": {
            "allow": expected_allow,
            "deny": ["command(rm)"]
        }
    });
    let expected_by_isolation: Vec<_> = [Isolation::Host, Isolation::Scoped, Isolation::Sandbox]
        .into_iter()
        .map(|isolation| (isolation, expected_doc.clone()))
        .collect();
    assert_eq!(actual_by_isolation, expected_by_isolation);

    std::fs::write(
        root.join("profile.json"),
        r#"{"permissions":{"deny":["command(rm)"]}}"#,
    )
    .unwrap();
    let mut args = vec!["--settings".to_owned(), "profile.json".to_owned()];
    let mut artifact = None;
    agy_settings((&root, &root), &mut args, &mut artifact, |r| {
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    let (_, value, source) = artifact.expect("file source stays a private artifact");
    assert_eq!(source, root.join("profile.json"));
    assert_eq!(
        value,
        json!({
            "queuedMessages": "queue",
            "permissions": {
                "deny": ["command(rm)"],
                "allow": expected_root_rules
            }
        })
    );
}

#[cfg(unix)]
#[test]
fn apply_dirs_unions_canonical_rules_into_inline_and_file_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let real_git = root.join("repo/.git");
    let link_git = root.join("git-link");
    let other_git = root.join("other/.git");
    std::fs::create_dir_all(&real_git).unwrap();
    std::fs::create_dir_all(&other_git).unwrap();
    std::os::unix::fs::symlink(&real_git, &link_git).unwrap();

    let mut args = vec![
        "--settings".to_owned(),
        json!({
            "queuedMessages": "queue",
            "permissions": {
                "allow": ["command(git status)", format!("read_file({})", real_git.display())],
                "deny": ["command(rm)"]
            }
        })
        .to_string(),
    ];
    let artifact = crate::agents::launch_settings::merge_settings(
        &root,
        &root,
        &mut args,
        None,
        false,
        |object| {
            permissions::apply_dirs(
                object,
                "read_file",
                [
                    super::folder_trust::canonical(&link_git),
                    super::folder_trust::canonical(&other_git),
                ],
            )
        },
    )
    .unwrap();
    assert!(artifact.is_none());
    let settings: Vec<Value> = args
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .map(|pair| serde_json::from_str(&pair[1]).unwrap())
        .collect();
    assert_eq!(
        settings,
        [json!({
            "queuedMessages": "queue",
            "permissions": {
                "allow": [
                    "command(git status)",
                    format!("read_file({})", real_git.display()),
                    format!("read_file({})", other_git.display()),
                ],
                "deny": ["command(rm)"]
            }
        })]
    );

    std::fs::write(
        root.join("profile.json"),
        r#"{"permissions":{"deny":["command(rm)"]}}"#,
    )
    .unwrap();
    let mut args = vec!["--settings".to_owned(), "profile.json".to_owned()];
    let artifact = crate::agents::launch_settings::merge_settings(
        &root,
        &root,
        &mut args,
        None,
        false,
        |object| {
            permissions::apply_dirs(
                object,
                "read_file",
                [super::folder_trust::canonical(&link_git)],
            )
        },
    )
    .unwrap();
    let (_, value, source) = artifact.expect("file source stays a private artifact");
    assert_eq!(source, root.join("profile.json"));
    assert_eq!(
        value,
        json!({
            "permissions": {
                "deny": ["command(rm)"],
                "allow": [format!("read_file({})", real_git.display())]
            }
        })
    );
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_merges_allow_rules_and_error_hints_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let settings_file = home.join(".gemini/antigravity-cli/settings.json");
    let skill_home = home.join(".gemini/config/skills");
    let pack_skills = root.join("pack/skills");
    let demo_skill = pack_skills.join("demo");
    let repo = root.join("repo");
    let primary_git = repo.join(".git");
    let admin = primary_git.join("worktrees/wt");
    let worktree = root.join("wt");
    let notes_dir = root.join("notes");
    let state_root = root.join("state");
    let runtime_root = root.join("runtime");
    let shared_root = root.join("shared");

    std::fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&skill_home).unwrap();
    std::fs::create_dir_all(&demo_skill).unwrap();
    std::fs::write(demo_skill.join("SKILL.md"), "---\nname: demo\n---\n").unwrap();
    std::os::unix::fs::symlink(&demo_skill, skill_home.join("demo")).unwrap();
    std::fs::create_dir_all(primary_git.join("objects")).unwrap();
    std::fs::create_dir_all(primary_git.join("refs")).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&notes_dir).unwrap();
    std::fs::create_dir_all(&state_root).unwrap();
    std::fs::create_dir_all(&runtime_root).unwrap();
    std::fs::create_dir_all(&shared_root).unwrap();
    std::fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();
    std::fs::write(
        &settings_file,
        json!({
            "trustedWorkspaces": [repo],
            "permissions": {"allow": ["command(saved-rule)"]}
        })
        .to_string(),
    )
    .unwrap();

    let mut login_env = BTreeMap::new();
    login_env.insert("HOME".to_owned(), home.display().to_string());
    let allowed_tools: Vec<crate::config::ToolRule> = ["Bash(git status)"]
        .iter()
        .map(|r| r.parse().unwrap())
        .collect();
    let routine_dirs = [root.join("tmp"), shared_root.clone()];
    let notes_dirs = [notes_dir.as_path()];
    let permission_roots = [
        state_root.clone(),
        runtime_root.clone(),
        shared_root.clone(),
    ];
    let chain = crate::agents::skills::SkillChain::from_home(&home);

    let mut args = vec![
        "--settings".to_owned(),
        r#"{"agentMode":"auto","queuedMessages":"send-immediately","permissions":{"allow":["command(profile-first)"]}}"#.to_owned(),
        "--settings".to_owned(),
        r#"{"agentMode":""}"#.to_owned(),
    ];
    let mut artifact = None;
    let mut request = LaunchSettingsRequest::empty(&login_env);
    request.allowed_tools = &allowed_tools;
    request.routine_rimz_dirs = Some(&routine_dirs);
    request.notes_dirs = &notes_dirs;
    request.permission_roots = Some(&permission_roots);
    request.skill_home = Some(&skill_home);
    request.skill_chain = Some(&chain);
    AntigravityAdapter
        .configure_launch_settings(&request, (&worktree, &root), &mut args, &mut artifact)
        .unwrap();
    assert!(artifact.is_none());
    assert_eq!(args.len(), 2, "{args:?}");
    let doc: Value = serde_json::from_str(&args[1]).unwrap();
    assert_eq!(doc["agentMode"], json!(""));
    assert_eq!(doc["queuedMessages"], json!("queue"));
    assert_eq!(doc["trustedWorkspaces"], json!([repo, worktree]));

    let mut expected_allow = vec![
        "command(profile-first)".to_owned(),
        "command(git status)".to_owned(),
    ];
    for prefix in crate::agents::ROUTINE_RIMZ_PREFIXES {
        expected_allow.push(format!("command({prefix})"));
    }
    expected_allow.extend([
        "command(saved-rule)".to_owned(),
        format!("write_file({})", notes_dir.display()),
        format!("write_file({})", state_root.display()),
        format!("write_file({})", runtime_root.display()),
        format!("write_file({})", shared_root.display()),
        format!("read_file({})", primary_git.display()),
        format!("read_file({})", pack_skills.display()),
    ]);
    assert_eq!(
        doc["permissions"]["allow"],
        json!(expected_allow),
        "configure_launch_settings must preserve exact merge order across all settings stages"
    );

    let mut malformed_args = vec![
        "--settings".to_owned(),
        r#"{"permissions":false}"#.to_owned(),
    ];
    let err = AntigravityAdapter
        .configure_launch_settings(&request, (&worktree, &root), &mut malformed_args, &mut None)
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "invalid launch settings at --settings: permissions must be an object; correct that key, or remove the definition's allowed-tools list",
        "apply_tool_rules must run first so malformed permissions keeps the allowed-tools fix hint"
    );
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_adds_git_common_dir_read_rule_at_every_isolation() {
    use crate::config::Isolation;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let primary_git = root.join("repo/.git");
    let admin = primary_git.join("worktrees/wt");
    let worktree = root.join("wt");
    let link_wt = root.join("link-wt");
    std::fs::create_dir_all(primary_git.join("objects")).unwrap();
    std::fs::create_dir_all(primary_git.join("refs")).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&worktree, &link_wt).unwrap();

    let state = root.join("state");
    let runtime = root.join("runtime");
    let shared = root.join("shared");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    let roots = [state.clone(), runtime.clone(), shared.clone()];

    let expected_read = format!("read_file({})", primary_git.display());
    let mut actual_by_isolation = Vec::new();
    for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
        let mut args = Vec::new();
        let mut artifact = None;
        agy_settings((&link_wt, &root), &mut args, &mut artifact, |r| {
            r.permission_roots = Some(&roots);
            r.isolation = isolation;
        })
        .unwrap();
        let doc: Value = serde_json::from_str(&args[1]).unwrap();
        actual_by_isolation.push((isolation, doc));
    }
    let expected_doc = json!({
        "queuedMessages": "queue",
        "permissions": {
            "allow": [
                format!("write_file({})", state.display()),
                format!("write_file({})", runtime.display()),
                format!("write_file({})", shared.display()),
                expected_read,
            ]
        }
    });
    let expected_by_isolation: Vec<_> = [Isolation::Host, Isolation::Scoped, Isolation::Sandbox]
        .into_iter()
        .map(|isolation| (isolation, expected_doc.clone()))
        .collect();
    assert_eq!(actual_by_isolation, expected_by_isolation);
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_adds_skill_folder_read_rules_at_every_isolation() {
    use crate::agents::skills::SkillChain;
    use crate::config::Isolation;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let rimz_home = root.join("rimz");
    let agents_home = root.join("agents");
    let skill_home = home.join(".gemini/config/skills");
    let foreign = home.join(".agents/skills");
    let library = agents_home.join("skills");
    let checkout = root.join("checkout");
    let external_project_skills = root.join("external-proj");
    let write_skill = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\ndescription: Skill.\n---\n").unwrap();
    };
    std::fs::create_dir_all(&skill_home).unwrap();
    std::fs::create_dir_all(&rimz_home).unwrap();
    std::fs::create_dir_all(&agents_home).unwrap();
    std::fs::create_dir_all(checkout.join(".agents/skills")).unwrap();

    write_skill(&foreign.join("commit"));
    write_skill(&foreign.join("rebase"));
    std::fs::create_dir_all(foreign.join("_shared")).unwrap();
    std::fs::write(foreign.join("_shared/helper.sh"), "#!/bin/sh\n").unwrap();
    std::os::unix::fs::symlink("../../../.agents/skills/commit", skill_home.join("commit"))
        .unwrap();
    std::os::unix::fs::symlink(foreign.join("rebase"), skill_home.join("rebase")).unwrap();
    std::os::unix::fs::symlink(
        "../../../.agents/skills/_shared",
        skill_home.join("_shared"),
    )
    .unwrap();

    write_skill(&home.join("home-skill"));
    write_skill(&rimz_home.join("rimz-root-skill"));
    write_skill(&agents_home.join("agents-root-skill"));
    std::os::unix::fs::symlink("../../../home-skill", skill_home.join("home-skill")).unwrap();
    std::os::unix::fs::symlink(
        rimz_home.join("rimz-root-skill"),
        skill_home.join("rimz-root-skill"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        agents_home.join("agents-root-skill"),
        skill_home.join("agents-root-skill"),
    )
    .unwrap();

    write_skill(&library.join("rimz-lsp"));
    write_skill(&library.join("rimz-teams"));
    std::os::unix::fs::symlink(library.join("rimz-lsp"), skill_home.join("rimz-lsp")).unwrap();

    write_skill(&external_project_skills.join("proj-ext"));
    std::os::unix::fs::symlink(
        external_project_skills.join("proj-ext"),
        checkout.join(".agents/skills/proj-ext"),
    )
    .unwrap();

    let state = root.join("state");
    let runtime = root.join("runtime");
    let shared = root.join("shared");
    for path in [&state, &runtime, &shared] {
        std::fs::create_dir_all(path).unwrap();
    }
    let roots = [state.clone(), runtime.clone(), shared.clone()];
    let env = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), rimz_home.display().to_string()),
        (
            "RIMZ_AGENTS_HOME".to_owned(),
            agents_home.display().to_string(),
        ),
    ]);
    let chain = SkillChain::from_home(&agents_home);

    let mut actual_by_isolation = Vec::new();
    for isolation in [Isolation::Host, Isolation::Scoped, Isolation::Sandbox] {
        let mut args = Vec::new();
        let mut artifact = None;
        agy_settings((&checkout, &root), &mut args, &mut artifact, |r| {
            r.login_env = &env;
            r.skill_home = Some(&skill_home);
            r.skill_chain = Some(&chain);
            r.permission_roots = Some(&roots);
            r.isolation = isolation;
        })
        .unwrap();
        let doc: Value = serde_json::from_str(&args[1]).unwrap();
        actual_by_isolation.push((isolation, doc));
    }
    let expected_doc = json!({
        "queuedMessages": "queue",
        "permissions": {
            "allow": [
                format!("write_file({})", state.display()),
                format!("write_file({})", runtime.display()),
                format!("write_file({})", shared.display()),
                format!("read_file({})", library.display()),
                format!("read_file({})", foreign.display()),
            ]
        }
    });
    let expected_by_isolation: Vec<_> = [Isolation::Host, Isolation::Scoped, Isolation::Sandbox]
        .into_iter()
        .map(|isolation| (isolation, expected_doc.clone()))
        .collect();
    assert_eq!(actual_by_isolation, expected_by_isolation);

    let mut preflight_args = Vec::new();
    let mut preflight_artifact = None;
    agy_settings(
        (&checkout, &root),
        &mut preflight_args,
        &mut preflight_artifact,
        |r| {
            r.login_env = &env;
            r.skill_home = Some(&skill_home);
            r.skill_chain = Some(&chain);
            r.permission_roots = None;
        },
    )
    .unwrap();
    let preflight_doc: Value = serde_json::from_str(&preflight_args[1]).unwrap();
    assert_eq!(preflight_doc, json!({"queuedMessages": "queue"}));
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_skill_read_rules_skip_errors_and_symlinked_broad_parents() {
    use crate::agents::skills::SkillChain;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let dotfiles = root.join("dotfiles");
    let real_rimz = dotfiles.join("rimz");
    let rimz_link = home.join(".rimz");
    let state = root.join("state");
    let runtime = root.join("runtime");
    let shared = root.join("shared");
    for path in [&home, &real_rimz, &state, &runtime, &shared] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::os::unix::fs::symlink(&real_rimz, &rimz_link).unwrap();
    let roots = [state.clone(), runtime.clone(), shared.clone()];

    let env = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
    let write_rules = || {
        vec![
            format!("write_file({})", state.display()),
            format!("write_file({})", runtime.display()),
            format!("write_file({})", shared.display()),
        ]
    };

    let missing_home = home.join(".gemini/config/skills");
    let missing_chain = SkillChain::from_home(&rimz_link);
    let mut args = Vec::new();
    let mut artifact = None;
    agy_settings((&root, &root), &mut args, &mut artifact, |r| {
        r.login_env = &env;
        r.skill_home = Some(&missing_home);
        r.skill_chain = Some(&missing_chain);
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&args[1]).unwrap(),
        json!({"queuedMessages": "queue", "permissions": {"allow": write_rules()}})
    );

    let control_agents = root.join("control-agents");
    let control_library = control_agents.join("skills");
    std::fs::create_dir_all(control_library.join("valid")).unwrap();
    std::fs::write(
        control_library.join("valid/SKILL.md"),
        "---\ndescription: Valid.\n---\n",
    )
    .unwrap();
    let control_chain = SkillChain::from_home(&control_agents);
    let mut control_args = Vec::new();
    agy_settings((&root, &root), &mut control_args, &mut None, |r| {
        r.login_env = &env;
        r.skill_home = None;
        r.skill_chain = Some(&control_chain);
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    let mut expected_control = write_rules();
    expected_control.push(format!("read_file({})", control_library.display()));
    assert_eq!(
        serde_json::from_str::<Value>(&control_args[1]).unwrap(),
        json!({"queuedMessages": "queue", "permissions": {"allow": expected_control}})
    );

    let broken_root = root.join("broken-skills");
    std::fs::create_dir_all(broken_root.join("loop")).unwrap();
    std::os::unix::fs::symlink(
        broken_root.join("loop/SKILL.md"),
        broken_root.join("loop/SKILL.md"),
    )
    .unwrap();
    let mut args = Vec::new();
    let mut artifact = None;
    agy_settings((&root, &root), &mut args, &mut artifact, |r| {
        r.login_env = &env;
        r.skill_home = Some(&broken_root);
        r.skill_chain = Some(&control_chain);
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&args[1]).unwrap(),
        json!({"queuedMessages": "queue", "permissions": {"allow": write_rules()}})
    );

    let stray = dotfiles.join("stray");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("SKILL.md"), "---\ndescription: Stray.\n---\n").unwrap();
    let agents_skills = home.join(".agents/skills");
    std::fs::create_dir_all(agents_skills.join("commit")).unwrap();
    std::fs::write(
        agents_skills.join("commit/SKILL.md"),
        "---\ndescription: Commit.\n---\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&stray, agents_skills.join("stray")).unwrap();
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::os::unix::fs::symlink(&agents_skills, &missing_home).unwrap();

    let mut args = Vec::new();
    let mut artifact = None;
    agy_settings((&root, &root), &mut args, &mut artifact, |r| {
        r.login_env = &env;
        r.skill_home = Some(&missing_home);
        r.skill_chain = Some(&missing_chain);
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    let mut expected_without_saved = write_rules();
    expected_without_saved.push(format!("read_file({})", agents_skills.display()));
    assert_eq!(
        serde_json::from_str::<Value>(&args[1]).unwrap(),
        json!({"queuedMessages": "queue", "permissions": {"allow": expected_without_saved}})
    );

    std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
    std::fs::write(
        home.join(".gemini/antigravity-cli/settings.json"),
        json!({
            "permissions": {
                "allow": [format!("read_file({})", agents_skills.display())]
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut args = Vec::new();
    let mut artifact = None;
    agy_settings((&root, &root), &mut args, &mut artifact, |r| {
        r.login_env = &env;
        r.skill_home = Some(&missing_home);
        r.skill_chain = Some(&missing_chain);
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    let mut expected_allow = vec![format!("read_file({})", agents_skills.display())];
    expected_allow.extend(write_rules());
    assert_eq!(
        serde_json::from_str::<Value>(&args[1]).unwrap(),
        json!({"queuedMessages": "queue", "permissions": {"allow": expected_allow}})
    );
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_skill_read_rules_include_symlink_hop_folders() {
    use crate::agents::skills::SkillChain;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let rimz_home = root.join("rimz");
    let state = root.join("state");
    let runtime = root.join("runtime");
    let shared = root.join("shared");
    for path in [&home, &rimz_home, &state, &runtime, &shared] {
        std::fs::create_dir_all(path).unwrap();
    }
    let roots = [state.clone(), runtime.clone(), shared.clone()];
    let write_skill = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\ndescription: Skill.\n---\n").unwrap();
    };
    let read_rules = |skill_home: &Path, chain: Option<&SkillChain>, env: &BTreeMap<_, _>| {
        let mut args = Vec::new();
        agy_settings((&root, &root), &mut args, &mut None, |r| {
            r.login_env = env;
            r.skill_home = Some(skill_home);
            r.skill_chain = chain;
            r.permission_roots = Some(&roots);
        })
        .unwrap();
        let doc: Value = serde_json::from_str(&args[1]).unwrap();
        let allow: Vec<String> = doc["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap().to_owned())
            .collect();
        let writes: Vec<&String> = allow
            .iter()
            .filter(|rule| rule.starts_with("write_file("))
            .collect();
        assert_eq!(writes.len(), 3, "no skill write_file rule: {allow:?}");
        allow
            .into_iter()
            .filter(|rule| rule.starts_with("read_file("))
            .collect::<Vec<_>>()
    };

    let env = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), rimz_home.display().to_string()),
    ]);

    let skill_home_1 = home.join("case1/.gemini/config/skills");
    let real_pack = root.join("real-pack");
    let packs_entry = root.join("packs/entry");
    std::fs::create_dir_all(&skill_home_1).unwrap();
    std::fs::create_dir_all(packs_entry.parent().unwrap()).unwrap();
    write_skill(&real_pack.join("skills/s"));
    std::os::unix::fs::symlink(&real_pack, &packs_entry).unwrap();
    std::os::unix::fs::symlink(packs_entry.join("skills/s"), skill_home_1.join("s")).unwrap();

    let skill_home_2 = home.join(".gemini/config/skills");
    let real_agents = root.join("dotfiles/agents");
    std::fs::create_dir_all(&skill_home_2).unwrap();
    write_skill(&real_agents.join("skills/rel"));
    std::os::unix::fs::symlink(&real_agents, home.join(".agents")).unwrap();
    std::os::unix::fs::symlink("../../../.agents/skills/rel", skill_home_2.join("rel")).unwrap();
    let plain_skills = home.join("plain-skills");
    write_skill(&plain_skills.join("plain"));
    std::os::unix::fs::symlink("../../../plain-skills/plain", skill_home_2.join("plain")).unwrap();

    let agents_home = root.join("agents");
    let chain_pack = root.join("chain-pack");
    std::fs::create_dir_all(&agents_home).unwrap();
    write_skill(&chain_pack.join("skills/pack-skill"));
    std::fs::write(
        chain_pack.join("rimz-packs.toml"),
        "[[pack]]\nname = 'demo'\ndescription = 'Skills'\npath = '.'\n",
    )
    .unwrap();
    crate::packs::install(&agents_home, &chain_pack).unwrap();
    let entry = crate::packs::Record::read(&agents_home).unwrap().sources[0]
        .entry
        .clone();
    let chain = SkillChain::from_home(&agents_home);
    let skill_home_3 = home.join("case3/.gemini/config/skills");
    std::fs::create_dir_all(&skill_home_3).unwrap();
    let chain_hop_dir = agents_home.join("packs").join(&entry).join("skills");

    let actual_case3_before = read_rules(&skill_home_3, Some(&chain), &env);
    std::os::unix::fs::symlink(
        chain_hop_dir.join("pack-skill"),
        skill_home_3.join("pack-skill"),
    )
    .unwrap();
    let actual_case3_after = read_rules(&skill_home_3, Some(&chain), &env);

    let sorted = |mut rules: Vec<String>| {
        rules.sort();
        rules
    };
    let actual = vec![
        ("pack-style hop", read_rules(&skill_home_1, None, &env)),
        (
            "relative symlinked hop + plain",
            read_rules(&skill_home_2, None, &env),
        ),
        ("chain pack before host link", actual_case3_before),
        ("chain pack after host link", actual_case3_after),
    ];
    let expected = vec![
        (
            "pack-style hop",
            sorted(vec![
                format!("read_file({})", packs_entry.join("skills").display()),
                format!("read_file({})", real_pack.join("skills").display()),
            ]),
        ),
        (
            "relative symlinked hop + plain",
            sorted(vec![
                format!("read_file({})", home.join(".agents/skills").display()),
                format!("read_file({})", real_agents.join("skills").display()),
                format!("read_file({})", plain_skills.display()),
            ]),
        ),
        (
            "chain pack before host link",
            sorted(vec![
                format!("read_file({})", chain_hop_dir.display()),
                format!("read_file({})", chain_pack.join("skills").display()),
            ]),
        ),
        (
            "chain pack after host link",
            sorted(vec![
                format!("read_file({})", chain_hop_dir.display()),
                format!("read_file({})", chain_pack.join("skills").display()),
            ]),
        ),
    ];
    assert_eq!(actual, expected);
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_skill_read_rules_block_accounts_credentials_and_dot_agents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state = root.join("state");
    let runtime = root.join("runtime");
    let shared = root.join("shared");
    for path in [&state, &runtime, &shared] {
        std::fs::create_dir_all(path).unwrap();
    }
    let roots = [state.clone(), runtime.clone(), shared.clone()];
    let write_skill = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\ndescription: Skill.\n---\n").unwrap();
    };
    let read_rules = |skill_home: &Path, env: &BTreeMap<String, String>| {
        let mut args = Vec::new();
        agy_settings((&root, &root), &mut args, &mut None, |r| {
            r.login_env = env;
            r.skill_home = Some(skill_home);
            r.skill_chain = None;
            r.permission_roots = Some(&roots);
        })
        .unwrap();
        let doc: Value = serde_json::from_str(&args[1]).unwrap();
        doc["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap().to_owned())
            .filter(|rule| rule.starts_with("read_file("))
            .collect::<Vec<_>>()
    };

    let home = root.join("home");
    let rimz_home = root.join("rimz");
    let skill_home = home.join(".gemini/config/skills");
    std::fs::create_dir_all(&skill_home).unwrap();
    let env = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), rimz_home.display().to_string()),
    ]);

    let link_case = |name: &str, target: &Path| {
        let case_root = root.join("cases").join(name);
        std::fs::create_dir_all(&case_root).unwrap();
        std::os::unix::fs::symlink(target, case_root.join("s")).unwrap();
        read_rules(&case_root, &env)
    };

    let accounts = rimz_home.join("accounts");
    let accounts_kind = accounts.join("antigravity");
    let accounts_named = accounts_kind.join("work");
    write_skill(&accounts.join("s0"));
    write_skill(&accounts_kind.join("s1"));
    write_skill(&accounts_named.join("s2"));

    let hop_to_accounts = root.join("hop-to-accounts");
    std::os::unix::fs::symlink(&accounts_named, &hop_to_accounts).unwrap();

    let safe_skills = root.join("safe-skills");
    write_skill(&safe_skills.join("escaped"));
    std::os::unix::fs::symlink(safe_skills.join("escaped"), accounts_named.join("escaped"))
        .unwrap();

    let dot_agents = home.join(".agents");
    write_skill(&dot_agents.join("s-dot-agents"));
    let good_skills = dot_agents.join("skills");
    write_skill(&good_skills.join("good"));

    let default_cred_home = home.join(".gemini/antigravity-cli");
    write_skill(&default_cred_home.join("s-cred"));
    write_skill(&home.join(".gemini/s-gemini-root"));

    let rimz_sym = root.join("rimz-sym");
    let vault = root.join("vault");
    let vault_accounts = vault.join("accounts");
    std::fs::create_dir_all(&rimz_sym).unwrap();
    write_skill(&vault_accounts.join("antigravity/work/s-vault"));
    write_skill(&vault.join("s-vault-parent"));
    std::os::unix::fs::symlink(&vault_accounts, rimz_sym.join("accounts")).unwrap();
    let env_sym = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), rimz_sym.display().to_string()),
    ]);
    let case_sym_inside = root.join("cases/sym-inside");
    std::fs::create_dir_all(&case_sym_inside).unwrap();
    std::os::unix::fs::symlink(
        vault_accounts.join("antigravity/work/s-vault"),
        case_sym_inside.join("s"),
    )
    .unwrap();
    let case_sym_parent = root.join("cases/sym-parent");
    std::fs::create_dir_all(&case_sym_parent).unwrap();
    std::os::unix::fs::symlink(vault.join("s-vault-parent"), case_sym_parent.join("s")).unwrap();

    let real_home_c = root.join("real-home-c");
    let link_home_c = root.join("link-home-c");
    write_skill(&real_home_c.join(".agents/s-c"));
    std::os::unix::fs::symlink(&real_home_c, &link_home_c).unwrap();
    let env_c = BTreeMap::from([("HOME".to_owned(), link_home_c.display().to_string())]);
    let case_sym_dot_agents = root.join("cases/sym-dot-agents");
    std::fs::create_dir_all(&case_sym_dot_agents).unwrap();
    std::os::unix::fs::symlink(
        link_home_c.join(".agents/s-c"),
        case_sym_dot_agents.join("s"),
    )
    .unwrap();

    let custom_standalone = root.join("custom-standalone");
    write_skill(&custom_standalone.join("s-standalone"));
    write_skill(&custom_standalone.join("nested/s-nested"));
    let env_standalone = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), rimz_home.display().to_string()),
        (
            "RIMZ_ANTIGRAVITY_HOME".to_owned(),
            custom_standalone.display().to_string(),
        ),
    ]);
    let case_standalone = root.join("cases/custom-standalone");
    std::fs::create_dir_all(&case_standalone).unwrap();
    std::os::unix::fs::symlink(
        custom_standalone.join("s-standalone"),
        case_standalone.join("s1"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        custom_standalone.join("nested/s-nested"),
        case_standalone.join("s2"),
    )
    .unwrap();

    let custom_shared = root.join("custom-shared");
    write_skill(&custom_shared.join("s-shared"));
    let env_shared = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), rimz_home.display().to_string()),
        (
            "RIMZ_ANTIGRAVITY_LOGIN_HOME".to_owned(),
            custom_shared.display().to_string(),
        ),
    ]);
    let case_shared = root.join("cases/custom-shared");
    std::fs::create_dir_all(&case_shared).unwrap();
    std::os::unix::fs::symlink(custom_shared.join("s-shared"), case_shared.join("s")).unwrap();

    let actual = vec![
        ("accounts", link_case("accounts", &accounts.join("s0"))),
        (
            "accounts/<kind>",
            link_case("accounts-kind", &accounts_kind.join("s1")),
        ),
        (
            "accounts/<kind>/<name>",
            link_case("accounts-named", &accounts_named.join("s2")),
        ),
        (
            "hop resolving into accounts",
            link_case("hop-into-accounts", &hop_to_accounts.join("s2")),
        ),
        (
            "hop written inside accounts linking to safe dir",
            link_case("hop-written-in-accounts", &accounts_named.join("escaped")),
        ),
        (
            "symlinked accounts descendant",
            read_rules(&case_sym_inside, &env_sym),
        ),
        (
            "symlinked accounts parent",
            read_rules(&case_sym_parent, &env_sym),
        ),
        (
            "$HOME/.agents",
            link_case("dot-agents", &dot_agents.join("s-dot-agents")),
        ),
        (
            "symlinked $HOME/.agents",
            read_rules(&case_sym_dot_agents, &env_c),
        ),
        (
            "default credential home",
            link_case("default-cred", &default_cred_home.join("s-cred")),
        ),
        (
            "parent of default credential home",
            link_case("default-cred-parent", &home.join(".gemini/s-gemini-root")),
        ),
        (
            "custom RIMZ_ANTIGRAVITY_HOME",
            read_rules(&case_standalone, &env_standalone),
        ),
        (
            "custom RIMZ_ANTIGRAVITY_LOGIN_HOME",
            read_rules(&case_shared, &env_shared),
        ),
        (
            "positive control $HOME/.agents/skills",
            link_case("good-skills", &good_skills.join("good")),
        ),
    ];
    let expected = vec![
        ("accounts", Vec::new()),
        ("accounts/<kind>", Vec::new()),
        ("accounts/<kind>/<name>", Vec::new()),
        ("hop resolving into accounts", Vec::new()),
        (
            "hop written inside accounts linking to safe dir",
            vec![format!("read_file({})", safe_skills.display())],
        ),
        ("symlinked accounts descendant", Vec::new()),
        ("symlinked accounts parent", Vec::new()),
        ("$HOME/.agents", Vec::new()),
        ("symlinked $HOME/.agents", Vec::new()),
        ("default credential home", Vec::new()),
        ("parent of default credential home", Vec::new()),
        ("custom RIMZ_ANTIGRAVITY_HOME", Vec::new()),
        ("custom RIMZ_ANTIGRAVITY_LOGIN_HOME", Vec::new()),
        (
            "positive control $HOME/.agents/skills",
            vec![format!("read_file({})", good_skills.display())],
        ),
    ];
    assert_eq!(actual, expected);
}

#[cfg(unix)]
#[test]
fn configure_launch_settings_skill_read_rules_protect_process_rimz_home_under_login_env_override() {
    if std::env::var_os("RIMZ_TEST_AGY_PROCESS_RIMZ_HOME").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agents::adapters::antigravity::tests::configure_launch_settings_skill_read_rules_protect_process_rimz_home_under_login_env_override",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", dir.path().join("process-rimz"))
            .env("RIMZ_TEST_AGY_PROCESS_RIMZ_HOME", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let process_rimz = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(&process_rimz).unwrap();
    let process_rimz = process_rimz.canonicalize().unwrap();

    let home = root.join("home");
    let override_rimz = root.join("override-rimz");
    let skill_home = home.join(".gemini/config/skills");
    let good = home.join(".agents/skills");
    for path in [&skill_home, &override_rimz] {
        std::fs::create_dir_all(path).unwrap();
    }
    let write_skill = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\ndescription: Skill.\n---\n").unwrap();
    };
    write_skill(&process_rimz.join("root-skill"));
    write_skill(&process_rimz.join("accounts/antigravity/work/secret-skill"));
    write_skill(&good.join("good-skill"));
    std::os::unix::fs::symlink(
        process_rimz.join("root-skill"),
        skill_home.join("root-skill"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        process_rimz.join("accounts/antigravity/work/secret-skill"),
        skill_home.join("secret-skill"),
    )
    .unwrap();
    std::os::unix::fs::symlink(good.join("good-skill"), skill_home.join("good-skill")).unwrap();

    let env = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("RIMZ_HOME".to_owned(), override_rimz.display().to_string()),
    ]);
    let state = root.join("state");
    let runtime = root.join("runtime");
    let shared = root.join("shared");
    for path in [&state, &runtime, &shared] {
        std::fs::create_dir_all(path).unwrap();
    }
    let roots = [state, runtime, shared];
    let mut args = Vec::new();
    agy_settings((&root, &root), &mut args, &mut None, |r| {
        r.login_env = &env;
        r.skill_home = Some(&skill_home);
        r.skill_chain = None;
        r.permission_roots = Some(&roots);
    })
    .unwrap();
    let doc: Value = serde_json::from_str(&args[1]).unwrap();
    let read_rules: Vec<String> = doc["permissions"]["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry.as_str().unwrap().to_owned())
        .filter(|rule| rule.starts_with("read_file("))
        .collect();
    assert_eq!(read_rules, vec![format!("read_file({})", good.display())]);
}

#[test]
fn decode_hook_reads_antigravity_home_from_passed_login_env() {
    let homes = crate::agents::testkit::AccountHomes::new("RIMZ_ANTIGRAVITY_HOME");
    let id = "11111111-1111-4111-8111-111111111111";
    let step = |prompt| {
        format!(
            "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"2026-11-24T15:45:46Z\",\"content\":\"<USER_REQUEST>\\n{prompt}\\n</USER_REQUEST>\"}}\n"
        )
    };
    write_transcript_named(
        &homes.ambient,
        id,
        "transcript_full.jsonl",
        &step("ambient prompt"),
    );
    let named_path = write_transcript_named(
        &homes.named,
        id,
        "transcript_full.jsonl",
        &step("named prompt"),
    );

    let decoded = AntigravityAdapter
        .decode_hook(
            "PreInvocation",
            &json!({
                "conversationId": id,
                "workspacePaths": ["/workspace/project"],
                "invocationNum": 0,
                "transcriptPath": named_path,
            }),
            &homes.named_env,
        )
        .unwrap();
    assert_eq!(
        decoded.lifecycle().and_then(|obs| obs.prompt.as_deref()),
        Some("named prompt")
    );
}

mod pane {
    use super::*;
    use crate::agents::capabilities::SessionCapability as _;
    use crate::agents::local_session_cache::testkit;
    use crate::agents::session::{NamedSession, PaneSessionDemand, PaneSessionNeed};
    use std::collections::BTreeMap;

    const OWNER: &str = "11111111-1111-4111-8111-111111111111";
    const RECENT: &str = "22222222-2222-4222-8222-222222222222";
    const NEXT: &str = "33333333-3333-4333-8333-333333333333";

    fn named(ids: &[&str]) -> Vec<NamedSession> {
        ids.iter()
            .map(|id| NamedSession {
                id: AgentSessionId::from(*id),
                transcript_path: None,
            })
            .collect()
    }

    fn demand_for(
        workspace: &str,
        own: &[&str],
        named_ids: &[&str],
        recorded: &[&str],
        since: Option<&str>,
    ) -> PaneSessionDemand {
        PaneSessionDemand {
            workspace: PathBuf::from(workspace),
            panes: vec![PaneSessionNeed {
                own: named(own),
                named: named(named_ids),
                fresh_since: since.map(|at| at.parse().unwrap()),
            }],
            recorded: named(recorded),
        }
    }

    fn write_conversation(
        home: &Path,
        id: &str,
        basename: &str,
        created: &str,
        activity: &str,
        prompt: &str,
    ) -> PathBuf {
        let body = format!(
            "{}\n{}\n",
            user_record(0, created, prompt),
            planner_record(1, activity, None),
        );
        write_transcript_named(home, id, basename, &body)
    }

    fn write_index(home: &Path, entries: &[(&str, &str)]) {
        std::fs::create_dir_all(home.join("cache")).unwrap();
        let map: BTreeMap<&str, &str> = entries.iter().copied().collect();
        std::fs::write(
            home.join("cache/last_conversations.json"),
            serde_json::to_vec(&map).unwrap(),
        )
        .unwrap();
    }

    fn ids(found: &[LocalSessionObservation]) -> Vec<String> {
        let mut ids: Vec<_> = found.iter().map(|row| row.session_id.to_string()).collect();
        ids.sort();
        ids
    }

    fn set_mtime_secs(path: &Path, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
            )
            .unwrap();
    }

    #[test]
    fn pane_warm_work_is_independent_of_history_for_settled_and_open_windows() {
        let mut actual = Vec::new();
        for history in [50, 500] {
            let temp = tempfile::tempdir().unwrap();
            for index in 0..history {
                write_conversation(
                    temp.path(),
                    &format!("{index:08x}-aaaa-4aaa-8aaa-{index:012x}"),
                    "transcript_full.jsonl",
                    "2024-01-01T00:00:00Z",
                    "2024-01-01T00:01:00Z",
                    "history prompt",
                );
            }
            write_conversation(
                temp.path(),
                OWNER,
                "transcript_full.jsonl",
                "2024-01-01T00:00:00Z",
                "2024-01-01T00:01:00Z",
                "owner prompt",
            );
            write_conversation(
                temp.path(),
                RECENT,
                "transcript_full.jsonl",
                "2025-01-02T00:00:00Z",
                "2025-01-02T00:01:00Z",
                "recent prompt",
            );
            write_index(temp.path(), &[("/workspace/project", RECENT)]);

            for open in [false, true] {
                let mut demand = demand_for(
                    "/workspace/project",
                    &[OWNER],
                    &[],
                    &[],
                    Some("2025-01-01T00:00:00Z"),
                );
                if open {
                    demand.panes.push(PaneSessionNeed {
                        own: Vec::new(),
                        named: Vec::new(),
                        fresh_since: Some("2025-01-01T00:00:00Z".parse().unwrap()),
                    });
                }
                let mut cache = session::PaneDiscoveryCacheHarness::new();
                let now = Instant::now();
                cache.refresh(temp.path(), std::slice::from_ref(&demand), now);
                let before = testkit::read_counts();
                let found = cache.refresh(temp.path(), &[demand], now);
                let after = testkit::read_counts();
                actual.push((
                    history,
                    open,
                    ids(&found),
                    (after.0 - before.0, after.1 - before.1, after.2 - before.2),
                ));
            }
        }
        let mut expected = Vec::new();
        for history in [50, 500] {
            expected.push((history, false, vec![OWNER.to_owned()], (7, 0, 0)));
            expected.push((
                history,
                true,
                vec![OWNER.to_owned(), RECENT.to_owned()],
                (12, 0, 0),
            ));
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn pane_window_reopen_keeps_learned_history() {
        let temp = tempfile::tempdir().unwrap();
        for index in 0..50 {
            write_conversation(
                temp.path(),
                &format!("{index:08x}-aaaa-4aaa-8aaa-{index:012x}"),
                "transcript_full.jsonl",
                "2024-01-01T00:00:00Z",
                "2024-01-01T00:01:00Z",
                "history",
            );
        }
        let owner_path = write_conversation(
            temp.path(),
            OWNER,
            "transcript_full.jsonl",
            "2025-01-02T00:00:00Z",
            "2025-01-02T00:01:00Z",
            "owner v1",
        );
        let index_path = temp.path().join("cache/last_conversations.json");
        write_index(temp.path(), &[("/workspace/project", OWNER)]);
        set_mtime_secs(&index_path, 1_700_000_000);

        let now = Instant::now();
        let mut cache = session::PaneDiscoveryCacheHarness::new();
        let open = demand_for(
            "/workspace/project",
            &[],
            &[],
            &[],
            Some("2025-01-02T00:00:00Z"),
        );
        assert_eq!(ids(&cache.refresh(temp.path(), &[open], now)), [OWNER]);

        let settled = demand_for(
            "/workspace/project",
            &[OWNER],
            &[],
            &[],
            Some("2025-01-02T00:00:00Z"),
        );
        for _ in 0..2 {
            let before = testkit::read_counts();
            assert_eq!(
                ids(&cache.refresh(temp.path(), std::slice::from_ref(&settled), now)),
                [OWNER]
            );
            let after = testkit::read_counts();
            assert_eq!((after.1 - before.1, after.2 - before.2), (0, 0));
        }

        write_conversation(
            temp.path(),
            RECENT,
            "transcript_full.jsonl",
            "2025-01-03T00:00:00Z",
            "2025-01-03T00:01:00Z",
            "recent",
        );
        write_index(temp.path(), &[("/workspace/project", RECENT)]);
        set_mtime_secs(&index_path, 1_700_000_001);
        let reopen = demand_for(
            "/workspace/project",
            &[],
            &[],
            &[],
            Some("2025-01-03T00:00:00Z"),
        );
        let before = testkit::read_counts();
        assert_eq!(
            ids(&cache.refresh(temp.path(), std::slice::from_ref(&reopen), now)),
            [RECENT]
        );
        let after = testkit::read_counts();
        assert_eq!(after.1 - before.1, 0, "no directory listing on reopen");
        assert_eq!(
            after.2 - before.2,
            1,
            "only the new index-current conversation is read"
        );

        let before = testkit::read_counts();
        assert_eq!(ids(&cache.refresh(temp.path(), &[settled], now)), [OWNER]);
        let after = testkit::read_counts();
        assert_eq!(
            (after.1 - before.1, after.2 - before.2),
            (0, 0),
            "previously learned history stays warm across window reopen"
        );

        std::fs::remove_file(&owner_path).unwrap();
        let mut combined = demand_for(
            "/workspace/project",
            &[OWNER],
            &[],
            &[],
            Some("2025-01-03T00:00:00Z"),
        );
        combined.panes.push(PaneSessionNeed {
            own: Vec::new(),
            named: Vec::new(),
            fresh_since: Some("2025-01-03T00:00:00Z".parse().unwrap()),
        });
        let before = testkit::read_counts();
        assert_eq!(
            ids(&cache.refresh(temp.path(), std::slice::from_ref(&combined), now)),
            [RECENT]
        );
        let after = testkit::read_counts();
        assert_eq!((after.1 - before.1, after.2 - before.2), (0, 0));

        write_conversation(
            temp.path(),
            OWNER,
            "transcript_full.jsonl",
            "2025-01-03T00:02:00Z",
            "2025-01-03T00:03:00Z",
            "owner v2",
        );
        let before = testkit::read_counts();
        let found = cache.refresh(temp.path(), &[combined], now);
        let after = testkit::read_counts();
        assert_eq!(ids(&found), [OWNER, RECENT]);
        assert_eq!(
            (after.1 - before.1, after.2 - before.2),
            (0, 1),
            "recreating OWNER refolds only OWNER"
        );
        let owner_row = found.iter().find(|row| row.session_id == OWNER).unwrap();
        assert_eq!(
            local_state(owner_row).latest_prompt.as_deref(),
            Some("owner v2")
        );
    }

    #[test]
    fn pane_workspace_changes_keep_the_account_history_warm() {
        let temp = tempfile::tempdir().unwrap();
        write_conversation(
            temp.path(),
            OWNER,
            "transcript_full.jsonl",
            "2025-01-02T00:00:00Z",
            "2025-01-02T00:01:00Z",
            "workspace a",
        );
        write_conversation(
            temp.path(),
            RECENT,
            "transcript_full.jsonl",
            "2025-01-02T00:00:00Z",
            "2025-01-02T00:01:00Z",
            "workspace b",
        );
        write_index(
            temp.path(),
            &[("/workspace/a", OWNER), ("/workspace/b", RECENT)],
        );
        let env = BTreeMap::from([(
            session::HOME_ENV.to_owned(),
            temp.path().display().to_string(),
        )]);
        let first = demand_for("/workspace/a", &[OWNER], &[], &[], None);
        let second = demand_for("/workspace/b", &[RECENT], &[], &[], None);

        let found = AntigravityAdapter
            .discover_pane_sessions(std::slice::from_ref(&first), &env, Timestamp::now())
            .unwrap();
        assert_eq!(ids(&found), [OWNER]);

        let before = testkit::read_counts();
        let found = AntigravityAdapter
            .discover_pane_sessions(&[first.clone(), second.clone()], &env, Timestamp::now())
            .unwrap();
        let after = testkit::read_counts();
        assert_eq!(ids(&found), [OWNER, RECENT]);
        assert_eq!(after.1 - before.1, 0);
        assert_eq!(
            after.2 - before.2,
            1,
            "only workspace B's conversation is read"
        );

        let before = testkit::read_counts();
        let found = AntigravityAdapter
            .discover_pane_sessions(std::slice::from_ref(&first), &env, Timestamp::now())
            .unwrap();
        let after = testkit::read_counts();
        assert_eq!(ids(&found), [OWNER]);
        assert_eq!((after.1 - before.1, after.2 - before.2), (0, 0));

        let before = testkit::read_counts();
        let found = AntigravityAdapter
            .discover_pane_sessions(&[first, second], &env, Timestamp::now())
            .unwrap();
        let after = testkit::read_counts();
        assert_eq!(ids(&found), [OWNER, RECENT]);
        assert_eq!(
            (after.1 - before.1, after.2 - before.2),
            (0, 0),
            "re-adding workspace B reuses warm account history"
        );
    }

    #[test]
    fn pane_named_paths_match_full_scan_and_enforce_isolation_and_promotion() {
        let temp = tempfile::tempdir().unwrap();
        let project = "/workspace/project";
        let other = "/workspace/other";

        let owner_full = write_conversation(
            temp.path(),
            OWNER,
            "transcript_full.jsonl",
            AT_09,
            AT_09,
            "full prompt",
        );
        write_conversation(
            temp.path(),
            OWNER,
            "transcript.jsonl",
            AT_09,
            AT_09,
            "legacy prompt",
        );
        let recent_fallback = write_conversation(
            temp.path(),
            RECENT,
            "transcript.jsonl",
            AT_10,
            AT_10,
            "fallback prompt",
        );
        let next_full = write_conversation(
            temp.path(),
            NEXT,
            "transcript_full.jsonl",
            AT_11,
            AT_11,
            "recorded prompt",
        );
        write_index(temp.path(), &[(project, OWNER), (other, NEXT)]);

        let project_demand = demand_for(
            project,
            &[OWNER],
            &[RECENT, OWNER],
            &[NEXT, OWNER],
            Some("2026-07-14T00:00:00Z"),
        );
        let other_demand = demand_for(other, &[], &[], &[NEXT], None);
        let demands = [project_demand, other_demand];
        let demanded_keys: std::collections::BTreeSet<(PathBuf, AgentSessionId)> = [
            (PathBuf::from(project), AgentSessionId::from(OWNER)),
            (PathBuf::from(project), AgentSessionId::from(RECENT)),
            (PathBuf::from(project), AgentSessionId::from(NEXT)),
            (PathBuf::from(other), AgentSessionId::from(NEXT)),
        ]
        .into_iter()
        .collect();
        let keyed = |rows: Vec<LocalSessionObservation>| {
            rows.into_iter()
                .filter(|row| {
                    demanded_keys.contains(&(row.workspace.clone(), row.session_id.clone()))
                })
                .map(|row| ((row.workspace.clone(), row.session_id.clone()), row))
                .collect::<BTreeMap<_, _>>()
        };

        let now = Instant::now();
        let mut full_cache = session::DiscoveryCacheHarness::new();
        let mut pane_cache = session::PaneDiscoveryCacheHarness::new();

        let full_before = testkit::read_counts();
        let full =
            keyed(full_cache.refresh(temp.path(), &[Path::new(project), Path::new(other)], now));
        let full_after = testkit::read_counts();
        assert_eq!(
            full_after.1 - full_before.1,
            1,
            "full scan must count its brain/ listing so pane zero-listing assertions catch regressions"
        );
        let pane_rows = pane_cache.refresh(temp.path(), &demands, now);
        assert_eq!(pane_rows.len(), 4, "one row per demanded (workspace, id)");
        let pane_map = keyed(pane_rows);
        assert_eq!(
            pane_map, full,
            "pane discovery must match full scan before backstop"
        );

        let owner_obs = &pane_map[&(PathBuf::from(project), AgentSessionId::from(OWNER))];
        assert_eq!(owner_obs.transcript_path, owner_full);
        assert_eq!(owner_obs.fresh_binding_at, Some(owner_obs.created_at));
        assert_eq!(
            local_state(owner_obs).latest_prompt.as_deref(),
            Some("full prompt")
        );

        let recent_obs = &pane_map[&(PathBuf::from(project), AgentSessionId::from(RECENT))];
        assert_eq!(recent_obs.transcript_path, recent_fallback);
        assert_eq!(recent_obs.fresh_binding_at, None);

        let next_in_project = &pane_map[&(PathBuf::from(project), AgentSessionId::from(NEXT))];
        assert_eq!(next_in_project.transcript_path, next_full);
        assert_eq!(next_in_project.fresh_binding_at, None);

        let next_in_other = &pane_map[&(PathBuf::from(other), AgentSessionId::from(NEXT))];
        assert_eq!(
            next_in_other.fresh_binding_at,
            Some(next_in_other.created_at),
            "recorded row gets fresh_binding_at iff index-current for its workspace"
        );

        let recent_promoted = write_conversation(
            temp.path(),
            RECENT,
            "transcript_full.jsonl",
            AT_10,
            AT_12,
            "promoted prompt",
        );
        let full_promoted =
            keyed(full_cache.refresh(temp.path(), &[Path::new(project), Path::new(other)], now));
        let pane_promoted = keyed(pane_cache.refresh(temp.path(), &demands, now));
        assert_eq!(pane_promoted, full_promoted);
        assert_eq!(
            pane_promoted[&(PathBuf::from(project), AgentSessionId::from(RECENT))].transcript_path,
            recent_promoted
        );

        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&owner_full)
                .unwrap(),
            "{}",
            user_record(5, "2026-07-13T23:25:00Z", "after backstop")
        )
        .unwrap();
        let after_backstop = now + Duration::from_secs(31);
        let full_after = keyed(full_cache.refresh(
            temp.path(),
            &[Path::new(project), Path::new(other)],
            after_backstop,
        ));
        let pane_after = keyed(pane_cache.refresh(temp.path(), &demands, after_backstop));
        assert_eq!(pane_after, full_after);
        assert_eq!(
            local_state(&pane_after[&(PathBuf::from(project), AgentSessionId::from(OWNER))])
                .latest_prompt
                .as_deref(),
            Some("after backstop")
        );

        let invalid = demand_for(
            project,
            &["../escape", "-flag", ""],
            &["nested/id"],
            &[".."],
            None,
        );
        let before = testkit::read_counts();
        assert!(
            pane_cache
                .refresh(temp.path(), &[invalid], after_backstop)
                .is_empty()
        );
        let after = testkit::read_counts();
        assert_eq!(
            (after.0 - before.0, after.1 - before.1, after.2 - before.2),
            (2, 0, 0)
        );

        let isolation = tempfile::tempdir().unwrap();
        let native_home = isolation.path().join(".gemini/antigravity-cli");
        let home_a = isolation.path().join("account-a");
        let home_b = isolation.path().join("account-b");
        let foreign_transcript = write_conversation(
            &home_a,
            OWNER,
            "transcript_full.jsonl",
            AT_09,
            AT_09,
            "account a",
        );
        let local_b = write_conversation(
            &home_b,
            RECENT,
            "transcript_full.jsonl",
            AT_10,
            AT_10,
            "account b",
        );
        write_conversation(
            &native_home,
            NEXT,
            "transcript_full.jsonl",
            AT_11,
            AT_11,
            "native account",
        );

        let mut hinted = demand_for(project, &[OWNER, RECENT], &[], &[], None);
        hinted.panes[0].own[0].transcript_path = Some(foreign_transcript.clone());
        hinted.panes[0].own[1].transcript_path = Some(PathBuf::from("../escape/transcript.jsonl"));
        let env_for = |account: &Path| {
            BTreeMap::from([
                ("HOME".to_owned(), isolation.path().display().to_string()),
                (session::HOME_ENV.to_owned(), account.display().to_string()),
            ])
        };
        let found_b = AntigravityAdapter
            .discover_pane_sessions(
                std::slice::from_ref(&hinted),
                &env_for(&home_b),
                Timestamp::now(),
            )
            .unwrap();
        assert_eq!(ids(&found_b), [RECENT]);
        assert_eq!(found_b[0].transcript_path, local_b);

        let missing_env = env_for(&isolation.path().join("missing-account"));
        let missing_found = AntigravityAdapter
            .discover_pane_sessions(
                &[demand_for(project, &[NEXT], &[], &[], None)],
                &missing_env,
                Timestamp::now(),
            )
            .unwrap();
        assert!(missing_found.is_empty());

        let demand_a = demand_for(project, &[OWNER], &[], &[], None);
        let demand_b = demand_for(project, &[RECENT], &[], &[], None);
        assert_eq!(
            ids(&AntigravityAdapter
                .discover_pane_sessions(
                    std::slice::from_ref(&demand_a),
                    &env_for(&home_a),
                    Timestamp::now()
                )
                .unwrap()),
            [OWNER]
        );
        assert_eq!(
            ids(&AntigravityAdapter
                .discover_pane_sessions(
                    std::slice::from_ref(&demand_b),
                    &env_for(&home_b),
                    Timestamp::now()
                )
                .unwrap()),
            [RECENT]
        );
        let before = testkit::read_counts();
        let warm_a = AntigravityAdapter
            .discover_pane_sessions(&[demand_a], &env_for(&home_a), Timestamp::now())
            .unwrap();
        let after = testkit::read_counts();
        assert_eq!(ids(&warm_a), [OWNER]);
        assert_eq!(warm_a[0].transcript_path, foreign_transcript);
        assert_eq!((after.1 - before.1, after.2 - before.2), (0, 0));

        #[cfg(unix)]
        {
            let sym_root = tempfile::tempdir().unwrap();
            let real_dir = sym_root.path().join("real");
            let real_file = write_conversation(
                &real_dir,
                OWNER,
                "transcript_full.jsonl",
                AT_09,
                AT_09,
                "real",
            );

            let sym_home = sym_root.path().join("sym-home");
            std::fs::create_dir_all(sym_home.join("brain")).unwrap();
            std::os::unix::fs::symlink(
                real_dir.join("brain").join(OWNER),
                sym_home.join("brain").join(OWNER),
            )
            .unwrap();
            let link_logs = sym_home
                .join("brain")
                .join(RECENT)
                .join(".system_generated/logs");
            std::fs::create_dir_all(&link_logs).unwrap();
            std::os::unix::fs::symlink(&real_file, link_logs.join("transcript_full.jsonl"))
                .unwrap();

            let mut sym_cache = session::PaneDiscoveryCacheHarness::new();
            assert!(
                sym_cache
                    .refresh(
                        &sym_home,
                        &[demand_for(project, &[OWNER, RECENT], &[], &[], None)],
                        Instant::now(),
                    )
                    .is_empty(),
                "symlinked session dirs and transcripts must be rejected"
            );

            let brain_swap = sym_root.path().join("brain-swap");
            write_conversation(
                &brain_swap,
                OWNER,
                "transcript_full.jsonl",
                AT_09,
                AT_09,
                "warm real",
            );
            let mut swap_cache = session::PaneDiscoveryCacheHarness::new();
            let req = demand_for(project, &[OWNER], &[], &[], None);
            assert_eq!(
                ids(&swap_cache.refresh(&brain_swap, std::slice::from_ref(&req), Instant::now())),
                [OWNER]
            );
            std::fs::remove_dir_all(brain_swap.join("brain")).unwrap();
            std::os::unix::fs::symlink(real_dir.join("brain"), brain_swap.join("brain")).unwrap();
            assert!(
                swap_cache
                    .refresh(&brain_swap, &[req], Instant::now())
                    .is_empty(),
                "symlinked brain/ must not serve warm cache entries"
            );
        }
    }

    #[test]
    fn pane_own_conversation_past_full_scan_cap_is_discovered() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Path::new("/workspace/project");

        let oldest = write_conversation(
            temp.path(),
            OWNER,
            "transcript_full.jsonl",
            "2024-01-01T00:00:00Z",
            "2024-01-01T00:01:00Z",
            "oldest own conversation",
        );
        set_mtime_secs(&oldest, 1_700_000_000);

        for index in 0..(session::MAX_DISCOVERED_SESSIONS + 8) {
            let path = write_conversation(
                temp.path(),
                &format!("{index:08x}-aaaa-4aaa-8aaa-{index:012x}"),
                "transcript_full.jsonl",
                "2025-01-01T00:00:00Z",
                "2025-01-01T00:01:00Z",
                "newer conversation",
            );
            set_mtime_secs(&path, 1_750_000_000 + index as u64);
        }

        let full = session::discover_under(temp.path(), workspace);
        assert_eq!(full.len(), session::MAX_DISCOVERED_SESSIONS);
        assert!(
            full.iter().all(|row| row.session_id != OWNER),
            "full scan must drop the oldest conversation past MAX_DISCOVERED_SESSIONS"
        );

        let mut cache = session::PaneDiscoveryCacheHarness::new();
        let found = cache.refresh(
            temp.path(),
            &[demand_for("/workspace/project", &[OWNER], &[], &[], None)],
            Instant::now(),
        );
        assert_eq!(ids(&found), [OWNER]);
        assert_eq!(found[0].transcript_path, oldest);
        assert_eq!(
            local_state(&found[0]).latest_prompt.as_deref(),
            Some("oldest own conversation")
        );
    }

    #[test]
    fn pane_open_window_omits_index_current_conversation_older_than_fresh_since() {
        let temp = tempfile::tempdir().unwrap();
        write_conversation(
            temp.path(),
            RECENT,
            "transcript_full.jsonl",
            "2025-01-01T00:00:00Z",
            "2025-01-02T00:05:00Z",
            "older than window",
        );
        write_index(temp.path(), &[("/workspace/project", RECENT)]);

        let now = Instant::now();
        let mut cache = session::PaneDiscoveryCacheHarness::new();
        let strictly_newer = demand_for(
            "/workspace/project",
            &[],
            &[],
            &[],
            Some("2025-01-02T00:00:00Z"),
        );
        let omitted = cache.refresh(temp.path(), &[strictly_newer], now);
        assert!(
            omitted.is_empty(),
            "index-current conversation created before fresh_since must not be emitted: {omitted:?}"
        );

        let inclusive = demand_for(
            "/workspace/project",
            &[],
            &[],
            &[],
            Some("2025-01-01T00:00:00Z"),
        );
        let included = cache.refresh(temp.path(), &[inclusive], now);
        assert_eq!(ids(&included), [RECENT]);
        assert_eq!(included[0].fresh_binding_at, Some(included[0].created_at));
    }
}

#[test]
fn child_stop_reports_native_child_outcome_and_root_clears_it() {
    use crate::agents::{AgentDefinition, SubagentOutcome};

    let definition = AgentDefinition::new(&AntigravityAdapter);
    let mut prior_child = crate::testkit::agent_state(
        "antigravity",
        "11111111-1111-4111-8111-111111111111",
        jiff::Timestamp::UNIX_EPOCH,
    );
    prior_child.parent_agent_id = Some(AgentSessionId::from("root-conv"));
    let prior_root = crate::testkit::agent_state(
        "antigravity",
        "11111111-1111-4111-8111-111111111111",
        jiff::Timestamp::UNIX_EPOCH,
    );

    for (reason, expected_errored, expected_outcome) in [
        ("NO_TOOL_CALL", false, Some(SubagentOutcome::Succeeded)),
        ("ERROR", true, Some(SubagentOutcome::Failed)),
        ("MAX_INVOCATIONS", true, Some(SubagentOutcome::Failed)),
        ("USER_CANCELED", false, Some(SubagentOutcome::Cancelled)),
        ("", false, None),
    ] {
        let payload = with(
            &hook_payload(),
            [
                ("terminationReason", json!(reason)),
                ("fullyIdle", json!(true)),
                ("error", json!("")),
            ],
        );
        let mut child_obs = hook_lifecycle(&AntigravityAdapter, "Stop", &payload);
        assert_eq!(
            child_obs.subagent_outcome, expected_outcome,
            "raw Stop {reason:?}"
        );
        child_obs.correlate_subagent(
            &definition,
            std::slice::from_ref(&prior_child),
            Path::new("/workspace"),
            false,
            BTreeMap::new,
        );
        assert_eq!(
            child_obs.signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "correlated child {reason:?}"
        );
        assert_eq!(
            child_obs.subagent_outcome, expected_outcome,
            "correlated child outcome {reason:?}"
        );

        let mut root_obs = hook_lifecycle(&AntigravityAdapter, "Stop", &payload);
        root_obs.correlate_subagent(
            &definition,
            std::slice::from_ref(&prior_root),
            Path::new("/workspace"),
            false,
            BTreeMap::new,
        );
        assert_eq!(
            root_obs.subagent_outcome, None,
            "correlated root {reason:?}"
        );
    }
}

#[test]
fn child_stop_reports_succeeded_only_for_documented_success_reasons() {
    use crate::agents::SubagentOutcome;

    for (reason, expected) in [
        ("NO_TOOL_CALL", Some(SubagentOutcome::Succeeded)),
        ("model_stop", Some(SubagentOutcome::Succeeded)),
        ("HALTED_STEP", None),
        ("TERMINAL_STEP_TYPE", None),
        ("CHAINED", None),
        ("FUTURE_REASON", None),
    ] {
        let payload = with(
            &hook_payload(),
            [
                ("terminationReason", json!(reason)),
                ("fullyIdle", json!(true)),
                ("error", json!("")),
            ],
        );
        let obs = hook_lifecycle(&AntigravityAdapter, "Stop", &payload);
        assert_eq!(obs.subagent_outcome, expected, "Stop {reason:?}");
    }
}

#[test]
fn live_permission_mode_decodes_cycle_mode_and_preserves_granted_mode() {
    use crate::agents::{LivePermissionMode, PermissionMode};

    let at = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    for (raw, expected_live, expected_granted) in [
        (Some("plan"), Some(LivePermissionMode::Plan), None),
        (Some(" plan "), Some(LivePermissionMode::Plan), None),
        (
            Some("accept-edits"),
            Some(LivePermissionMode::AcceptEdits),
            None,
        ),
        (
            Some("auto"),
            Some(LivePermissionMode::Auto),
            Some(PermissionMode::Auto),
        ),
        (Some(" auto "), Some(LivePermissionMode::Auto), None),
        (Some("default"), None, None),
        (Some("unknown"), None, None),
        (None, Some(LivePermissionMode::Ask), None),
    ] {
        let mut payload = json!({
            "conversation_id": "conv-1",
            "agent_state": "tool_use",
            "tool_confirmation_pending": true,
        });
        if let Some(mode) = raw {
            payload["cycle_mode"] = json!(mode);
        }
        let parsed = statusline::StatuslinePayload::from_value(&payload).unwrap();
        assert_eq!(
            parsed.permission_granted_mode(),
            expected_granted,
            "granted_mode raw={raw:?}"
        );
        let ctx = parsed.into_context("antigravity", at);
        assert_eq!(ctx.permission_mode, expected_live, "live_mode raw={raw:?}");
    }
}

#[test]
fn settled_statusline_without_cycle_mode_replaces_prior_mode_with_ask_while_startup_stays_unreported()
 {
    use crate::agents::context::record::AgentContextRecord;
    use crate::agents::{AgentContext, LivePermissionMode};

    let at = jiff::Timestamp::from_second(1_700_000_000).unwrap();

    for (label, startup_payload) in [
        (
            "authenticating",
            json!({
                "conversation_id": "conv-1",
                "agent_state": "authenticating",
                "version": "1.5.29",
            }),
        ),
        (
            "initializing",
            json!({
                "conversation_id": "conv-1",
                "agent_state": "initializing",
                "version": "1.5.29",
            }),
        ),
        (
            "minimal_no_state_quota_or_plan",
            json!({
                "conversation_id": "conv-1",
                "model": { "id": "Gemini 4 Hydrogen (Low)" },
            }),
        ),
    ] {
        let obs = AntigravityAdapter
            .observe_context("antigravity", &startup_payload)
            .expect("startup payload parses");
        assert_eq!(
            obs.context.permission_mode, None,
            "startup frame {label} must leave live mode unreported"
        );
    }

    let mut record = AgentContextRecord::new(
        "antigravity",
        "conv-1",
        AgentContext::new("antigravity", at),
    );
    let auto_payload = json!({
        "conversation_id": "conv-1",
        "agent_state": "idle",
        "cycle_mode": "auto",
        "plan_tier": "Google AI Ultra",
        "quota": { "gemini-5h": { "remaining_fraction": 0.9 } },
    });
    let mut auto_obs = AntigravityAdapter
        .observe_context("antigravity", &auto_payload)
        .unwrap();
    auto_obs.context.observed_at = at;
    assert!(record.apply_observation(false, "antigravity", &auto_obs, None, |_| true));
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Auto)
    );

    let default_payload = json!({
        "conversation_id": "conv-1",
        "agent_state": "idle",
        "plan_tier": "Google AI Ultra",
        "quota": { "gemini-5h": { "remaining_fraction": 0.9 } },
    });
    let parsed_default = statusline::StatuslinePayload::from_value(&default_payload).unwrap();
    assert_eq!(
        parsed_default.permission_granted_mode(),
        None,
        "default live mode must never feed ask authorization"
    );
    let mut default_obs = AntigravityAdapter
        .observe_context("antigravity", &default_payload)
        .unwrap();
    default_obs.context.observed_at = at + jiff::SignedDuration::from_secs(1);
    assert!(record.apply_observation(true, "antigravity", &default_obs, None, |_| true));
    assert_eq!(
        record.context.permission_mode,
        Some(LivePermissionMode::Ask),
        "settled frame omitting cycle_mode must replace stale auto with default ask"
    );

    let unmapped_payload = json!({
        "conversation_id": "conv-1",
        "agent_state": "idle",
        "cycle_mode": "unknown-future",
    });
    let mut unmapped_obs = AntigravityAdapter
        .observe_context("antigravity", &unmapped_payload)
        .unwrap();
    unmapped_obs.context.observed_at = at + jiff::SignedDuration::from_secs(2);
    assert!(record.apply_observation(true, "antigravity", &unmapped_obs, None, |_| true));
    assert_eq!(
        record.context.permission_mode, None,
        "unmapped cycle_mode must clear previously stored live mode"
    );
}

#[test]
fn only_short_names_resolve_as_model_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::RuntimePaths::under(
        crate::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let login = crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked(
        "antigravity",
    ));
    for model in MODELS {
        let resolved = AntigravityAdapter.resolve_model_alias(
            crate::agents::capabilities::ModelAliasRequest {
                alias: model.name,
                effort: None,
                login: &login,
                login_env: &EMPTY_ENV,
                paths: &paths,
            },
        );
        assert_eq!(
            resolved.map(|resolution| resolution.id),
            (model.name != model.id).then(|| model.id.to_owned()),
            "{}",
            model.name
        );
    }
}
