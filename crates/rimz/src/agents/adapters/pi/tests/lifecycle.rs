use super::*;

use crate::agents::AgentStatus;
use crate::agents::lifecycle::{LifecycleState, PriorTurnIds, TurnPhase, step};

#[test]
fn lifecycle_signals_map_every_wired_event() {
    let session = json!({ "session_id": "sess-1" });
    for (event, payload, expected) in [
        (
            "session_start",
            session.clone(),
            Some(LifecycleSignal::Registered),
        ),
        (
            "before_agent_start",
            json!({ "session_id": "sess-1", "prompt": "fix auth" }),
            Some(LifecycleSignal::TurnStarted { turn_id: None }),
        ),
        (
            "session_before_compact",
            session.clone(),
            Some(LifecycleSignal::Compacting),
        ),
        (
            "session_shutdown",
            session.clone(),
            Some(LifecycleSignal::Ended),
        ),
        (
            "tool_execution_end",
            json!({ "session_id": "sess-1", "tool_call_id": "sibling-call", "tool_name": "edit" }),
            Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Editing,
                name: Some("edit".to_owned()),
                native_key: Some("sibling-call".to_owned()),
                turn_id: None,
            }),
        ),
        (
            "tool_execution_end",
            json!({ "session_id": "sess-1", "tool_call_id": "sibling-call", "tool_name": "bash" }),
            Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("bash".to_owned()),
                native_key: Some("sibling-call".to_owned()),
                turn_id: None,
            }),
        ),
        (
            "tool_execution_end",
            json!({ "session_id": "sess-1", "tool_call_id": "windows-call", "tool_name": "powershell" }),
            Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("powershell".to_owned()),
                native_key: Some("windows-call".to_owned()),
                turn_id: None,
            }),
        ),
        (
            "tool_execution_end",
            json!({ "session_id": "sess-1", "tool_name": "read" }),
            Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: Some("read".to_owned()),
                native_key: None,
                turn_id: None,
            }),
        ),
        // An ordinary tool call is neutral; only the rpiv questionnaire blocks.
        ("tool_call", session.clone(), None),
        ("bogus", json!({}), None),
    ] {
        assert_eq!(signal(event, &payload), expected, "{event} {payload}");
    }

    // A mutating tool moves the turn out of reasoning and into acting.
    let running = LifecycleState {
        status: AgentStatus::Running,
        phase: TurnPhase::Reasoning,
        compacting: false,
    };
    let edit = observe(
        "tool_execution_end",
        &json!({ "session_id": "sess-1", "tool_name": "edit" }),
    );
    assert_eq!(
        step(Some(&running), None, PriorTurnIds::default(), &edit.signal)
            .next
            .phase,
        TurnPhase::Acting
    );
}

