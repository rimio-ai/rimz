use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::{
    CapturedProbe, ChannelInput, HOME_TOKEN, PROVIDER_HOME_TOKEN, Provenance, Sample, Step,
    WORKSPACE_TOKEN, corpus, corpus_from, load_sample, parse_sample, resolve_sample_tokens,
};
use crate::agents::state::AgentStatus;
use crate::agents::support_catalog;

fn valid_sample_json() -> Value {
    json!({
        "adapter": "claude",
        "version": "2.1.296",
        "scenario": "turn_starts",
        "provenance": "source-derived",
        "citation": "docs/externals/agent-adapter/claude-reference.md#hooks-rimz-wires (v2.1.296)",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "hook",
                    "event": "UserPromptSubmit",
                    "payload": {
                        "session_id": "00000000-0000-4000-8000-000000000001",
                        "cwd": "/workspace/sample",
                        "hook_event_name": "UserPromptSubmit",
                        "prompt": "Summarize layout."
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running"
            }
        ]
    })
}

fn parse_value(value: &Value) -> Result<Sample, String> {
    parse_sample(&value.to_string()).map_err(|err| err.to_string())
}

#[track_caller]
fn assert_serde_reason(err: &str, expected: &str) {
    let reason = err
        .strip_prefix("invalid sample: ")
        .unwrap_or_else(|| panic!("expected `invalid sample: ` prefix, got: {err}"));
    let (head, _) = reason
        .split_once(" at line ")
        .unwrap_or_else(|| panic!("expected serde line location suffix, got: {err}"));
    assert_eq!(head, expected, "full error: {err}");
}

#[test]
fn rejects_missing_empty_and_invalid_metadata() {
    for field in [
        "adapter",
        "version",
        "scenario",
        "provenance",
        "citation",
        "clock_epoch",
        "workspace",
        "steps",
    ] {
        let mut doc = valid_sample_json();
        doc.as_object_mut().unwrap().remove(field);
        let err = parse_value(&doc).expect_err(&format!("missing `{field}` must fail"));
        assert_serde_reason(&err, &format!("missing field `{field}`"));
    }

    for field in ["adapter", "version", "scenario", "citation"] {
        let mut doc = valid_sample_json();
        doc[field] = json!("   ");
        let err = parse_value(&doc).expect_err(&format!("empty `{field}` must fail"));
        assert_eq!(err, format!("invalid sample: `{field}` must not be empty"));
    }

    for bad_version in ["v1.5.25", "2026.04.01", "1.5"] {
        let mut doc = valid_sample_json();
        doc["version"] = json!(bad_version);
        let err = parse_value(&doc).expect_err(&format!("version `{bad_version}` must fail"));
        assert_eq!(
            err,
            format!(
                "invalid sample: `version` must be a semver release such as `1.5.14`, got `{bad_version}`"
            )
        );
    }

    let mut alias_adapter = valid_sample_json();
    alias_adapter["adapter"] = json!("agy");
    let err = parse_value(&alias_adapter).expect_err("adapter alias `agy` must fail");
    assert_eq!(err, "invalid sample: unknown built-in adapter kind `agy`");

    let mut bad_adapter = valid_sample_json();
    bad_adapter["adapter"] = json!("unregistered");
    let err = parse_value(&bad_adapter).expect_err("unknown adapter must fail");
    assert_eq!(
        err,
        "invalid sample: unknown built-in adapter kind `unregistered`"
    );

    let mut bad_prov = valid_sample_json();
    bad_prov["provenance"] = json!("recorded");
    let err = parse_value(&bad_prov).expect_err("unknown provenance must fail");
    assert_serde_reason(
        &err,
        "unknown variant `recorded`, expected one of `captured`, `source-derived`, `synthetic`",
    );

    let mut extra_field = valid_sample_json();
    extra_field["element_id"] = json!("state.running");
    let err = parse_value(&extra_field).expect_err("unknown field must fail");
    assert_serde_reason(
        &err,
        "unknown field `element_id`, expected one of `adapter`, `version`, `scenario`, `provenance`, `citation`, `clock_epoch`, `workspace`, `permission_mode`, `steps`",
    );

    let mut with_mode = valid_sample_json();
    with_mode["permission_mode"] = json!("auto");
    let parsed_mode = parse_value(&with_mode).expect("valid permission_mode must parse");
    assert_eq!(
        parsed_mode.permission_mode,
        Some(crate::agents::definition::PermissionMode::Auto)
    );

    let mut bad_mode = valid_sample_json();
    bad_mode["permission_mode"] = json!("super");
    let err = parse_value(&bad_mode).expect_err("unknown permission_mode must fail");
    assert_serde_reason(
        &err,
        "unknown variant `super`, expected one of `auto`, `auto-approve`, `ask`, `yolo`, `plan`",
    );

    for bad_workspace in ["", "relative/workspace", "./sample"] {
        let mut rel_ws = valid_sample_json();
        rel_ws["workspace"] = json!(bad_workspace);
        let err = parse_value(&rel_ws).expect_err("non-absolute workspace must fail");
        assert!(
            err.contains("`workspace` must be an absolute path"),
            "unexpected workspace error for {bad_workspace:?}: {err}"
        );
    }
}