/// Regression, `9acad2888 fix(pi): follow final settled lifecycle`. Pi reports
/// its verdict on `agent_end` but keeps working; only `agent_settled` means the
/// turn is over. Ending on `agent_end` cut turns short and completed supervised
/// output early.
#[test]
fn settled_boundary_is_terminal_and_agent_end_is_not() {
    assert_eq!(
        signal(
            "agent_end",
            &json!({ "session_id": "sess-1", "stop_reason": "error" }),
        ),
        None
    );
    assert!(!decode("agent_end", &json!({ "session_id": "sess-1" })).ends_session());

    for (payload, expected) in [
        (
            json!({ "session_id": "sess-1", "stop_reason": "stop" }),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
        (
            json!({ "session_id": "sess-1", "stop_reason": "aborted" }),
            LifecycleSignal::TurnInterrupted { turn_id: None },
        ),
        (
            json!({ "session_id": "sess-1", "stop_reason": "error" }),
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
        ),
        (
            json!({ "session_id": "sess-1", "stop_reason": "stop", "error_message": "boom" }),
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    ] {
        assert_eq!(
            observe("agent_settled", &payload).signal,
            expected,
            "payload {payload}",
        );
    }
}

/// Regression, `9acad2888 fix(pi): follow final settled lifecycle`. Pi added
/// the compaction cause in 0.79.10; older releases omit it, and an unknown
/// cause must stay unknown rather than guessing automatic.
#[test]
fn compaction_end_reports_its_cause() {
    for (reason, expected) in [
        (Some("manual"), Some(false)),
        (Some("threshold"), Some(true)),
        (Some("overflow"), Some(true)),
        (Some("future"), None),
        (None, None),
    ] {
        let mut payload = json!({ "session_id": "sess-1" });
        if let Some(reason) = reason {
            payload["compaction_reason"] = json!(reason);
        }
        assert_eq!(
            observe("session_compact", &payload).signal,
            LifecycleSignal::CompactionEnded {
                auto: expected,
                failed: false,
                echo: false,
            },
            "{reason:?}"
        );
    }
}

#[test]
fn compaction_failure_reports_its_cause() {
    for (reason, expected) in [
        (Some("manual"), Some(false)),
        (Some("threshold"), Some(true)),
        (Some("overflow"), Some(true)),
        (Some("future"), None),
        (None, None),
    ] {
        let mut payload = json!({ "session_id": "sess-1" });
        if let Some(reason) = reason {
            payload["compaction_reason"] = json!(reason);
        }
        assert_eq!(
            observe("session_compact_failed", &payload).signal,
            LifecycleSignal::CompactionEnded {
                auto: expected,
                failed: true,
                echo: false,
            },
            "{reason:?}"
        );
    }
}

#[test]
fn observation_carries_prompt_model_effort_and_usage() {
    let started = observe(
        "session_start",
        &json!({
            "session_id": "sess-1",
            "cwd": "/home/u/code/query-engine",
            "model": "gpt-5.5",
            "effort": "medium",
            "context_pct": 150,
            "context_window": 272_000,
            "total_tokens": 8160,
        }),
    );
    assert_eq!(started.agent_id.as_deref(), Some("sess-1"));
    assert_eq!(
        started.worktree_path.as_deref(),
        Some("/home/u/code/query-engine")
    );
    assert_eq!(started.launch.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(started.launch.effort.as_deref(), Some("medium"));
    assert_eq!(started.usage.reading(), None);
    assert_eq!(started.usage.context_window, Some(272_000));
    assert_eq!(started.parent_agent_id, None);

    let prompt = observe(
        "before_agent_start",
        &json!({ "session_id": "sess-1", "prompt": "  add a dark mode toggle  " }),
    );
    assert_eq!(prompt.prompt.as_deref(), Some("add a dark mode toggle"));
    assert_eq!(prompt.task.as_deref(), Some("add a dark mode toggle"));

    // Regression, `e78b7fd40 fix(agents): reject skill prompts as
    // descriptions`: a skill envelope is harness plumbing, not a user prompt,
    // and must never surface as the card description.
    let skill = observe(
        "before_agent_start",
        &json!({
            "session_id": "sess-1",
            "prompt": "<skill name=\"merge\" Location=\"/home/u/.agents/skills/merge/SKILL.md\">\nmerge the branch\n</skill>"
        }),
    );
    assert_eq!(skill.prompt, None);
    assert_eq!(skill.task, None);

    let settled = observe(
        "agent_settled",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "stop",
            "model": "gpt-5",
            "total_tokens": 4200,
            "input_tokens": 100,
            "cache_write_input_tokens": 40,
            "cache_read_input_tokens": 30,
            "output_tokens": 20,
        }),
    );
    assert_eq!(settled.launch.model.as_deref(), Some("gpt-5"));
    let reading = settled.usage.reading().expect("call reading");
    assert_eq!(
        reading.call(),
        crate::agents::context::reading::CallSplit::new(Some(100), Some(40), Some(30), Some(20))
    );
    assert_eq!(reading.occupancy_tokens(), Some(170));
}

/// Regression, `9acad2888 fix(pi): follow final settled lifecycle`. Supervised
/// runs complete on the final message, so taking it from `agent_end` truncated
/// the run before pi had finished.
#[test]
fn final_message_lands_only_on_the_settled_boundary() {
    let payload = json!({
        "session_id": "sess-1",
        "last_assistant_message": "  Fixed the parser.  "
    });
    assert_eq!(
        decode("agent_settled", &payload).final_message(),
        Some("Fixed the parser.")
    );
    assert_eq!(
        decode("agent_end", &payload).final_message(),
        None,
        "agent_end is enrichment-only and must not complete output early"
    );
}

#[test]
fn subagent_lifecycle_normalizes_identity_and_quarantines_drift() {
    let started = observe(
        "subagent_started",
        &json!({
            "session_id": "parent-1",
            "cwd": "/work/project",
            "subagent_id": "run-7#1",
            "subagent_label": " reviewer ",
            "subagent_source": "pi-session"
        }),
    );
    assert_eq!(started.agent_id.as_deref(), Some("run-7#1"));
    assert_eq!(started.parent_agent_id.as_deref(), Some("parent-1"));
    assert_eq!(started.signal, LifecycleSignal::SubagentStarted);
    assert_eq!(started.task.as_deref(), Some("reviewer"));
    assert_eq!(started.worktree_path.as_deref(), Some("/work/project"));
    assert_eq!(started.usage.run_total_tokens, None);
    assert_eq!(started.usage.reading(), None);

    let stopped = observe(
        "subagent_stopped",
        &json!({
            "session_id": "parent-1",
            "cwd": "/work/project",
            "subagent_id": "run-7#1",
            "subagent_label": "reviewer",
            "subagent_source": "pi-session",
            "errored": true,
            "total_tokens": 1234
        }),
    );
    assert_eq!(stopped.agent_id.as_deref(), Some("run-7#1"));
    assert_eq!(stopped.parent_agent_id.as_deref(), Some("parent-1"));
    assert_eq!(
        stopped.signal,
        LifecycleSignal::SubagentStopped { errored: true }
    );
    assert_eq!(stopped.task.as_deref(), Some("reviewer"));
    assert_eq!(stopped.usage.run_total_tokens, None);
    assert_eq!(stopped.usage.reading(), None);

    // Regression, `985018e6d fix(pi): unify tintinweb child session rows`: a
    // child that cannot name a distinct parent is dropped rather than
    // materialized as an orphan or a self-parented row.
    for payload in [
        json!({
            "session_id": "parent-1",
            "subagent_label": "missing child"
        }),
        json!({
            "session_id": "same-id",
            "subagent_id": "same-id",
            "subagent_label": "same child and parent"
        }),
    ] {
        assert_eq!(
            signal("subagent_started", &payload),
            None,
            "payload {payload}"
        );
    }
}

#[test]
fn tool_call_emits_tool_start_and_excludes_question_and_end() {
    let pre = decode(
        "tool_call",
        &json!({
            "session_id": "sess-1",
            "cwd": "/repo",
            "tool_name": "read",
            "tool_call_id": "tc-1",
            "tool_input": { "path": "/repo/src/main.rs" }
        }),
    );
    assert_eq!(
        pre.tool_start(),
        Some(&crate::agent_activity::ToolUse {
            name: "read".to_owned(),
            target: Some("src/main.rs".to_owned()),
        })
    );
    assert!(pre.lifecycle().is_none());

    let ask = decode(
        "tool_call",
        &json!({
            "session_id": "sess-1",
            "tool_name": "ask_user_question",
            "tool_call_id": "tc-ask",
            "tool_input": { "questions": [{ "question": "Which option?" }] }
        }),
    );
    assert_eq!(ask.tool_start(), None);

    let end = decode(
        "tool_execution_end",
        &json!({
            "session_id": "sess-1",
            "tool_name": "read",
            "tool_call_id": "tc-1"
        }),
    );
    assert_eq!(end.tool_start(), None);
}

#[test]
fn subagent_stopped_reports_native_child_outcome() {
    use crate::agents::SubagentOutcome;

    for (payload, expected_errored, expected_outcome) in [
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": false,
                "stop_reason": "stop"
            }),
            false,
            Some(SubagentOutcome::Succeeded),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": true,
                "stop_reason": "error"
            }),
            true,
            Some(SubagentOutcome::Failed),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": true
            }),
            true,
            None,
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": true,
                "stop_reason": "aborted"
            }),
            false,
            Some(SubagentOutcome::Cancelled),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": false,
                "stop_reason": "aborted"
            }),
            false,
            Some(SubagentOutcome::Cancelled),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": false
            }),
            false,
            None,
        ),
    ] {
        let obs = observe("subagent_stopped", &payload);
        assert_eq!(
            obs.signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "{payload}"
        );
        assert_eq!(obs.subagent_outcome, expected_outcome, "{payload}");
    }
}

#[test]
fn subagent_stopped_maps_known_stop_reasons_explicitly_and_ignores_legacy_or_unknown() {
    use crate::agents::SubagentOutcome;

    for (payload, expected_errored, expected_outcome) in [
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": false,
                "stop_reason": "toolUse"
            }),
            false,
            Some(SubagentOutcome::Succeeded),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": false,
                "stop_reason": "length"
            }),
            true,
            Some(SubagentOutcome::Failed),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": false,
                "stop_reason": "futureReason"
            }),
            false,
            None,
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": true
            }),
            true,
            None,
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": true,
                "stop_reason": "aborted"
            }),
            false,
            Some(SubagentOutcome::Cancelled),
        ),
        (
            json!({
                "session_id": "parent-1",
                "subagent_id": "child-1",
                "errored": true,
                "stop_reason": "stop"
            }),
            true,
            None,
        ),
    ] {
        let obs = observe("subagent_stopped", &payload);
        assert_eq!(
            obs.signal,
            LifecycleSignal::SubagentStopped {
                errored: expected_errored
            },
            "{payload}"
        );
        assert_eq!(obs.subagent_outcome, expected_outcome, "{payload}");
    }
}

#[test]
fn session_shutdown_decodes_known_reasons_and_session_start_sets_origin() {
    use crate::agents::{SessionEndReason, SessionOrigin};

    for (raw, expected) in [
        (Some("quit"), Some(SessionEndReason::UserExit)),
        (Some("new"), Some(SessionEndReason::Cleared)),
        (Some("resume"), None),
        (Some("fork"), None),
        (Some("unknown"), None),
        (None, None),
    ] {
        let mut payload = json!({
            "session_id": "pi-end",
            "cwd": "/workspace/sample",
        });
        if let Some(reason) = raw {
            payload["reason"] = json!(reason);
        }
        let obs = observe("session_shutdown", &payload);
        assert_eq!(obs.signal, LifecycleSignal::Ended, "{payload}");
        assert_eq!(obs.end_reason, expected, "{payload}");
    }

    for (raw, expected) in [
        (Some("startup"), Some(SessionOrigin::Fresh)),
        (Some("new"), Some(SessionOrigin::Fresh)),
        (Some("fork"), Some(SessionOrigin::Forked)),
        (Some("resume"), None),
        (None, None),
    ] {
        let mut payload = json!({
            "session_id": "pi-start",
            "cwd": "/workspace/sample",
        });
        if let Some(reason) = raw {
            payload["reason"] = json!(reason);
        }
        let obs = observe("session_start", &payload);
        assert_eq!(obs.signal, LifecycleSignal::Registered, "{payload}");
        assert_eq!(obs.origin, expected, "{payload}");
    }
}