#[test]
fn rejects_invalid_steps_and_dangling_joins() {
    let mut no_input = valid_sample_json();
    no_input["steps"] = json!([{ "kind": "checkpoint", "status": "running" }]);
    let err = parse_value(&no_input).expect_err("steps without input must fail");
    assert_eq!(
        err,
        "invalid sample: `steps` must contain at least one input"
    );

    let mut no_checkpoint = valid_sample_json();
    no_checkpoint["steps"].as_array_mut().unwrap().pop();
    let err = parse_value(&no_checkpoint).expect_err("steps without checkpoint must fail");
    assert_eq!(
        err,
        "invalid sample: `steps` must contain at least one checkpoint"
    );

    let mut empty_checkpoint = valid_sample_json();
    empty_checkpoint["steps"][1] = json!({ "kind": "checkpoint" });
    let err = parse_value(&empty_checkpoint).expect_err("empty checkpoint must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint must assert at least one field"
    );

    let mut offset_only_checkpoint = valid_sample_json();
    offset_only_checkpoint["steps"][1] = json!({ "kind": "checkpoint", "offset_ms": 1000 });
    let err =
        parse_value(&offset_only_checkpoint).expect_err("offset_ms alone is not an assertion");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint must assert at least one field"
    );

    let mut backwards_checkpoint = valid_sample_json();
    backwards_checkpoint["steps"][0]["offset_ms"] = json!(5000);
    backwards_checkpoint["steps"][1] =
        json!({ "kind": "checkpoint", "offset_ms": 2000, "status": "running" });
    let err =
        parse_value(&backwards_checkpoint).expect_err("backwards checkpoint offset_ms must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: offset_ms (2000) must be >= previous (5000)"
    );

    let mut provisional_row_id = valid_sample_json();
    provisional_row_id["steps"][1] = json!({ "kind": "checkpoint", "row_id": "launch_abc" });
    let err = parse_value(&provisional_row_id).expect_err("provisional row_id must fail");
    assert!(
        err.contains("non-provisional"),
        "unexpected provisional row_id error: {err}"
    );

    for field in [
        "row_id",
        "pane_id",
        "first_prompt",
        "prompt",
        "activity_description",
        "turn_error_label",
        "model",
        "effort",
    ] {
        let mut blank = valid_sample_json();
        blank["steps"][1] = json!({ "kind": "checkpoint", field: "   " });
        let err = parse_value(&blank).expect_err(&format!("blank `{field}` must fail"));
        assert_eq!(
            err,
            format!("invalid sample: step 1: checkpoint `{field}` must not be empty")
        );
    }

    let mut bad_repeat_tool = valid_sample_json();
    bad_repeat_tool["steps"][1] =
        json!({ "kind": "checkpoint", "tool_repeat": { "tool": " ", "count": 2 } });
    let err = parse_value(&bad_repeat_tool).expect_err("blank tool_repeat.tool must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `tool_repeat.tool` must not be empty"
    );

    let mut zero_repeat_count = valid_sample_json();
    zero_repeat_count["steps"][1] =
        json!({ "kind": "checkpoint", "tool_repeat": { "tool": "Read", "count": 0 } });
    let err = parse_value(&zero_repeat_count).expect_err("zero tool_repeat.count must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `tool_repeat.count` must be nonzero"
    );

    let mut zero_open_ask_ordinal = valid_sample_json();
    zero_open_ask_ordinal["steps"][1] = json!({
        "kind": "checkpoint",
        "open_ask": { "state": "present", "kind": "permission", "ordinal": 0 }
    });
    let err = parse_value(&zero_open_ask_ordinal).expect_err("zero open_ask.ordinal must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `open_ask.ordinal` must be >= 1"
    );

    let mut zero_listed_ordinal = valid_sample_json();
    zero_listed_ordinal["steps"][1] = json!({
        "kind": "checkpoint",
        "listed_asks": [{ "ordinal": 0, "kind": "permission", "delivery": "blocking", "detail": "Bash: ls" }]
    });
    let err = parse_value(&zero_listed_ordinal).expect_err("zero listed_asks ordinal must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `listed_asks[].ordinal` must be >= 1"
    );

    let mut blank_listed_detail = valid_sample_json();
    blank_listed_detail["steps"][1] = json!({
        "kind": "checkpoint",
        "listed_asks": [{ "ordinal": 1, "kind": "permission", "delivery": "blocking", "detail": "   " }]
    });
    let err = parse_value(&blank_listed_detail).expect_err("blank listed_asks detail must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `listed_asks[].detail` must not be empty"
    );

    let mut zero_queued_ordinal = valid_sample_json();
    zero_queued_ordinal["steps"][1] = json!({
        "kind": "checkpoint",
        "queued_asks": [{ "ordinal": 0, "detail": "Pick one?" }]
    });
    let err = parse_value(&zero_queued_ordinal).expect_err("zero queued_asks ordinal must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `queued_asks[].ordinal` must be >= 1"
    );

    let mut blank_queued_detail = valid_sample_json();
    blank_queued_detail["steps"][1] = json!({
        "kind": "checkpoint",
        "queued_asks": [{ "ordinal": 1, "detail": "  " }]
    });
    let err = parse_value(&blank_queued_detail).expect_err("blank queued_asks detail must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `queued_asks[].detail` must not be empty"
    );

    let mut bad_file_path = valid_sample_json();
    bad_file_path["steps"][0]["channel"] = json!({
        "type": "file",
        "path": "../escape.json",
        "content": "{}"
    });
    let err = parse_value(&bad_file_path).expect_err("parent-dir file path must fail");
    assert!(
        err.contains("step 0") && err.contains("must stay relative to provider home"),
        "unexpected file path error: {err}"
    );

    let mut abs_file_path = valid_sample_json();
    abs_file_path["steps"][0]["channel"] = json!({
        "type": "file",
        "root": "workspace",
        "path": "/etc/passwd",
        "content": ""
    });
    let err = parse_value(&abs_file_path).expect_err("absolute file path must fail");
    assert!(
        err.contains("step 0") && err.contains("must stay relative to provider home"),
        "unexpected absolute file path error: {err}"
    );

    let mut blank_listed_context = valid_sample_json();
    blank_listed_context["steps"][1] = json!({
        "kind": "checkpoint",
        "listed_asks": [{
            "ordinal": 1,
            "kind": "question",
            "delivery": "blocking",
            "context": "  "
        }]
    });
    let err = parse_value(&blank_listed_context).expect_err("blank listed_asks context must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `listed_asks[].context` must not be empty"
    );

    let mut blank_question_text = valid_sample_json();
    blank_question_text["steps"][1] = json!({
        "kind": "checkpoint",
        "listed_asks": [{
            "ordinal": 1,
            "kind": "question",
            "delivery": "blocking",
            "questions": [{ "question": " " }]
        }]
    });
    let err = parse_value(&blank_question_text).expect_err("blank question text must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `listed_asks[].questions[].question` must not be empty"
    );

    let mut blank_opt_desc = valid_sample_json();
    blank_opt_desc["steps"][1] = json!({
        "kind": "checkpoint",
        "listed_asks": [{
            "ordinal": 1,
            "kind": "question",
            "delivery": "blocking",
            "questions": [{
                "question": "Pick?",
                "options": [{ "label": "Yes", "description": "  " }]
            }]
        }]
    });
    let err = parse_value(&blank_opt_desc).expect_err("blank option description must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `listed_asks[].questions[].options[].description` must not be empty"
    );

    let mut zero_answer_ordinal = valid_sample_json();
    zero_answer_ordinal["steps"][1] = json!({
        "kind": "checkpoint",
        "recorded_answers": [{ "ask_ordinal": 0, "answers": [{ "chosen": ["Yes"] }] }]
    });
    let err =
        parse_value(&zero_answer_ordinal).expect_err("zero recorded answer ordinal must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `recorded_answers[].ask_ordinal` must be >= 1"
    );

    let mut empty_answers = valid_sample_json();
    empty_answers["steps"][1] = json!({
        "kind": "checkpoint",
        "recorded_answers": [{ "ask_ordinal": 1, "answers": [] }]
    });
    let err = parse_value(&empty_answers).expect_err("empty recorded answers list must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `recorded_answers[].answers` must not be empty"
    );

    let mut blank_trust_loc = valid_sample_json();
    blank_trust_loc["steps"][1] = json!({
        "kind": "checkpoint",
        "folder_trust": { "state": "undecided", "answer_location": " " }
    });
    let err =
        parse_value(&blank_trust_loc).expect_err("blank folder_trust answer_location must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `folder_trust.answer_location` must not be empty"
    );

    let mut blank_hook_fix = valid_sample_json();
    blank_hook_fix["steps"][1] = json!({
        "kind": "checkpoint",
        "hook_trust": { "state": "hooks_untrusted", "hooks": "Stop", "fix": "  " }
    });
    let err = parse_value(&blank_hook_fix).expect_err("blank hook_trust fix must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `hook_trust.fix` must not be empty"
    );

    let mut blank_child_owner = valid_sample_json();
    blank_child_owner["steps"][1] = json!({
        "kind": "checkpoint",
        "listed_asks": [{
            "owner": { "scope": "child", "child_id": "  " },
            "ordinal": 1,
            "kind": "question",
            "delivery": "blocking"
        }]
    });
    let err = parse_value(&blank_child_owner).expect_err("blank child ask owner must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `listed_asks[].owner.child_id` must not be empty"
    );

    let mut blank_subagent_id = valid_sample_json();
    blank_subagent_id["steps"][1] = json!({
        "kind": "checkpoint",
        "sub_agents": [{
            "id": "  ",
            "provider_native": true,
            "name": "Explore",
            "status": "running"
        }]
    });
    let err = parse_value(&blank_subagent_id).expect_err("blank sub_agents[].id must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `sub_agents[].id` must not be empty"
    );

    let mut blank_subagent_name = valid_sample_json();
    blank_subagent_name["steps"][1] = json!({
        "kind": "checkpoint",
        "sub_agents": [{
            "id": "child-1",
            "provider_native": true,
            "name": "  ",
            "status": "running"
        }]
    });
    let err = parse_value(&blank_subagent_name).expect_err("blank sub_agents[].name must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `sub_agents[].name` must not be empty"
    );

    for field in ["description", "model", "effort"] {
        let mut blank_sub = valid_sample_json();
        blank_sub["steps"][1] = json!({
            "kind": "checkpoint",
            "sub_agents": [{
                "id": "child-1",
                "provider_native": true,
                "name": "Explore",
                field: "  ",
                "status": "running"
            }]
        });
        let err =
            parse_value(&blank_sub).expect_err(&format!("blank sub_agents[].{field} must fail"));
        assert_eq!(
            err,
            format!("invalid sample: step 1: checkpoint `sub_agents[].{field}` must not be empty")
        );
    }

    let mut zero_child_tokens = valid_sample_json();
    zero_child_tokens["steps"][1] = json!({
        "kind": "checkpoint",
        "sub_agents": [{
            "id": "child-1",
            "provider_native": true,
            "name": "Explore",
            "tokens": { "kind": "window", "count": 0 },
            "status": "running"
        }]
    });
    let err = parse_value(&zero_child_tokens).expect_err("zero child tokens must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `sub_agents[].tokens.count` must be nonzero"
    );

    let mut zero_child_tool_call = valid_sample_json();
    zero_child_tool_call["steps"][1] = json!({
        "kind": "checkpoint",
        "child_tool_calls": { "Read": 0 }
    });
    let err =
        parse_value(&zero_child_tool_call).expect_err("zero child_tool_calls count must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `child_tool_calls[Read]` must be nonzero"
    );

    let mut blank_delegated_child = valid_sample_json();
    blank_delegated_child["steps"][1] = json!({
        "kind": "checkpoint",
        "delegated_wait": { "state": "present", "child_id": "  ", "handle": "Explore" }
    });
    let err =
        parse_value(&blank_delegated_child).expect_err("blank delegated_wait.child_id must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `delegated_wait.child_id` must not be empty"
    );

    let mut blank_shell_label = valid_sample_json();
    blank_shell_label["steps"][1] = json!({
        "kind": "checkpoint",
        "background_shells": [{ "label": "  ", "started_at_offset_ms": 0 }]
    });
    let err =
        parse_value(&blank_shell_label).expect_err("blank background_shells[].label must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `background_shells[].label` must not be empty"
    );

    let mut blank_script_label = valid_sample_json();
    blank_script_label["steps"][1] = json!({
        "kind": "checkpoint",
        "shown_scripts": [{ "label": "  ", "started_at_offset_ms": 0 }]
    });
    let err = parse_value(&blank_script_label).expect_err("blank shown_scripts[].label must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `shown_scripts[].label` must not be empty"
    );

    let mut blank_interrupted_child = valid_sample_json();
    blank_interrupted_child["steps"][1] = json!({
        "kind": "checkpoint",
        "interrupted_native_children": ["  "]
    });
    let err = parse_value(&blank_interrupted_child)
        .expect_err("blank interrupted_native_children[] must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: checkpoint `interrupted_native_children[]` must not be empty"
    );

    let mut backwards_clock = valid_sample_json();
    backwards_clock["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 2000,
            "channel": { "type": "hook", "event": "UserPromptSubmit", "payload": {} }
        },
        {
            "kind": "input",
            "offset_ms": 1000,
            "channel": { "type": "hook", "event": "Stop", "payload": {} }
        },
        { "kind": "checkpoint", "status": "success" }
    ]);
    let err = parse_value(&backwards_clock).expect_err("backwards offset_ms must fail");
    assert_eq!(
        err,
        "invalid sample: step 1: offset_ms (1000) must be >= previous (2000)"
    );

    let mut zero_fill = valid_sample_json();
    zero_fill["steps"][1] = json!({ "kind": "checkpoint", "context_fill_pct": 0 });
    let err = parse_value(&zero_fill).expect_err("zero context_fill_pct checkpoint must fail");
    assert!(
        err.contains("step 1") && err.contains("`context_fill_pct` must be nonzero"),
        "unexpected zero-fill error: {err}"
    );

    for (label, checkpoint_json, expected_substr) in [
        (
            "context_fill_pct > 100",
            json!({ "kind": "checkpoint", "context_fill_pct": 101 }),
            "`context_fill_pct` must be <= 100",
        ),
        (
            "compaction_scale.percent > 100",
            json!({
                "kind": "checkpoint",
                "compaction_scale": {
                    "compact_at": 180000,
                    "percent": 101,
                    "window_percent": 50
                }
            }),
            "`compaction_scale.percent` must be <= 100",
        ),
        (
            "compaction_scale.window_percent > 100",
            json!({
                "kind": "checkpoint",
                "compaction_scale": {
                    "compact_at": 180000,
                    "percent": 50,
                    "window_percent": 101
                }
            }),
            "`compaction_scale.window_percent` must be <= 100",
        ),
        (
            "compaction_scale.precise_percent_bps > 10000",
            json!({
                "kind": "checkpoint",
                "compaction_scale": {
                    "compact_at": 180000,
                    "percent": 50,
                    "precise_percent_bps": 10001,
                    "window_percent": 40
                }
            }),
            "`compaction_scale.precise_percent_bps` must be <= 10000",
        ),
        (
            "compaction_scale.window_precise_percent_bps > 10000",
            json!({
                "kind": "checkpoint",
                "compaction_scale": {
                    "compact_at": 180000,
                    "percent": 50,
                    "window_percent": 40,
                    "window_precise_percent_bps": 10001
                }
            }),
            "`compaction_scale.window_precise_percent_bps` must be <= 10000",
        ),
        (
            "post_compaction_estimate.estimated_percent_bps > 10000",
            json!({
                "kind": "checkpoint",
                "post_compaction_estimate": {
                    "compacted_unmeasured": true,
                    "total_tokens": 1000,
                    "estimated_percent_bps": 10001
                }
            }),
            "`post_compaction_estimate.estimated_percent_bps` must be <= 10000",
        ),
        (
            "session_cache_hit_pct > 100",
            json!({ "kind": "checkpoint", "session_cache_hit_pct": 101 }),
            "`session_cache_hit_pct` must be <= 100",
        ),
        (
            "unknown field in nested live-figures struct",
            json!({
                "kind": "checkpoint",
                "reported_context_window": { "size": 200000, "capacity": 200000, "extra": 1 }
            }),
            "unknown field `extra`",
        ),
    ] {
        let mut doc = valid_sample_json();
        doc["steps"][1] = checkpoint_json;
        let err = parse_value(&doc).expect_err(&format!("{label} must fail"));
        assert!(
            err.contains(expected_substr),
            "unexpected error for {label}: {err}"
        );
    }

    let mut dangling_join = valid_sample_json();
    dangling_join["steps"][0]["channel"]["payload"]["transcript_path"] =
        json!(format!("{PROVIDER_HOME_TOKEN}/sessions/missing.jsonl"));
    let err = parse_value(&dangling_join).expect_err("dangling transcript_path join must fail");
    assert_eq!(
        err,
        "invalid sample: step 0: `transcript_path` references `sessions/missing.jsonl`, which no file step materializes"
    );

    let mut dangling_child = valid_sample_json();
    dangling_child["steps"][0]["channel"]["payload"]["agent_transcript_path"] = json!(format!(
        "{PROVIDER_HOME_TOKEN}/sessions/missing-child.jsonl"
    ));
    let err =
        parse_value(&dangling_child).expect_err("dangling agent_transcript_path join must fail");
    assert_eq!(
        err,
        "invalid sample: step 0: `agent_transcript_path` references `sessions/missing-child.jsonl`, which no file step materializes"
    );

    for field in ["transcript_path", "transcriptPath", "agent_transcript_path"] {
        let mut abs_hook = valid_sample_json();
        abs_hook["steps"][0]["channel"]["payload"][field] = json!("/tmp/host-transcript.jsonl");
        let err = parse_value(&abs_hook)
            .expect_err(&format!("literal absolute `{field}` in hook must fail"));
        assert!(
            err.contains("step 0")
                && err.contains(&format!("`{field}`"))
                && err.contains(PROVIDER_HOME_TOKEN),
            "unexpected absolute-path hook error for `{field}`: {err}"
        );

        let mut abs_statusline = valid_sample_json();
        abs_statusline["steps"][0]["channel"] = json!({
            "type": "statusline",
            "payload": { field: "/tmp/host-statusline.jsonl" }
        });
        let err = parse_value(&abs_statusline).expect_err(&format!(
            "literal absolute `{field}` in statusline must fail"
        ));
        assert!(
            err.contains("step 0")
                && err.contains(&format!("`{field}`"))
                && err.contains(PROVIDER_HOME_TOKEN),
            "unexpected absolute-path statusline error for `{field}`: {err}"
        );
    }
}