#[test]
fn pi_1_9_1_settled_turn_error_records_and_classifies_error_message() {
    use crate::agents::TurnErrorClass;

    for (message, expected_class, expected_label) in [
        (
            "429 Too Many Requests: usage limit reached",
            TurnErrorClass::PausedRateLimit,
            "429 Too Many Requests: usage limit reached",
        ),
        (
            "529 overloaded_error: Overloaded",
            TurnErrorClass::PausedOverloaded,
            "529 overloaded_error: Overloaded",
        ),
        (
            "  400 invalid_request_error: model refused  ",
            TurnErrorClass::Failed,
            "400 invalid_request_error: model refused",
        ),
    ] {
        let decoded = decode(
            "agent_settled",
            &json!({
                "session_id": "sess-1",
                "stop_reason": "error",
                "error_message": message,
            }),
        );
        assert_eq!(
            decoded.lifecycle().map(|obs| &obs.signal),
            Some(&LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            }),
            "{message}"
        );
        let error = decoded.turn_error().expect("turn error marker");
        assert_eq!(error.class, expected_class, "{message}");
        assert_eq!(error.label.as_deref(), Some(expected_label), "{message}");
        assert!(!error.ended_turn, "{message}");
    }

    let long_message = "e".repeat(260);
    let capped = decode(
        "agent_settled",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "error",
            "error_message": long_message,
        }),
    );
    let capped_error = capped.turn_error().expect("capped turn error marker");
    assert_eq!(
        capped_error.label,
        crate::agents::context::cap_turn_error_label(&long_message)
    );
    assert!(capped_error.is_own_text(&long_message));

    let aborted = decode(
        "agent_settled",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "aborted",
            "error_message": "Request was aborted",
        }),
    );
    assert_eq!(
        aborted.lifecycle().map(|obs| &obs.signal),
        Some(&LifecycleSignal::TurnInterrupted { turn_id: None })
    );
    assert_eq!(aborted.turn_error(), None);

    let interim = decode(
        "agent_end",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "error",
            "error_message": "429 Too Many Requests: usage limit reached",
        }),
    );
    assert!(interim.lifecycle().is_none());
    assert_eq!(interim.turn_error(), None);

    for payload in [
        json!({ "session_id": "sess-1", "stop_reason": "error" }),
        json!({ "session_id": "sess-1", "stop_reason": "error", "error_message": "" }),
        json!({ "session_id": "sess-1", "stop_reason": "error", "error_message": "   " }),
    ] {
        assert_eq!(
            decode("agent_settled", &payload).turn_error(),
            None,
            "{payload}"
        );
    }
}

#[test]
fn pi_1_9_1_settled_length_stop_ends_turn_failed() {
    let settled = decode(
        "agent_settled",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "length",
        }),
    );
    assert_eq!(
        settled.lifecycle().map(|obs| &obs.signal),
        Some(&LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        })
    );
    assert_eq!(settled.turn_error(), None);

    let interim = decode(
        "agent_end",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "length",
        }),
    );
    assert!(interim.lifecycle().is_none());
    assert_eq!(interim.turn_error(), None);

    let blank_error = decode(
        "agent_settled",
        &json!({
            "session_id": "sess-1",
            "stop_reason": "stop",
            "error_message": "   ",
        }),
    );
    assert_eq!(
        blank_error.lifecycle().map(|obs| &obs.signal),
        Some(&LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        })
    );
    assert_eq!(blank_error.turn_error(), None);
}