#[test]
fn accepts_valid_sample_and_resolves_clock_and_provider_home() {
    let mut doc = valid_sample_json();
    doc["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "hook",
                "event": "UserPromptSubmit",
                "payload": {
                    "session_id": "s1",
                    "transcript_path": format!("{PROVIDER_HOME_TOKEN}/sessions/s1.jsonl"),
                    "agent_transcript_path": format!("{PROVIDER_HOME_TOKEN}/sessions/s1-child.jsonl"),
                    "workspace_uri": format!("file://{WORKSPACE_TOKEN}"),
                    "home_path": format!("{HOME_TOKEN}/.config"),
                    "nested": [format!("{PROVIDER_HOME_TOKEN}/sessions/s1.jsonl"), 42],
                    "by_path": {
                        format!("{WORKSPACE_TOKEN}/bin/check"): 1,
                        format!("{PROVIDER_HOME_TOKEN}/cfg"): 2,
                        format!("{HOME_TOKEN}/.rc"): 3
                    }
                }
            }
        },
        {
            "kind": "input",
            "offset_ms": 1000,
            "channel": {
                "type": "transcript",
                "path": "sessions/s1-child.jsonl",
                "rows": [{ "type": "assistant" }]
            }
        },
        {
            "kind": "input",
            "offset_ms": 2500,
            "channel": {
                "type": "session_file",
                "path": "sessions/s1.jsonl",
                "rows": [{ "type": "event_msg" }]
            }
        },
        { "kind": "checkpoint", "status": "running", "context_fill_pct": 10 }
    ]);

    let sample = parse_value(&doc).expect("valid sample parses");
    assert_eq!(sample.provenance, Provenance::SourceDerived);
    assert_eq!(sample.workspace, "/workspace/sample");
    assert_eq!(
        sample.step_timestamp(2500).to_string(),
        "2026-10-09T12:00:02.5Z"
    );

    let Step::Input(first) = &sample.steps[0] else {
        panic!("expected input step");
    };
    let ChannelInput::Hook { event, payload } = &first.channel else {
        panic!("expected hook step");
    };
    assert_eq!(event, "UserPromptSubmit");
    let resolved = resolve_sample_tokens(
        payload,
        Path::new("/tmp/user-1/.claude"),
        Path::new("/tmp/user-1"),
        Path::new("/tmp/ws-1"),
    );
    assert_eq!(
        resolved["transcript_path"],
        "/tmp/user-1/.claude/sessions/s1.jsonl"
    );
    assert_eq!(
        resolved["agent_transcript_path"],
        "/tmp/user-1/.claude/sessions/s1-child.jsonl"
    );
    assert_eq!(resolved["workspace_uri"], "file:///tmp/ws-1");
    assert_eq!(resolved["home_path"], "/tmp/user-1/.config");
    assert_eq!(
        resolved["nested"][0],
        "/tmp/user-1/.claude/sessions/s1.jsonl"
    );
    assert_eq!(resolved["nested"][1], 42);
    assert_eq!(resolved["by_path"]["/tmp/ws-1/bin/check"], 1);
    assert_eq!(resolved["by_path"]["/tmp/user-1/.claude/cfg"], 2);
    assert_eq!(resolved["by_path"]["/tmp/user-1/.rc"], 3);
    let restored = super::restore_sample_tokens(
        &resolved,
        Path::new("/tmp/user-1/.claude"),
        Path::new("/tmp/user-1"),
        Path::new("/tmp/ws-1"),
    );
    assert_eq!(restored, *payload);

    let mut invalid_retired_ordinal = valid_sample_json();
    invalid_retired_ordinal["steps"] = json!([
        { "kind": "checkpoint", "retired_ask_ordinal": 0 }
    ]);
    assert!(parse_value(&invalid_retired_ordinal).is_err());

    let Step::Checkpoint(checkpoint) = &sample.steps[3] else {
        panic!("expected checkpoint step");
    };
    assert_eq!(checkpoint.status, Some(AgentStatus::Running));
    assert_eq!(checkpoint.context_fill_pct, Some(10));
}

#[test]
fn accepts_and_validates_file_probe_response_and_account_checkpoints() {
    let mut doc = valid_sample_json();
    doc["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "file",
                "path": "auth.json",
                "content": "{\"auth_mode\":\"chatgpt\"}"
            }
        },
        {
            "kind": "input",
            "offset_ms": 500,
            "channel": {
                "type": "probe_response",
                "response": {
                    "transport": "subprocess",
                    "program": "claude",
                    "args": ["auth", "status"],
                    "exit_code": 0,
                    "stdout": "{\"loggedIn\":true}"
                }
            }
        },
        {
            "kind": "input",
            "offset_ms": 1000,
            "channel": {
                "type": "probe_response",
                "response": {
                    "transport": "http",
                    "url": "https://api.anthropic.com/api/oauth/usage?cedar_ember=1",
                    "status": 200,
                    "body": "{}"
                }
            }
        },
        {
            "kind": "checkpoint",
            "account_id": "acct-sample",
            "account_plan": {
                "tier": "max",
                "name": "Max 5x",
                "label": "Claude Max 5x"
            },
            "account_windows": [
                {
                    "duration_mins": 300,
                    "used_percentage": 18,
                    "resets_at_offset_ms": 7_200_000
                },
                {
                    "duration_mins": 10080,
                    "used_percentage": 42,
                    "resets_at_offset_ms": 259_200_000
                }
            ],
            "account_capacity": {
                "key": "max_5x",
                "units": 5,
                "unit": "Pro"
            }
        }
    ]);
    let sample =
        parse_value(&doc).expect("valid file, probe_response, and account checkpoint parse");
    assert_eq!(sample.steps.len(), 4);

    // A `file` step satisfies a `{{provider_home}}/...` reference in a hook payload.
    let mut file_join = valid_sample_json();
    file_join["steps"] = json!([
        {
            "kind": "input",
            "offset_ms": 0,
            "channel": {
                "type": "file",
                "path": "sessions/s1.jsonl",
                "content": ""
            }
        },
        {
            "kind": "input",
            "offset_ms": 100,
            "channel": {
                "type": "hook",
                "event": "UserPromptSubmit",
                "payload": {
                    "transcript_path": format!("{PROVIDER_HOME_TOKEN}/sessions/s1.jsonl")
                }
            }
        },
        { "kind": "checkpoint", "status": "running" }
    ]);
    parse_value(&file_join).expect("file step satisfies provider_home join");

    for (label, channel, expected_substr) in [
        (
            "empty file path",
            json!({ "type": "file", "path": "   ", "content": "{}" }),
            "must stay relative to provider home",
        ),
        (
            "absolute file path",
            json!({ "type": "file", "path": "/etc/passwd", "content": "{}" }),
            "must stay relative to provider home",
        ),
        (
            "parent traversal file path",
            json!({ "type": "file", "path": "../escape.json", "content": "{}" }),
            "must stay relative to provider home",
        ),
        (
            "dot-only file path",
            json!({ "type": "file", "path": ".", "content": "{}" }),
            "must stay relative to provider home",
        ),
        (
            "empty subprocess program",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "subprocess",
                    "program": "  ",
                    "exit_code": 0
                }
            }),
            "`program` must not be empty",
        ),
        (
            "path-qualified subprocess program",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "subprocess",
                    "program": "/usr/bin/claude",
                    "exit_code": 0
                }
            }),
            "`program` must be a bare executable name",
        ),
        (
            "out-of-range subprocess exit_code",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "subprocess",
                    "program": "claude",
                    "exit_code": 300
                }
            }),
            "`exit_code` must be in 0..=255",
        ),
        (
            "negative subprocess exit_code",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "subprocess",
                    "program": "claude",
                    "exit_code": -1
                }
            }),
            "`exit_code` must be in 0..=255",
        ),
        (
            "invalid http url",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "http",
                    "url": "not-a-url",
                    "status": 200
                }
            }),
            "`url` must be a valid http(s) URL",
        ),
        (
            "file scheme http url",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "http",
                    "url": "file:///tmp/x",
                    "status": 200
                }
            }),
            "`url` must be a valid http(s) URL",
        ),
        (
            "out-of-range http status",
            json!({
                "type": "probe_response",
                "response": {
                    "transport": "http",
                    "url": "https://example.invalid/usage",
                    "status": 99
                }
            }),
            "`status` must be in 100..=599",
        ),
    ] {
        let mut bad = valid_sample_json();
        bad["steps"][0]["channel"] = channel;
        let err = parse_value(&bad).expect_err(&format!("{label} must fail"));
        assert!(
            err.contains(expected_substr),
            "unexpected error for {label}: {err}"
        );
    }

    for (label, checkpoint_json, expected_substr) in [
        (
            "blank account_id",
            json!({ "kind": "checkpoint", "account_id": "  " }),
            "`account_id` must not be empty",
        ),
        (
            "blank account_plan.tier",
            json!({
                "kind": "checkpoint",
                "account_plan": { "tier": " ", "label": "Claude Pro" }
            }),
            "`account_plan.tier` must not be empty",
        ),
        (
            "blank account_plan.label",
            json!({
                "kind": "checkpoint",
                "account_plan": { "tier": "pro", "label": " " }
            }),
            "`account_plan.label` must not be empty",
        ),
        (
            "blank account_plan.name",
            json!({
                "kind": "checkpoint",
                "account_plan": { "tier": "pro", "name": " ", "label": "Claude Pro" }
            }),
            "`account_plan.name` must not be empty",
        ),
        (
            "account_windows used_percentage > 100",
            json!({
                "kind": "checkpoint",
                "account_windows": [{ "duration_mins": 300, "used_percentage": 101 }]
            }),
            "`account_windows[0].used_percentage` must be <= 100",
        ),
        (
            "account_windows blank scope id",
            json!({
                "kind": "checkpoint",
                "account_windows": [{
                    "duration_mins": 300,
                    "scope": { "id": " ", "label": "Sonnet" }
                }]
            }),
            "`account_windows[0].scope.id` must not be empty",
        ),
        (
            "account_windows blank scope label",
            json!({
                "kind": "checkpoint",
                "account_windows": [{
                    "duration_mins": 300,
                    "scope": { "id": "model:sonnet", "label": " " }
                }]
            }),
            "`account_windows[0].scope.label` must not be empty",
        ),
        (
            "account_key_ordinal zero",
            json!({
                "kind": "checkpoint",
                "account_key_ordinal": 0
            }),
            "`account_key_ordinal` must be >= 1",
        ),
        (
            "account_windows duplicate selector",
            json!({
                "kind": "checkpoint",
                "account_windows": [
                    { "duration_mins": 300, "used_percentage": 10 },
                    { "duration_mins": 300, "used_percentage": 20 }
                ]
            }),
            "duplicate `account_windows` selector",
        ),
        (
            "blank account_capacity.key",
            json!({
                "kind": "checkpoint",
                "account_capacity": { "key": " ", "units": 5, "unit": "Pro" }
            }),
            "`account_capacity.key` must not be empty",
        ),
        (
            "blank account_capacity.unit",
            json!({
                "kind": "checkpoint",
                "account_capacity": { "key": "max_5x", "units": 5, "unit": " " }
            }),
            "`account_capacity.unit` must not be empty",
        ),
    ] {
        let mut bad = valid_sample_json();
        bad["steps"][1] = checkpoint_json;
        let err = parse_value(&bad).expect_err(&format!("{label} must fail"));
        assert!(
            err.contains(expected_substr),
            "unexpected error for {label}: {err}"
        );
    }
}

#[test]
fn corpus_from_reports_offending_file_path_on_invalid_or_mismatched_sample() {
    let dir = tempfile::tempdir().unwrap();
    let bad_path = dir.path().join("claude/2.1.296/turn_starts.json");
    fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
    fs::write(&bad_path, "{ not json").unwrap();

    let expected_json_err = format!(
        "{}: invalid sample: key must be a string at line 1 column 3",
        bad_path.display()
    );
    assert_eq!(
        load_sample(&bad_path).unwrap_err().to_string(),
        expected_json_err
    );
    assert_eq!(
        corpus_from(dir.path()).unwrap_err().to_string(),
        expected_json_err
    );

    let mut wrong_version = valid_sample_json();
    wrong_version["version"] = json!("2.1.297");
    fs::write(&bad_path, wrong_version.to_string()).unwrap();
    assert_eq!(
        corpus_from(dir.path()).unwrap_err().to_string(),
        format!(
            "{}: metadata (claude/2.1.297/turn_starts) does not match path (claude/2.1.296/turn_starts)",
            bad_path.display()
        )
    );

    let mut rel_workspace = valid_sample_json();
    rel_workspace["workspace"] = json!("relative/workspace");
    fs::write(&bad_path, rel_workspace.to_string()).unwrap();
    assert_eq!(
        corpus_from(dir.path()).unwrap_err().to_string(),
        format!(
            "{}: invalid sample: `workspace` must be an absolute path, got `relative/workspace`",
            bad_path.display()
        )
    );
}

#[test]
fn checked_in_corpus_covers_target_adapters_and_core_scenarios() {
    let loaded = corpus().expect("checked-in sample corpus loads");

    let mut by_adapter: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for entry in &loaded {
        by_adapter
            .entry(entry.sample.adapter.clone())
            .or_default()
            .entry(entry.sample.version.clone())
            .or_default()
            .insert(entry.sample.scenario.clone());
    }

    let expected_scenarios: BTreeSet<String> = support_catalog::usable_check_scenarios()
        .into_iter()
        .map(str::to_owned)
        .collect();
    for (adapter, expected_version) in [
        ("claude", "2.1.296"),
        ("codex", "0.163.0"),
        ("antigravity", "1.5.25"),
    ] {
        let versions = by_adapter
            .get(adapter)
            .unwrap_or_else(|| panic!("missing samples for adapter `{adapter}`"));
        assert_eq!(versions.len(), 1, "adapter `{adapter}` version count");
        let (version, scenarios) = versions.iter().next().unwrap();
        assert_eq!(version, expected_version, "adapter `{adapter}` version");
        let missing: Vec<&String> = expected_scenarios.difference(scenarios).collect();
        assert!(
            missing.is_empty(),
            "adapter `{adapter}` {version} missing core scenarios {missing:?}; found {scenarios:?}"
        );
    }
}

fn find_forbidden_marker(text: &str) -> Option<&'static str> {
    const SUBSTRINGS: [&str; 6] = ["/home/", "/Users/", "C:\\", "@", "Bearer ", "ghp_"];
    if let Some(marker) = SUBSTRINGS.into_iter().find(|marker| text.contains(marker)) {
        return Some(marker);
    }
    let has_sk_token = text.match_indices("sk-").any(|(idx, _)| {
        text[..idx]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
    });
    has_sk_token.then_some("sk-")
}

#[test]
fn sanitization_scan_matches_sk_only_at_token_start() {
    assert_eq!(find_forbidden_marker("task-1"), None);
    assert_eq!(find_forbidden_marker("ask-user"), None);
    assert_eq!(find_forbidden_marker("my_sk-1"), None);
    assert_eq!(find_forbidden_marker("sk-test-123"), Some("sk-"));
    assert_eq!(find_forbidden_marker("api_key=sk-test"), Some("sk-"));
    assert_eq!(find_forbidden_marker("token sk-1"), Some("sk-"));
}

#[test]
fn checked_in_corpus_payloads_contain_no_unsanitized_paths_emails_or_tokens() {
    fn walk_strings(value: &Value, visit: &mut impl FnMut(&str)) {
        match value {
            Value::String(text) => visit(text),
            Value::Array(items) => items.iter().for_each(|item| walk_strings(item, visit)),
            Value::Object(map) => map.values().for_each(|item| walk_strings(item, visit)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    for entry in corpus().expect("checked-in sample corpus loads") {
        for step in &entry.sample.steps {
            let Step::Input(input) = step else {
                continue;
            };
            let mut check_text = |text: &str| {
                if let Some(marker) = find_forbidden_marker(text) {
                    panic!(
                        "{} payload contains forbidden marker {marker:?}: {text:?}",
                        entry.path.display()
                    );
                }
            };
            match &input.channel {
                ChannelInput::Hook { payload, .. }
                | ChannelInput::Statusline { payload }
                | ChannelInput::SubagentStatusline { payload } => {
                    walk_strings(payload, &mut check_text);
                }
                ChannelInput::Transcript { rows, .. } | ChannelInput::SessionFile { rows, .. } => {
                    for value in rows {
                        walk_strings(value, &mut check_text);
                    }
                }
                ChannelInput::File { path, content, .. } => {
                    check_text(path);
                    check_text(content);
                }
                ChannelInput::ProbeResponse { response } => match response {
                    CapturedProbe::Subprocess {
                        program,
                        args,
                        stdout,
                        stderr,
                        ..
                    } => {
                        check_text(program);
                        for arg in args {
                            check_text(arg);
                        }
                        check_text(stdout);
                        check_text(stderr);
                    }
                    CapturedProbe::Http { url, body, .. } => {
                        check_text(url);
                        check_text(body);
                    }
                },
            }
        }
    }
}

#[test]
fn rejects_invalid_history_checkpoint_fields() {
    for (label, checkpoint, expected_fragment) in [
        (
            "empty history_transcript_path",
            json!({ "kind": "checkpoint", "history_transcript_path": "" }),
            "history_transcript_path",
        ),
        (
            "absolute history_transcript_path",
            json!({ "kind": "checkpoint", "history_transcript_path": "/tmp/session.jsonl" }),
            "history_transcript_path",
        ),
        (
            "escaping history_transcript_path",
            json!({ "kind": "checkpoint", "history_transcript_path": "../session.jsonl" }),
            "history_transcript_path",
        ),
        (
            "history_stats.cache_hit_pct over 100",
            json!({
                "kind": "checkpoint",
                "history_stats": {
                    "sessions": 1,
                    "input": 100,
                    "output": 50,
                    "cache_write": 0,
                    "cache_read": 50,
                    "cache_hit_pct": 101,
                    "usd_micros": 0
                }
            }),
            "history_stats.cache_hit_pct",
        ),
        (
            "history_workspace_stats empty tool name",
            json!({
                "kind": "checkpoint",
                "history_workspace_stats": {
                    "sessions": 1,
                    "input": 100,
                    "output": 50,
                    "cache_write": 0,
                    "cache_read": 0,
                    "usd_micros": 0,
                    "tool_calls": 1,
                    "tools": { "   ": 1 }
                }
            }),
            "history_workspace_stats.tools",
        ),
        (
            "history_models empty tool name",
            json!({
                "kind": "checkpoint",
                "history_models": {
                    "claude-sonnet-4-6": {
                        "tokens": 1200,
                        "usd_micros": 6000,
                        "tool_calls": 1,
                        "tools": { " ": 1 }
                    }
                }
            }),
            "history_models[claude-sonnet-4-6].tools",
        ),
        (
            "history_providers empty provider kind",
            json!({
                "kind": "checkpoint",
                "history_providers": {
                    "   ": {
                        "sessions": 1,
                        "tokens": 1200,
                        "usd_micros": 6000
                    }
                }
            }),
            "history_providers",
        ),
        (
            "history_providers empty tool name",
            json!({
                "kind": "checkpoint",
                "history_providers": {
                    "claude": {
                        "sessions": 1,
                        "tokens": 1200,
                        "usd_micros": 6000,
                        "tool_calls": 1,
                        "tools": { "": 1 }
                    }
                }
            }),
            "history_providers[claude].tools",
        ),
    ] {
        let mut doc = valid_sample_json();
        doc["steps"][1] = checkpoint;
        let err = parse_value(&doc).expect_err(&format!("{label} must fail sample validation"));
        assert!(
            err.contains(expected_fragment),
            "{label}: expected `{expected_fragment}` in error, got: {err}"
        );
    }
}

#[test]
fn parses_remaining_account_and_prompt_cache_checkpoint_fields() {
    let mut doc = valid_sample_json();
    doc["steps"][1] = json!({
        "kind": "checkpoint",
        "offset_ms": 1000,
        "prompt_cache_clock": {
            "ceiling_secs": 3600,
            "last_request_offset_ms": 0
        },
        "account_metered": true,
        "account_login": {
            "status": "logged_in",
            "panel_present": true,
            "panel_logged_in": true
        },
        "account_windows": [
            {
                "duration_mins": 10080,
                "scope": { "id": "model:sonnet", "label": "Sonnet" },
                "used_percentage": 48,
                "resets_at_offset_ms": 432000000
            },
            {
                "scope": { "id": "spend", "label": "$" },
                "used_percentage": 74,
                "resets_at_offset_ms": 86400000
            }
        ],
        "account_extra_credits": {
            "kind": "known",
            "used_usd_micros": 12500000,
            "limit_usd_micros": 50000000
        },
        "account_entitlement": "lapsed",
        "account_key_ordinal": 2
    });
    let sample = parse_value(&doc).expect("valid account and cache-clock checkpoint fields parse");
    let Step::Checkpoint(checkpoint) = &sample.steps[1] else {
        panic!("expected checkpoint");
    };
    assert_eq!(
        checkpoint.prompt_cache_clock,
        Some(super::CheckpointPromptCacheClock {
            ceiling_secs: 3600,
            last_request_offset_ms: Some(0),
        })
    );
    assert_eq!(checkpoint.account_metered, Some(true));
    assert_eq!(
        checkpoint.account_login,
        Some(super::CheckpointAccountLogin {
            status: super::CheckpointAccountStatus::LoggedIn,
            panel_present: true,
            panel_logged_in: true,
        })
    );
    assert_eq!(
        checkpoint.account_extra_credits,
        Some(super::CheckpointAccountExtraCredits::Known {
            used_usd_micros: Some(12_500_000),
            remaining_usd_micros: None,
            limit_usd_micros: Some(50_000_000),
        })
    );
    assert_eq!(
        checkpoint.account_entitlement,
        Some(super::CheckpointAccountEntitlement::Lapsed)
    );
    assert_eq!(checkpoint.account_key_ordinal, Some(2));

    for extra_credits in [
        json!({ "kind": "disabled" }),
        json!({ "kind": "unlimited" }),
    ] {
        let mut variant_doc = valid_sample_json();
        variant_doc["steps"][1] = json!({
            "kind": "checkpoint",
            "account_extra_credits": extra_credits
        });
        parse_value(&variant_doc).expect("extra_credits variant parses");
    }
}

#[test]
fn subagent_statusline_channel_validates_payload_and_provider_paths() {
    let valid = json!({
        "adapter": "claude",
        "version": "2.1.300",
        "scenario": "native_subagent",
        "provenance": "synthetic",
        "citation": "synthetic subagent_statusline schema test",
        "clock_epoch": "2026-10-09T12:00:00Z",
        "workspace": "/workspace/sample",
        "steps": [
            {
                "kind": "input",
                "offset_ms": 0,
                "channel": {
                    "type": "subagent_statusline",
                    "payload": {
                        "columns": 80,
                        "tasks": [{
                            "id": "child-1",
                            "agentType": "Explore",
                            "description": "Inspect lifecycle transitions"
                        }]
                    }
                }
            },
            {
                "kind": "checkpoint",
                "status": "running"
            }
        ]
    });
    parse_value(&valid).expect("valid subagent_statusline sample parses");

    let mut bad_path = valid;
    bad_path["steps"][0]["channel"]["payload"]["transcript_path"] =
        json!("/abs/host/transcript.jsonl");
    let err = parse_value(&bad_path).expect_err("literal absolute transcript_path must fail");
    assert!(
        err.contains(PROVIDER_HOME_TOKEN),
        "expected provider_home rejection, got: {err}"
    );
}
